//! The two bridges of channels (plan 2d-2, ruling 4; spec 2d section 9): [`LiveChannels`] gives the hub the channel
//! definitions and the function rules of the live generation, and [`HubChannels`] gives the pool the delivery of a server
//! publish (`channels.publish`) to the hub.
//!
//! Neither holds what the other holds: the hub holds `LiveChannels`, which reads the pool through a [`PoolSource`] (the
//! live value weakly, as the call service); each pool holds a `HubChannels`, which holds the hub weakly.
use std::sync::{Arc, Weak};

use ferrobase_js::channels::{AppChannels, ChannelEntry, ChannelRuleSpec, RowCan as JsRowCan, RuleUse as JsRuleUse};
use ferrobase_js::{CallError, RouteIdentity, RouteLimits, RouteScopes};
use ferrobase_sync::auth::Authenticator;
use ferrobase_sync::channels::{ChannelDef, ChannelRule, ChannelService, RowCan, RuleFuture, RuleRequest, RuleUse};
use ferrobase_sync::protocol::ErrorBody;
use ferrobase_sync::server::Hub;

use crate::calls_service::PoolSource;
use crate::routes_http::{RouteSettings, binding_recheck_of};

/// `ChannelService` over the pool of the live generation: the channels of its table, and its function rules run as route
/// calls, with the limits of a route call and the recheck of the caller before each write of the rule's `db`.
pub struct LiveChannels {
    pool: PoolSource,
    authenticator: Arc<dyn Authenticator>,
    limits: RouteLimits,
}

impl LiveChannels {
    /// The service over `pool`. `authenticator` rechecks the user of a rule before each write of its `db`; `settings` gives
    /// the call limit and the wait for a place (a function rule is a route call: ruling 12 of plan 2d-2).
    #[must_use]
    pub fn new(pool: PoolSource, authenticator: Arc<dyn Authenticator>, settings: &RouteSettings) -> LiveChannels {
        LiveChannels { pool, authenticator, limits: settings.limits }
    }
}

fn row_can_of(can: JsRowCan) -> RowCan {
    match can {
        JsRowCan::Read => RowCan::Read,
        JsRowCan::Update => RowCan::Update,
    }
}

fn rule_of(spec: &ChannelRuleSpec) -> ChannelRule {
    match spec {
        ChannelRuleSpec::SignedIn => ChannelRule::SignedIn,
        ChannelRuleSpec::Row { collection, can } => ChannelRule::Row { collection: collection.clone(), operation: row_can_of(*can) },
        ChannelRuleSpec::Function { .. } => ChannelRule::Function,
    }
}

/// The definition that the hub keeps for a subscription, from the entry of the table of a generation.
fn def_of(entry: &ChannelEntry) -> ChannelDef {
    ChannelDef {
        name: entry.full_name(),
        subscribe: rule_of(&entry.subscribe),
        publish: entry.publish.as_ref().map(rule_of),
        max_bytes: entry.max_bytes,
        publish_per_second: entry.publish_per_second,
    }
}

fn use_of(rule: RuleUse) -> JsRuleUse {
    match rule {
        RuleUse::Subscribe => JsRuleUse::Subscribe,
        RuleUse::Publish => JsRuleUse::Publish,
    }
}

/// The refusal of a rule that did not run. The hub gives the client `not_allowed` for each `Err`, so the code here is for
/// the log only.
fn not_run(error: &CallError) -> ErrorBody {
    let code = match error {
        CallError::Thrown { code: Some(code), .. } => code.clone(),
        _ => "server_error".to_string(),
    };
    ErrorBody::new(&code, "the function rule of the channel did not run".to_string())
}

impl ChannelService for LiveChannels {
    fn channel(&self, name: &str) -> Option<ChannelDef> {
        // A pool that is gone is a server that stops: no channel exists then.
        (self.pool)()?.find_channel(name).map(|entry| def_of(&entry))
    }

    fn decide(&self, request: RuleRequest) -> RuleFuture {
        let Some(pool) = (self.pool)() else {
            tracing::warn!(channel = %request.channel, "channel_rule_refused: the server stops, so the function rule refuses");
            return Box::pin(async { Err(ErrorBody::new("server_busy", "the server is stopping".to_string())) });
        };
        let (authenticator, limits) = (self.authenticator.clone(), self.limits);
        Box::pin(async move {
            let RuleRequest { channel, key, rule, user, scopes, mark, binding, request_id } = request;
            // The `db` of the rule acts for the connection: its scopes, its mark, and the recheck of its binding before each
            // write, as a function call of the socket.
            let scopes = scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
            let identity = RouteIdentity { user, scopes, mark, recheck: Some(binding_recheck_of(authenticator, binding)) };
            match pool.channel_rule(&channel, use_of(rule), key, identity, request_id, limits).await {
                Ok(pass) => Ok(pass),
                // Each rule that did not run (no place in the wait, a retired pool, a swap that took the rule away) refuses:
                // the hub gives `not_allowed`, never a pass.
                Err(error) => {
                    let body = not_run(&error);
                    // The whole error goes to the log (a timeout, a panic, the message of a refusal), not only its code.
                    tracing::warn!(%channel, code = %body.code, ?error, "channel_rule_refused: the function rule did not run, so it refuses");
                    Err(body)
                }
            }
        })
    }
}

/// `AppChannels` over the hub: a server publish goes into the queues of the subscriptions at once, in the order of the
/// calls (after the commit of its transaction, as the pool calls it then). It holds the hub weakly: a pool can outlive
/// the hub at a stop, and then a publish goes nowhere.
pub struct HubChannels {
    hub: Weak<Hub>,
    max_message_bytes: usize,
}

impl HubChannels {
    /// The delivery to `hub`, with the bound `max_message_bytes` (`channels.maxMessageBytes`) for a channel with no
    /// `maxBytes`.
    #[must_use]
    pub fn new(hub: &Arc<Hub>, max_message_bytes: usize) -> HubChannels {
        HubChannels { hub: Arc::downgrade(hub), max_message_bytes }
    }
}

impl AppChannels for HubChannels {
    fn publish(&self, channel: &str, key: Option<&str>, data: serde_json::Value) {
        // In this call, not in a task: the pool calls it after the commit of the write before it, and the hub has put that
        // commit in the feeds by then, so the message keeps its place behind the commit.
        if let Some(hub) = self.hub.upgrade() {
            hub.publish(channel, key, data, None, None);
        }
    }

    fn max_message_bytes(&self) -> usize {
        self.max_message_bytes
    }
}
