//! The two bridges of channels (plan 2d-2, ruling 4; spec 2d section 9): [`LiveChannels`] gives the hub the channel
//! definitions and the function rules of the live generation, and [`HubChannels`] gives the pool the delivery of a server
//! publish (`channels.publish`) to the hub.
//!
//! Neither holds what the other holds: the hub holds `LiveChannels`, which reads the pool through a [`PoolSource`] (the
//! live value weakly, as the call service); each pool holds a `HubChannels`, which holds the hub weakly.
//!
//! The channels of the active Rust packages (plan 2d-2, Task 8; rulings 17-20) are in a table of their own,
//! [`RustChannels`], which `LiveChannels` reads after the JS table. A Rust function rule runs as a task of the runtime
//! under the wall backstop of the call limit, with a `CallerDb` that acts for the user; a Rust package publishes through `HubChannels` too.
use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock, Weak};
use std::time::Duration;

use ferrobase_data::{Clock, CollectionName, NoServerCode, PackageName, ServerCode, SystemClock};
use ferrobase_js::channels::{AppChannels, ChannelEntry, ChannelRuleSpec, RowCan as JsRowCan, RuleUse as JsRuleUse};
use ferrobase_js::{CallError, RouteIdentity, RouteLimits, RouteScopes};
use ferrobase_packages::package_channels::{ChannelPublisher, RustChannel, RustChannelRule, RustRuleCall, RustRuleHandler};
use ferrobase_packages::package_rpc::{CallRecord, RustCall};
use ferrobase_packages::rust_package::PackageContext;
use ferrobase_sync::auth::Authenticator;
use ferrobase_sync::channels::{ChannelDef, ChannelRule, ChannelService, RowCan, RuleFuture, RuleRequest, RuleUse};
use ferrobase_sync::protocol::ErrorBody;
use ferrobase_sync::server::Hub;

use crate::calls_service::{AbandonOnDrop, Aborting, PoolSource};
use crate::routes_http::{RouteSettings, binding_recheck_of, session_of, within_wall_limit};

/// `ChannelService` over the pool of the live generation: the channels of its table, and its function rules run as route
/// calls, with the limits of a route call and the recheck of the caller before each write of the rule's `db`. The channels
/// of the active Rust packages come after the JS table.
pub struct LiveChannels {
    pool: PoolSource,
    authenticator: Arc<dyn Authenticator>,
    limits: RouteLimits,
    rust: RustChannels,
    code: Arc<dyn ServerCode>,
    /// The clock of the wall limit of a Rust function rule.
    clock: Arc<dyn Clock>,
}

impl LiveChannels {
    /// The service over `pool`. `authenticator` rechecks the user of a rule before each write of its `db`; `settings` gives
    /// the call limit and the wait for a place (a function rule is a route call: ruling 12 of plan 2d-2).
    #[must_use]
    pub fn new(pool: PoolSource, authenticator: Arc<dyn Authenticator>, settings: &RouteSettings) -> LiveChannels {
        LiveChannels {
            pool,
            authenticator,
            limits: settings.limits,
            rust: RustChannels::default(),
            code: Arc::new(NoServerCode),
            clock: Arc::new(SystemClock),
        }
    }

    /// The service whose Rust function rules read their wall limit on `clock`. The default is the clock of the system; a
    /// test gives a `TestClock`, so that the limit comes only when the test moves the clock.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> LiveChannels {
        self.clock = clock;
        self
    }

    /// The service with the channels of the Rust packages in `rust`: it reads the JS table first, then this one.
    #[must_use]
    pub fn with_rust(mut self, rust: RustChannels) -> LiveChannels {
        self.rust = rust;
        self
    }

    /// The service with the server code `code` (the one that the hub runs for a client write): a write of the `db` of a Rust
    /// function rule runs its guards and `before` hooks, as a client write does.
    #[must_use]
    pub fn with_code(mut self, code: Arc<dyn ServerCode>) -> LiveChannels {
        self.code = code;
        self
    }
}

/// One channel of an active Rust package: the definition that the hub keeps, the function rules, and the context of the
/// package.
#[derive(Clone)]
struct RustEntry {
    def: ChannelDef,
    subscribe: Option<RustRuleHandler>,
    publish: Option<RustRuleHandler>,
    cx: Arc<PackageContext>,
}

/// The channels of the active Rust packages, by full name (`<package>.<name>`). The start of the Rust packages fills it
/// ([`RustChannels::install`]) and the stop of a package empties its part ([`RustChannels::remove`]); the channel service
/// reads it. A clone shares the table: it is a field of the backend, not a state of the process.
#[derive(Clone, Default)]
pub struct RustChannels {
    table: Arc<RwLock<BTreeMap<String, RustEntry>>>,
    /// The hub that `remove` tells ([`Hub::recheck_channel_defs`]), held weakly; none until [`RustChannels::for_hub`].
    hub: Weak<Hub>,
}

/// The rule that the hub keeps for a Rust rule; `None` for a row rule whose collection does not parse (the start checked
/// it, so this does not occur).
fn rust_rule_of(rule: &RustChannelRule) -> Option<ChannelRule> {
    match rule {
        RustChannelRule::SignedIn => Some(ChannelRule::SignedIn),
        RustChannelRule::Row { collection, can } => {
            Some(ChannelRule::Row { collection: CollectionName::parse(collection).ok()?, operation: row_can_of(*can) })
        }
        // No build: the stop of the package ends the subscriptions of its rules (`RustChannels::remove`).
        RustChannelRule::Function(_) => Some(ChannelRule::Function { build: String::new() }),
    }
}

fn handler_of(rule: Option<&RustChannelRule>) -> Option<RustRuleHandler> {
    match rule {
        Some(RustChannelRule::Function(handler)) => Some(handler.clone()),
        _ => None,
    }
}

impl RustChannels {
    /// An empty table whose `remove` tells `hub` that the channel definitions changed.
    #[must_use]
    pub fn for_hub(hub: &Arc<Hub>) -> RustChannels {
        RustChannels { table: Arc::default(), hub: Arc::downgrade(hub) }
    }

    /// Adds the channels of the active package `package`. The channels were checked
    /// ([`ferrobase_packages::package_channels::check_channels`]).
    pub fn install(&self, package: &PackageName, cx: &Arc<PackageContext>, channels: Vec<RustChannel>) {
        let mut table = self.table.write().unwrap_or_else(PoisonError::into_inner);
        for channel in channels {
            let name = format!("{package}.{}", channel.name);
            let subscribe = rust_rule_of(&channel.subscribe);
            let publish = channel.publish.as_ref().map(rust_rule_of);
            let (Some(subscribe_rule), None | Some(Some(_))) = (subscribe, &publish) else {
                // Fail closed: a channel whose rule cannot be kept does not exist.
                tracing::error!(channel = %name, "channel_refused: a row rule of the Rust channel names no collection, so the channel does not exist");
                continue;
            };
            let def = ChannelDef {
                name: name.clone(),
                subscribe: subscribe_rule,
                publish: publish.flatten(),
                max_bytes: channel.max_bytes,
                publish_per_second: channel.publish_per_second,
            };
            let entry = RustEntry {
                def,
                subscribe: handler_of(Some(&channel.subscribe)),
                publish: handler_of(channel.publish.as_ref()),
                cx: cx.clone(),
            };
            table.insert(name, entry);
        }
    }

    /// Takes away the channels of the package `package`: a package that stopped has no channel. The hub of
    /// [`RustChannels::for_hub`] then ends each open subscription of them with `channel_changed` (plan 2d-2, ruling AF), so
    /// a stopped package leaves no client-to-client relay.
    pub fn remove(&self, package: &str) {
        let prefix = format!("{package}.");
        self.table.write().unwrap_or_else(PoisonError::into_inner).retain(|name, _| !name.starts_with(&prefix));
        if let Some(hub) = self.hub.upgrade() {
            hub.recheck_channel_defs();
        }
    }

    fn find(&self, name: &str) -> Option<RustEntry> {
        self.table.read().unwrap_or_else(PoisonError::into_inner).get(name).cloned()
    }
}

/// Runs the function rule of `entry` for `request` as a task under the wall limit `limit` on `clock` (ruling 19): its `db`
/// acts for the user of the connection, with the scopes, the mark and the recheck of the binding before each write. A
/// timeout, a panic, an `Err`, and a user whom a recheck found gone are `false` with a log line, whatever the rule returned.
async fn decide_rust(
    entry: RustEntry,
    request: RuleRequest,
    (authenticator, code): (Arc<dyn Authenticator>, Arc<dyn ServerCode>),
    (clock, limit): (Arc<dyn Clock>, Duration),
) -> Result<bool, ErrorBody> {
    let RuleRequest { channel, key, rule, user, scopes, mark, binding, request_id } = request;
    let handler = match rule {
        RuleUse::Subscribe => entry.subscribe,
        RuleUse::Publish => entry.publish,
    };
    let Some(handler) = handler else {
        tracing::warn!(%channel, "channel_rule_refused: the Rust channel has no function rule for this use, so it refuses");
        return Err(ErrorBody::new("unknown_channel", "this channel has no function rule for this use".to_string()));
    };
    let scopes = scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
    let session = session_of(&binding);
    let identity = RouteIdentity { user, scopes, mark, session, recheck: Some(binding_recheck_of(authenticator, binding)) };
    let record = CallRecord::new();
    let call = RustCall::new(identity, None, request_id.clone(), request_id, serde_json::Value::Null, entry.cx, (record.clone(), code));
    // A rule whose connection went away drops this future: a write that the writer has not begun then does not run, and a
    // begun one rolls back at its commit step.
    let _abandon = AbandonOnDrop(record.clone());
    let rule_call = RustRuleCall::new(call, key);
    let mut task = Aborting(ferrobase_log::spawn(within_wall_limit(clock, limit, async move { handler(rule_call).await })));
    let ended = (&mut task.0).await;
    // The rule is over: no write of its `db` commits after this point.
    record.end().await;
    // A rule that caught the refusal of a user who is gone and returned `true` still refuses.
    if record.caller_gone() {
        tracing::warn!(%channel, "channel_rule_failed: a recheck found the user of the rule gone, so it refuses");
        return Ok(false);
    }
    match ended {
        Ok(Ok(Ok(pass))) => Ok(pass),
        Ok(Ok(Err(error))) => {
            tracing::warn!(%channel, code = error.code, message = %error.message, "channel_rule_failed: the Rust function rule gave an error, so it refuses");
            Ok(false)
        }
        Ok(Err(_)) => {
            tracing::warn!(%channel, limit_ms = limit.as_millis(), "channel_rule_failed: the Rust function rule did not end in the call limit, so it refuses");
            Ok(false)
        }
        Err(error) => {
            tracing::error!(%channel, %error, "channel_rule_failed: the task of the Rust function rule did not end (a panic), so it refuses");
            Ok(false)
        }
    }
}

fn row_can_of(can: JsRowCan) -> RowCan {
    match can {
        JsRowCan::Read => RowCan::Read,
        JsRowCan::Update => RowCan::Update,
    }
}

/// The rule that the hub keeps for `spec` of the generation of the build `build`: a function rule carries the build, so a
/// code swap that changes the build changes the definition (ruling AI).
fn rule_of(spec: &ChannelRuleSpec, build: &str) -> ChannelRule {
    match spec {
        ChannelRuleSpec::SignedIn => ChannelRule::SignedIn,
        ChannelRuleSpec::Row { collection, can } => ChannelRule::Row { collection: collection.clone(), operation: row_can_of(*can) },
        ChannelRuleSpec::Function { .. } => ChannelRule::Function { build: build.to_string() },
    }
}

/// The definition that the hub keeps for a subscription, from the entry of the table of the generation of the build
/// `build`.
fn def_of(entry: &ChannelEntry, build: &str) -> ChannelDef {
    ChannelDef {
        name: entry.full_name(),
        subscribe: rule_of(&entry.subscribe, build),
        publish: entry.publish.as_ref().map(|spec| rule_of(spec, build)),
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
        // The JS table first, then the table of the Rust packages (a name belongs to one package, and a package is one kind).
        // A pool that is gone is a server that stops: no JS channel exists then, and the stop of the Rust packages empties
        // their table.
        let js = (self.pool)().and_then(|pool| pool.find_channel_of_build(name)).map(|(entry, build)| def_of(&entry, &build));
        js.or_else(|| self.rust.find(name).map(|entry| entry.def))
    }

    fn decide(&self, request: RuleRequest) -> RuleFuture {
        let pool = (self.pool)();
        let in_js = pool.as_ref().is_some_and(|pool| pool.find_channel(&request.channel).is_some());
        if !in_js && let Some(entry) = self.rust.find(&request.channel) {
            let parts = (self.authenticator.clone(), self.code.clone());
            // A Rust rule has no CPU meter: it ends at the wall backstop of the call limit (ruling 15 of g88).
            return Box::pin(decide_rust(entry, request, parts, (self.clock.clone(), self.limits.call_wall)));
        }
        let Some(pool) = pool else {
            tracing::warn!(channel = %request.channel, "channel_rule_refused: the server stops, so the function rule refuses");
            return Box::pin(async { Err(ErrorBody::new("server_busy", "the server is stopping".to_string())) });
        };
        let (authenticator, limits) = (self.authenticator.clone(), self.limits);
        Box::pin(async move {
            let RuleRequest { channel, key, rule, user, scopes, mark, binding, request_id } = request;
            // The `db` of the rule acts for the connection: its scopes, its mark, and the recheck of its binding before each
            // write, as a function call of the socket.
            let scopes = scopes.map(|scopes| RouteScopes { read: scopes.read, write: scopes.write });
            let session = session_of(&binding);
            let identity = RouteIdentity { user, scopes, mark, session, recheck: Some(binding_recheck_of(authenticator, binding)) };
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
    queue_messages: usize,
}

impl HubChannels {
    /// The delivery to `hub`, with the bound `max_message_bytes` (`channels.maxMessageBytes`) for a channel with no
    /// `maxBytes`, and the bound `queue_messages` (`channels.queueMessages`) of the publishes that one transaction holds.
    #[must_use]
    pub fn new(hub: &Arc<Hub>, max_message_bytes: usize, queue_messages: usize) -> HubChannels {
        HubChannels { hub: Arc::downgrade(hub), max_message_bytes, queue_messages }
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

    fn queue_messages(&self) -> usize {
        self.queue_messages
    }
}

/// The publish of a Rust package goes to the hub as a server publish of JS (ruling 18): in this call, so a publish after a
/// `PackageDb::write` that returned keeps its place behind the commit of that write.
impl ChannelPublisher for HubChannels {
    fn publish(&self, channel: &str, key: Option<&str>, data: serde_json::Value) {
        AppChannels::publish(self, channel, key, data);
    }

    fn max_message_bytes(&self) -> usize {
        self.max_message_bytes
    }
}
