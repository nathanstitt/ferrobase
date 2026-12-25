//! Channels of server code (`channels.define` and `channels.publish`; spec 2d section 9.1): the entry of the channel table
//! of a generation, the lookup of a channel, `Pool::channel_rule`, the run of a function rule, the checks of a server
//! publish and [`AppChannels`], the service that delivers it.
//!
//! A function rule is a top-level call of the class `Route` (ruling 12 of plan 2d-2) on the generation that the lookup
//! held, with `ctx = { user, key, db }`; `ctx.db` acts for the user, with the recheck of a route call. A throw, a result
//! that is not a boolean and a timeout are `false`, with a log line: a rule that fails refuses.
use std::sync::Arc;
use std::time::Instant;

use ferrobase_data::{CheckOperation, CollectionName, DbError, Origin, PackageAccess, PackageName, Schema, is_ulid};
use serde_json::json;

use crate::pool::Pool;
use crate::route_call::{Reported, RouteChannels, RouteIdentity, RouteLimits, report};
use crate::rpc::CallSeq;
use crate::shared::{CallError, TopCall, TopTarget};
use crate::trace::{Outcome, record_end, route_span};
use crate::{Registrations, TraceContext};

/// The largest `maxBytes` of a channel (spec 9.1): 64 KiB.
pub const MAX_CHANNEL_MESSAGE_BYTES: usize = 65_536;

/// The largest `publishPerSecond` of a channel (spec 9.1).
pub const MAX_CHANNEL_PUBLISH_PER_SECOND: u32 = 50;

/// The delivery of a server publish (`channels.publish`; the binary implements it over the hub). The pool calls it only
/// after its checks passed, and inside `db.transaction` only after the commit (ruling 6 of plan 2d-2).
pub trait AppChannels: Send + Sync {
    /// Puts `data` in the queues of the subscriptions of `channel` (`<package>.<name>`) and `key`. It does not block.
    fn publish(&self, channel: &str, key: Option<&str>, data: serde_json::Value);

    /// The bound in bytes of the JSON text of the data of a channel with no `maxBytes`: the setting
    /// `channels.maxMessageBytes`, the same bound as the hub's for a `chpub`. It has no default, so each service must give
    /// its setting.
    fn max_message_bytes(&self) -> usize;

    /// The most publishes that one `db.transaction` holds until its commit: the setting `channels.queueMessages`, the size
    /// of the queue of one connection (ruling AG of plan 2d-2). The held list is memory outside the JS heap, so it has a
    /// bound; a publish past it is `rate_limited`. It has no default, so each service must give its setting.
    fn queue_messages(&self) -> usize;
}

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

/// The largest key of a channel in bytes: the twin of `ferrobase_sync::limits::MAX_CHANNEL_KEY_BYTES`.
pub const MAX_CHANNEL_KEY_BYTES: usize = 128;

/// Whether `key` (the text after the first `:`) is a valid key: 1 to [`MAX_CHANNEL_KEY_BYTES`] bytes, with no control
/// character and no U+2028 or U+2029. The twin of the check of a `chsub` (`ferrobase_sync`, `channel_key_ok`).
/// A Rust package (`ferrobase_packages::package_channels`) uses this check too, so both kinds of package have one rule.
#[must_use]
pub fn channel_key_ok(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_CHANNEL_KEY_BYTES && !key.chars().any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
}

/// A refusal of a server publish: its code and a message with no prefix of the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishRefusal {
    /// `invalid_channel_key` or `message_too_large`.
    pub code: &'static str,
    /// What is wrong.
    pub message: String,
}

/// The checks of a server publish to the channel `name` (with no key) whose subscribe rule is a row rule when `row_key`,
/// shared by `channels.publish` of JS and the publish of a Rust package: the key fits the rules of a `chsub`
/// (`invalid_channel_key`; a channel with a row rule takes a row id), and the JSON text of `data` fits `max_bytes`, else
/// `default_max` (`message_too_large`).
///
/// # Errors
/// [`PublishRefusal`] with one of the codes above.
pub fn check_publish_bounds(
    name: &str,
    (row_key, max_bytes, default_max): (bool, Option<usize>, usize),
    key: Option<&str>,
    data: &serde_json::Value,
) -> Result<(), PublishRefusal> {
    if key.is_some_and(|key| !channel_key_ok(key)) {
        return Err(PublishRefusal {
            code: "invalid_channel_key",
            message: format!("a channel key has 1 to {MAX_CHANNEL_KEY_BYTES} bytes and no control character"),
        });
    }
    if row_key && !key.is_some_and(is_ulid) {
        return Err(PublishRefusal { code: "invalid_channel_key", message: format!("the key of the channel {name} is a row id") });
    }
    let max_bytes = max_bytes.unwrap_or(default_max);
    // A `Value` always serializes; a failure counts as too large.
    let bytes = serde_json::to_vec(data).map_or(usize::MAX, |text| text.len());
    if bytes > max_bytes {
        return Err(PublishRefusal {
            code: "message_too_large",
            message: format!("the data of a message of the channel {name} has at most {max_bytes} bytes of JSON text"),
        });
    }
    Ok(())
}

/// Why the address of a row rule is refused ([`check_row_address`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAddressFault {
    /// The address does not parse, names a package that is not installed, or names no collection of the schema.
    Missing,
    /// The collection is of an installed package that is not a peer of the package of the channel.
    NotAPeer,
}

/// The collection of a row rule of a channel of `package`: a collection of `schema` that `package` can address. Shared by
/// `channels.define` of JS and the start check of a Rust package. A package learns nothing about a collection that it
/// cannot address, not even that it does not exist: a package that is not installed is `Missing` before the peer check.
///
/// # Errors
/// [`RowAddressFault`].
pub fn check_row_address(
    package: &PackageName,
    address: &str,
    schema: &Schema,
    access: &PackageAccess,
) -> Result<CollectionName, RowAddressFault> {
    let parsed = CollectionName::parse(address).ok();
    if parsed.as_ref().and_then(CollectionName::package).is_some_and(|owner| !access.is_installed(owner.as_str())) {
        return Err(RowAddressFault::Missing);
    }
    if let Some(collection) = &parsed
        && !access.can_address(package, collection.package())
    {
        return Err(RowAddressFault::NotAPeer);
    }
    parsed.filter(|collection| schema.collections.contains_key(collection)).ok_or(RowAddressFault::Missing)
}

fn refusal(code: &'static str, message: String) -> DbError {
    DbError { code, message, field: None, reason: None }
}

/// The checks of `channels.publish(text, data)` of server code of `package` (plan 2d-2, Task 6), on the channel table of
/// the generation of the call: the channel exists (`unknown_channel`), it is a channel of `package`
/// (`channel_name_package`), the key fits the rules of a `chsub` (`invalid_channel_key`; a channel with a row rule takes a
/// row id), and the JSON text of `data` fits the channel's `maxBytes`, else `default_max` (`message_too_large`). The
/// answer is the name of the channel and its key.
pub(crate) fn check_publish(
    registrations: &Registrations,
    package: &PackageName,
    text: &str,
    data: &serde_json::Value,
    default_max: usize,
) -> Result<(String, Option<String>), DbError> {
    let (name, key) = match text.split_once(':') {
        Some((name, key)) => (name, Some(key)),
        None => (text, None),
    };
    let Some(entry) = registrations.channels.get(name) else {
        return Err(refusal("unknown_channel", format!("channels.publish: the server code defines no channel {name}")));
    };
    if entry.package != *package {
        return Err(refusal(
            "channel_name_package",
            format!(
                "channels.publish: the channel {name} is not a channel of the package {package}: a package publishes only to its own channels"
            ),
        ));
    }
    let row_key = matches!(entry.subscribe, ChannelRuleSpec::Row { .. });
    check_publish_bounds(name, (row_key, entry.max_bytes, default_max), key, data)
        .map_err(|fault| refusal(fault.code, format!("channels.publish: {}", fault.message)))?;
    Ok((name.to_string(), key.map(str::to_string)))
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

    /// [`Pool::find_channel`], with the build id of the generation whose table holds the channel: the identity of the code
    /// of its function rules (ruling AI of plan 2d-2). Both come from one generation.
    #[must_use]
    pub fn find_channel_of_build(&self, name: &str) -> Option<(ChannelEntry, String)> {
        let current = self.hold_current();
        let entry = current.registrations().channels.get(name).cloned()?;
        Some((entry, current.build_id().to_string()))
    }

    /// Runs the function rule of `rule` of the channel `name` on a place of the class `Route` (ruling 12) with `ctx = {
    /// user, key, db }`, where `ctx.db` acts for `identity`. It waits at most `limits.wait` for a place, then runs with
    /// the CPU limit `limits.call` and the wall backstop `limits.call_wall` on the generation whose table gave the rule. The drop of this future cuts the run.
    ///
    /// A throw, a result that is not a boolean, a timeout and a user whom a recheck of `ctx.db` found gone are `Ok(false)`,
    /// with the log line `channel_rule_failed`.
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
        // `routeMemoryMb` is of the routes and the `rpc.define` functions of a package only: a channel function rule has
        // the memory of a place.
        let Some(place) = self.route_place(limits.wait, generation, false, None).await else {
            return Err(thrown("server_busy", "the server is busy; send the request again"));
        };
        // The place keeps the thread of the generation from here on.
        drop(hold);
        let user = identity.user.clone();
        let mark = identity.mark.clone();
        let input = json!({ "user": { "id": user.id.as_str(), "role": user.role }, "key": key });
        let span = route_span(&package, "CHANNEL", name, &request_id, Some(user.id.as_str()), &place);
        // The record of the run: a recheck of `ctx.db` that finds the user gone marks it, as for a function call.
        let record = Arc::new(CallSeq::new());
        let call = TopCall {
            target: TopTarget::ChannelRule { index, of: ChannelRuleOf { channel: name.to_string(), rule } },
            input: input.to_string(),
            origin: Origin { mark, ..Origin::new(request_id, Some(user)) },
            limit: limits.call,
            wall_limit: limits.call_wall,
            job: None,
            // The caller of `ctx.db`, with the recheck of a route call; no body, no head and no view `admin`.
            route: Some(Arc::new(RouteChannels::for_rule(identity))),
            seq: Some(record.clone()),
            listener: None,
        };
        let trace = span.in_scope(TraceContext::capture);
        let started = Instant::now();
        let result = trace.instrument(place.run(call)).await;
        record_end(&span, started, Outcome::of_result(&result));
        let _entered = span.enter();
        // A user whom a recheck found gone does not pass, whatever the rule gave: a rule that catches the refusal of its
        // write and gives `true` cannot let in a user whose session ended (as `session_ended` ends a function call).
        if record.caller_gone() {
            tracing::warn!("channel_rule_failed: a recheck of the rule found its user gone, so it refuses");
            return Ok(false);
        }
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
