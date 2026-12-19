//! Channels of server code (`channels.define`; spec 2d section 9.1): the entry of the channel table of a generation, the
//! lookup of a channel, and `Pool::channel_rule`, the run of a function rule.
//!
//! A function rule is a top-level call of the class `Route` (ruling 12 of plan 2d-2) on the generation that the lookup
//! held, with `ctx = { user, key, db }`; `ctx.db` acts for the user, with the recheck of a route call. A throw, a result
//! that is not a boolean and a timeout are `false`, with a log line: a rule that fails refuses.
use std::sync::Arc;
use std::time::Instant;

use ferrobase_data::{CheckOperation, CollectionName, Origin, PackageName};
use serde_json::json;

use crate::TraceContext;
use crate::pool::Pool;
use crate::route_call::{Reported, RouteChannels, RouteIdentity, RouteLimits, report};
use crate::shared::{CallError, TopCall, TopTarget};
use crate::trace::{Outcome, record_end, route_span};

/// The largest `maxBytes` of a channel (spec 9.1): 64 KiB.
pub const MAX_CHANNEL_MESSAGE_BYTES: usize = 65_536;

/// The largest `publishPerSecond` of a channel (spec 9.1).
pub const MAX_CHANNEL_PUBLISH_PER_SECOND: u32 = 50;

/// The operation of a row rule (`can`). Only these two: a create or a delete rule checked on a row that has only its id
/// could pass for any id. The twin of `ferrobase_sync::channels::RowCan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowCan {
    /// The read rule of the row.
    Read,
    /// The update rule of the row.
    Update,
}

impl RowCan {
    /// The operation of `ferrobase_data::Database::check` for this rule.
    #[must_use]
    pub fn check_operation(self) -> CheckOperation {
        match self {
            RowCan::Read => CheckOperation::Read,
            RowCan::Update => CheckOperation::Update,
        }
    }
}

/// The use of a rule: who may subscribe, or who may publish. The twin of `ferrobase_sync::channels::RuleUse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleUse {
    /// The `subscribe` rule, at `chsub`.
    Subscribe,
    /// The `publish` rule, at the first `chpub` of a subscription.
    Publish,
}

impl RuleUse {
    /// The name of the option of `channels.define`: `subscribe` or `publish`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RuleUse::Subscribe => "subscribe",
            RuleUse::Publish => "publish",
        }
    }
}

/// One rule of a channel, checked at the load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelRuleSpec {
    /// `'signedIn'`: each connection with a user.
    SignedIn,
    /// `{ row, can }`: the key is a row id of `collection`, and the rule of `can` decides on that row.
    Row {
        /// The collection of the row; one of the schema of the generation.
        collection: CollectionName,
        /// The rule that decides.
        can: RowCan,
    },
    /// A function of server code: the index of its registration (kind `ChannelRule`) in the table of the generation.
    Function {
        /// The index of the registration.
        index: usize,
    },
}

/// One channel of the table of a generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelEntry {
    /// The package that defined the channel.
    pub package: PackageName,
    /// The short name: the part of `<package>.<name>` after the dot.
    pub name: String,
    /// Who may subscribe.
    pub subscribe: ChannelRuleSpec,
    /// Who may publish; `None` when no client may.
    pub publish: Option<ChannelRuleSpec>,
    /// The largest `data` of a message in bytes (1 to [`MAX_CHANNEL_MESSAGE_BYTES`]); `None` for the setting.
    pub max_bytes: Option<usize>,
    /// The client publishes of one subscription in each second (1 to [`MAX_CHANNEL_PUBLISH_PER_SECOND`]); `None` for the
    /// setting.
    pub publish_per_second: Option<u32>,
}

impl ChannelEntry {
    /// The name of the channel as a client sends it: `<package>.<name>`.
    #[must_use]
    pub fn full_name(&self) -> String {
        format!("{}.{}", self.package, self.name)
    }

    /// The rule of `rule`; `None` for a `publish` that the channel does not have.
    #[must_use]
    pub fn rule(&self, rule: RuleUse) -> Option<&ChannelRuleSpec> {
        match rule {
            RuleUse::Subscribe => Some(&self.subscribe),
            RuleUse::Publish => self.publish.as_ref(),
        }
    }
}

/// The registration of a function rule: the channel (`<package>.<name>`) and the use that it is the rule of. A run of the
/// rule compares it with the registration at its index in the table of its place's generation, and fails closed on any
/// difference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelRuleOf {
    /// The full name of the channel.
    pub channel: String,
    /// The use of the rule.
    pub rule: RuleUse,
}

fn thrown(code: &str, message: &str) -> CallError {
    CallError::Thrown { code: Some(code.to_string()), reason: None, field: None, message: message.to_string(), stack: String::new() }
}

impl Pool {
    /// The channel `name` (`<package>.<name>`, with no key) of the current generation; `None` when it defines no such
    /// channel.
    #[must_use]
    pub fn find_channel(&self, name: &str) -> Option<ChannelEntry> {
        self.hold_current().registrations().channels.get(name).cloned()
    }

    /// Runs the function rule of `rule` of the channel `name` on a place of the class `Route` (ruling 12) with `ctx = {
    /// user, key, db }`, where `ctx.db` acts for `identity`. It waits at most `limits.wait` for a place, then runs with
    /// the limit `limits.call` on the generation whose table gave the rule. The drop of this future cuts the run.
    ///
    /// A throw, a result that is not a boolean and a timeout are `Ok(false)`, with the log line `channel_rule_failed`.
    ///
    /// # Errors
    ///
    /// A `CallError::Thrown` with the code `unknown_channel` (the current generation has no such channel, or its rule of
    /// `rule` is not a function), `pool_retired` or `server_busy` (no place came in time). No server code ran.
    pub async fn channel_rule(
        self: &Arc<Self>,
        name: &str,
        rule: RuleUse,
        key: Option<String>,
        identity: RouteIdentity,
        request_id: String,
        limits: RouteLimits,
    ) -> Result<bool, CallError> {
        let hold = Arc::new(self.hold_current());
        let generation = hold.generation();
        let found = hold.registrations().channels.get(name).and_then(|entry| match entry.rule(rule) {
            Some(ChannelRuleSpec::Function { index }) => Some((entry.package.clone(), *index)),
            _ => None,
        });
        let Some((package, index)) = found else {
            return Err(thrown("unknown_channel", "this channel has no function rule for this use"));
        };
        if self.is_retired() {
            return Err(thrown("pool_retired", "this generation of the server code has ended; send the request again"));
        }
        let Some(place) = self.route_place(limits.wait, generation, false).await else {
            return Err(thrown("server_busy", "the server is busy; send the request again"));
        };
        // The place keeps the thread of the generation from here on.
        drop(hold);
        let user = identity.user.clone();
        let mark = identity.mark.clone();
        let input = json!({ "user": { "id": user.id.as_str(), "role": user.role }, "key": key });
        let span = route_span(&package, "CHANNEL", name, &request_id, Some(user.id.as_str()), place.build_id());
        let call = TopCall {
            target: TopTarget::ChannelRule { index, of: ChannelRuleOf { channel: name.to_string(), rule } },
            input: input.to_string(),
            origin: Origin { request_id, caller: Some(user), depth: 0, chain: Vec::new(), mark },
            limit: limits.call,
            job: None,
            // The caller of `ctx.db`, with the recheck of a route call; no body, no head and no view `admin`.
            route: Some(Arc::new(RouteChannels::for_rule(identity))),
            seq: None,
        };
        let trace = span.in_scope(TraceContext::capture);
        let started = Instant::now();
        let result = trace.instrument(place.run(call)).await;
        record_end(&span, started, Outcome::of_result(&result));
        let _entered = span.enter();
        match result.as_deref() {
            Ok("true") => Ok(true),
            Ok("false") => Ok(false),
            // `server_module.js` throws for a result that is not a boolean, so this is a broken answer of the JS half.
            Ok(_) => {
                tracing::warn!("channel_rule_failed: the function rule gave no boolean, so it refuses");
                Ok(false)
            }
            Err(error) => {
                report(error, Reported::ChannelRule);
                Ok(false)
            }
        }
    }
}
