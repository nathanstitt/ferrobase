//! `channels.define`, the channel table of a generation and the function rules (plan 2d-2, Task 5, a security task): the
//! three rule kinds and the options, the name checks, the bad options, and the run of a function rule on a route place with
//! `ctx = { user, key, db }` (`db` acts for the user; a throw, a result that is not a boolean and a timeout are `false`).
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer (no limit comes by real time). A test waits
//! on a result, on a count of the pool, or on a gate. `HANG_GUARD` is a failure path.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Authority, CollectionName, Database, Durability, Options, PackageName, Schema, User, Value, test_id};
use ferrobase_js::channels::{ChannelEntry, ChannelRuleSpec, RowCan, RuleUse};
use ferrobase_js::{
    Bundle, CallError, LoadError, Pool, PoolSettings, RawRegistration, Registrations, RouteIdentity, RouteLimits, RuntimeSettings,
    RuntimeThread,
};
use support::{HANG_GUARD, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        }
    }
}"#;

const PRELUDE: &str = "import { channels, db, jobs } from 'ferrobase:server'
";

fn notes() -> PackageName {
    PackageName::parse("notes").unwrap()
}

fn schema() -> Schema {
    Schema::from_compiled(&notes(), SCHEMA).unwrap()
}

fn collection(name: &str) -> CollectionName {
    CollectionName::parse(name).unwrap()
}

fn user(name: &str, role: &str) -> User {
    ferrobase_data::test_user(test_id(name), role)
}

fn identity(name: &str) -> RouteIdentity {
    RouteIdentity { user: user(name, "member"), scopes: None, mark: None, recheck: None }
}

/// The limit of a call is 10 seconds of the held timer: only `advance` ends it.
fn limits() -> RouteLimits {
    RouteLimits { call: Duration::from_secs(10), stream_call: Duration::from_secs(10), wait: Duration::ZERO }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    timer: Arc<TestTimer>,
    runtime: tokio::runtime::Runtime,
    events: support::Events,
}

fn server(code: &str) -> Server {
    server_with(code, shared_settings(1, 8))
}

fn server_with(code: &str, settings: PoolSettings) -> Server {
    let events = collect_events();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let runtime = tokio_runtime_with(&events);
    Server { _dir: dir, db, pool, timer, runtime, events }
}

impl Server {
    /// Runs the `rule` of `channel` for `name` with `key`; a run that gives no answer in `HANG_GUARD` fails the test.
    fn rule(&self, channel: &str, rule: RuleUse, key: Option<&str>, name: &str) -> Result<bool, CallError> {
        let task = self.spawn_rule(channel, rule, key, name);
        self.finish(task)
    }

    /// The same, as a task: the test goes on while the rule runs.
    fn spawn_rule(&self, channel: &str, rule: RuleUse, key: Option<&str>, name: &str) -> tokio::task::JoinHandle<Result<bool, CallError>> {
        let (pool, channel, key, identity) = (self.pool.clone(), channel.to_string(), key.map(str::to_string), identity(name));
        self.runtime.spawn(async move { pool.channel_rule(&channel, rule, key, identity, "request-1".to_string(), limits()).await })
    }

    fn finish(&self, task: tokio::task::JoinHandle<Result<bool, CallError>>) -> Result<bool, CallError> {
        self.runtime.block_on(async {
            match tokio::time::timeout(HANG_GUARD, task).await {
                Ok(answer) => answer.unwrap(),
                Err(_) => panic!("the rule did not answer in {HANG_GUARD:?}"),
            }
        })
    }

    /// The answer of a rule that must not fail.
    fn decides(&self, channel: &str, rule: RuleUse, key: Option<&str>, name: &str) -> bool {
        match self.rule(channel, rule, key, name) {
            Ok(answer) => answer,
            Err(error) => panic!("the rule of {channel} failed: {error:?}"),
        }
    }

    /// Inserts a note of `owner` with full authority.
    fn note(&self, id: &str, owner: &str) {
        self.db
            .write_as(
                &Authority::Full,
                vec![ferrobase_data::Op::Insert {
                    collection: collection("notes/notes"),
                    row: [("id".to_string(), Value::Text(test_id(id))), ("owner".to_string(), Value::Text(test_id(owner)))].into(),
                }],
            )
            .unwrap();
    }
}

fn code_of(error: &CallError) -> String {
    match error {
        CallError::Thrown { code: Some(code), .. } => code.clone(),
        other => format!("{other:?}"),
    }
}

fn untimed() -> RuntimeSettings {
    RuntimeSettings { load_limit: Duration::from_secs(3600), ..RuntimeSettings::default() }
}

fn load(code: &str) -> (RuntimeThread, Vec<RawRegistration>) {
    let bundle = Bundle::single(notes(), format!("{PRELUDE}{code}"), None, "test-build");
    RuntimeThread::start(&bundle, &untimed()).unwrap_or_else(|error| panic!("the load failed: {error}"))
}

fn check(code: &str) -> Result<Registrations, LoadError> {
    let (_runtime, raw) = load(code);
    Registrations::check(raw, &schema(), &ferrobase_data::PackageAccess::single(notes()))
}

/// The code and the message of the registration error of a bundle that loads.
fn refusal_of(code: &str) -> (&'static str, String) {
    match check(code) {
        Ok(table) => panic!("the table must be refused; it is {:?}", table.channels),
        Err(LoadError::Registration { code, message, .. }) => (code, message),
        Err(other) => panic!("the error must be a registration error; it is {other:?}"),
    }
}

const KINDS: &str = "
channels.define('notes.cursors', {
    subscribe: { row: 'notes/notes', can: 'read' },
    publish: { row: 'notes/notes', can: 'update' },
    maxBytes: 2048,
    publishPerSecond: 20,
})
channels.define('notes.news', { subscribe: 'signedIn' })
channels.define('notes.room', { subscribe: async () => true, publish: () => false })
";

/// D1: each rule kind and each option is in the channel table of the generation; a function rule is the index of its own
/// registration. A name that the table does not have is `None`.
#[test]
fn define_registers_each_rule_kind() {
    let server = server(KINDS);
    let cursors = server.pool.find_channel("notes.cursors");
    assert_eq!(
        cursors,
        Some(ChannelEntry {
            package: notes(),
            name: "cursors".to_string(),
            subscribe: ChannelRuleSpec::Row { collection: collection("notes/notes"), can: RowCan::Read },
            publish: Some(ChannelRuleSpec::Row { collection: collection("notes/notes"), can: RowCan::Update }),
            max_bytes: Some(2048),
            publish_per_second: Some(20),
        })
    );
    let news = server.pool.find_channel("notes.news");
    assert_eq!(
        news,
        Some(ChannelEntry {
            package: notes(),
            name: "news".to_string(),
            subscribe: ChannelRuleSpec::SignedIn,
            publish: None,
            max_bytes: None,
            publish_per_second: None,
        })
    );
    // The two channels before it register no function: the rules of `room` are the registrations 2 and 3.
    let room = server.pool.find_channel("notes.room");
    let room = room.unwrap_or_else(|| panic!("no channel notes.room"));
    assert_eq!(
        (room.subscribe.clone(), room.publish.clone()),
        (ChannelRuleSpec::Function { index: 2 }, Some(ChannelRuleSpec::Function { index: 3 }))
    );
    assert_eq!(room.full_name(), "notes.room");
    let table = check(KINDS).unwrap();
    let names: Vec<&String> = table.channels.keys().collect();
    assert_eq!(names, ["notes.cursors", "notes.news", "notes.room"]);
    for name in ["notes.missing", "room", "other.room", "notes.room:key"] {
        assert_eq!(server.pool.find_channel(name), None, "{name}");
    }
}

/// D2: a second define of a name is `channel_name_taken`; the twin with two names loads.
#[test]
fn a_second_define_is_channel_name_taken() {
    let (code, message) =
        refusal_of("channels.define('notes.room', { subscribe: 'signedIn' })\nchannels.define('notes.room', { subscribe: () => true })\n");
    assert_eq!(code, "channel_name_taken");
    assert!(message.contains("notes.room"), "{message}");
    let table =
        check("channels.define('notes.room', { subscribe: 'signedIn' })\nchannels.define('notes.hall', { subscribe: () => true })\n")
            .unwrap();
    assert_eq!(table.channels.len(), 2);
}

/// D3: the package part of the name is the package of the module.
#[test]
fn another_package_is_channel_name_package() {
    for code in ["channels.define('other.room', { subscribe: 'signedIn' })", "channels.define('other.room', { subscribe: () => true })"] {
        let (refused, message) = refusal_of(&format!("{code}\n"));
        assert_eq!(refused, "channel_name_package", "{code}: {message}");
        assert!(message.contains("other.room") && message.contains("notes."), "{message}");
    }
    assert!(check("channels.define('notes.room', { subscribe: 'signedIn' })\n").is_ok(), "the twin: the own package loads");
}

/// D4 (B4): each bad option and each bad name is refused with `registration`, the code of a bad `routes.get` option; the
/// twins at the bounds (65,536 bytes, 50 a second) load.
#[test]
fn bad_options_are_refused() {
    let long = "a".repeat(65);
    let bad = [
        "channels.define('notes.room', { subscribe: 'signedIn', maxBytes: 65537 })".to_string(),
        "channels.define('notes.room', { subscribe: 'signedIn', maxBytes: 0 })".to_string(),
        "channels.define('notes.room', { subscribe: 'signedIn', maxBytes: 1.5 })".to_string(),
        "channels.define('notes.room', { subscribe: 'signedIn', maxBytes: '10' })".to_string(),
        "channels.define('notes.room', { subscribe: 'signedIn', maxBytes: NaN })".to_string(),
        "channels.define('notes.room', { subscribe: 'signedIn', publishPerSecond: 51 })".to_string(),
        "channels.define('notes.room', { subscribe: 'signedIn', publishPerSecond: 0 })".to_string(),
        "channels.define('notes.room', { subscribe: 'signedIn', publishPerSecond: 2.5 })".to_string(),
        "channels.define('notes.room', { subscribe: { row: 'notes/none', can: 'read' } })".to_string(),
        "channels.define('notes.room', { subscribe: { row: 'other/notes', can: 'read' } })".to_string(),
        "channels.define('notes.room', { subscribe: { row: 'notes/Notes', can: 'read' } })".to_string(),
        "channels.define('notes.room', { subscribe: { row: 42, can: 'read' } })".to_string(),
        "channels.define('notes.room', { subscribe: { can: 'read' } })".to_string(),
        "channels.define('notes.room', { subscribe: { row: 'notes/notes', can: 'delete' } })".to_string(),
        "channels.define('notes.room', { subscribe: { row: 'notes/notes', can: 'create' } })".to_string(),
        "channels.define('notes.room', { subscribe: { row: 'notes/notes' } })".to_string(),
        // An object of server code names no registration: only a function gives a function rule.
        "jobs.define('job', () => 1)\nchannels.define('notes.room', { subscribe: { function: 0 } })".to_string(),
        "channels.define('notes.room', { subscribe: 'signedIn', publish: { row: 'notes/none', can: 'read' } })".to_string(),
        "channels.define('notes.room', {})".to_string(),
        "channels.define('notes.room', { publish: 'signedIn' })".to_string(),
        "channels.define('notes.room', { subscribe: 'everyone' })".to_string(),
        "channels.define('notes.room', { subscribe: 42 })".to_string(),
        "channels.define('notes.room', { subscribe: null })".to_string(),
        "channels.define('notes.room', { subscribe: 'signedIn', publish: null })".to_string(),
        "channels.define('notes.Room', { subscribe: 'signedIn' })".to_string(),
        "channels.define('notes', { subscribe: 'signedIn' })".to_string(),
        "channels.define('notes.', { subscribe: 'signedIn' })".to_string(),
        "channels.define('notes.a.b', { subscribe: 'signedIn' })".to_string(),
        "channels.define(42, { subscribe: 'signedIn' })".to_string(),
        "channels.define(42, { subscribe: () => true })".to_string(),
        format!("channels.define('notes.{long}', {{ subscribe: 'signedIn' }})"),
    ];
    for code in bad {
        let (refused, message) = refusal_of(&format!("{code}\n"));
        assert_eq!(refused, "registration", "{code}: {message}");
        assert!(message.starts_with("channels.define:"), "{code}: {message}");
    }
    let limit = "a".repeat(64);
    let table = check(&format!(
        "channels.define('notes.top', {{ subscribe: 'signedIn', maxBytes: 65536, publishPerSecond: 50 }})
channels.define('notes.low', {{ subscribe: 'signedIn', maxBytes: 1, publishPerSecond: 1 }})
channels.define('notes.{limit}', {{ subscribe: {{ row: 'notes/notes', can: 'update' }} }})
"
    ))
    .unwrap();
    let top = &table.channels["notes.top"];
    assert_eq!((top.max_bytes, top.publish_per_second), (Some(65_536), Some(50)));
    let low = &table.channels["notes.low"];
    assert_eq!((low.max_bytes, low.publish_per_second), (Some(1), Some(1)));
    assert!(table.channels.contains_key(&format!("notes.{limit}")));
}

/// `define` after the load throws `unavailable_here`, as `routes.get` does; `publish` throws `unavailable_here` (Task 6
/// makes it).
#[test]
fn define_after_the_load_and_publish_throw() {
    let (runtime, _) = load("globalThis.late = channels\n");
    let code = runtime
        .eval_for_tests(
            "try { late.define('notes.late', { subscribe: 'signedIn' }); 'no error' } catch (error) { `${error.name} ${error.code}` }",
        )
        .unwrap();
    assert_eq!(code, "FerrobaseError unavailable_here");
    let published =
        runtime.eval_for_tests("late.publish('notes.late', {}).then(() => 'no error', (error) => `${error.name} ${error.code}`)").unwrap();
    assert_eq!(published, "FerrobaseError unavailable_here");
}

/// F1 (B3): a function rule runs on a place of the class `Route` (with the one route place taken, the next run is
/// `server_busy`); its `ctx` has only `user`, `key` and `db`, with the user and the key of the run.
#[test]
fn a_function_rule_runs_on_a_route_place() {
    let alice = test_id("alice");
    let server = server_with(
        &format!(
            "channels.define('notes.room', {{ subscribe: async (ctx) => {{
    await __test.wait('f1')
    return ctx.user.id === '{alice}' && ctx.user.role === 'member' && ctx.key === 'room-1'
        && JSON.stringify(Object.keys(ctx).sort()) === '[\"db\",\"key\",\"user\"]'
}} }})
channels.define('notes.keyed', {{ subscribe: (ctx) => ctx.key === 'room-1', publish: (ctx) => ctx.key === null }})
"
        ),
        PoolSettings { route_calls: 1, ..shared_settings(1, 8) },
    );
    let first = server.spawn_rule("notes.room", RuleUse::Subscribe, Some("room-1"), "alice");
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let busy = server.rule("notes.keyed", RuleUse::Subscribe, Some("room-1"), "alice");
    assert_eq!(busy.map_err(|error| code_of(&error)), Err("server_busy".to_string()));
    server.pool.open_for_tests("f1");
    assert_eq!(server.finish(first), Ok(true));
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    // The twins: the rule sees the key of its run, and the publish rule runs its own function.
    assert!(server.decides("notes.keyed", RuleUse::Subscribe, Some("room-1"), "alice"));
    assert!(!server.decides("notes.keyed", RuleUse::Subscribe, Some("room-2"), "alice"));
    assert!(server.decides("notes.keyed", RuleUse::Publish, None, "alice"));
    assert!(!server.decides("notes.keyed", RuleUse::Publish, Some("room-1"), "alice"));
    assert!(!server.decides("notes.room", RuleUse::Subscribe, Some("room-1"), "bob"));
}

/// A rule that is not a function, a use with no rule and a name that the table does not have run nothing: the run fails
/// with `unknown_channel`.
#[test]
fn only_a_function_rule_runs() {
    let server = server(KINDS);
    let cases = [
        ("notes.news", RuleUse::Subscribe),
        ("notes.news", RuleUse::Publish),
        ("notes.cursors", RuleUse::Subscribe),
        ("notes.missing", RuleUse::Subscribe),
    ];
    for (channel, rule) in cases {
        let answer = server.rule(channel, rule, Some("k"), "alice");
        assert_eq!(answer.map_err(|error| code_of(&error)), Err("unknown_channel".to_string()), "{channel} {rule:?}");
    }
    assert!(server.decides("notes.room", RuleUse::Subscribe, None, "alice"), "the twin: a function rule runs");
    assert!(!server.decides("notes.room", RuleUse::Publish, None, "alice"));
}

/// F2: a rule that throws is `false`, with a log line; the twin that returns `true` passes and logs nothing.
#[test]
fn a_throwing_rule_is_false() {
    let server = server(
        "channels.define('notes.throws', { subscribe: () => { throw new Error('the secret reason') } })
channels.define('notes.rejects', { subscribe: async () => { throw new Error('later') } })
channels.define('notes.passes', { subscribe: () => true })
",
    );
    assert!(server.decides("notes.passes", RuleUse::Subscribe, None, "alice"));
    assert!(server.events.named("channel_rule_failed").is_empty(), "{:?}", server.events.all());
    assert!(!server.decides("notes.throws", RuleUse::Subscribe, None, "alice"));
    assert!(!server.decides("notes.rejects", RuleUse::Subscribe, None, "alice"));
    let failed = server.events.named("channel_rule_failed");
    assert_eq!(failed.len(), 2, "{:?}", server.events.all());
    assert!(failed[0].message.contains("threw"), "{:?}", failed[0]);
}

/// F3: a result that is not a boolean is `false`, with a log line; the twins `true` and a promise of `true` pass.
#[test]
fn a_non_boolean_result_is_false() {
    let server = server(
        "channels.define('notes.text', { subscribe: () => 'true' })
channels.define('notes.one', { subscribe: () => 1 })
channels.define('notes.null', { subscribe: () => null })
channels.define('notes.none', { subscribe: () => undefined })
channels.define('notes.object', { subscribe: () => ({}) })
channels.define('notes.boxed', { subscribe: () => new Boolean(true) })
channels.define('notes.yes', { subscribe: () => true })
channels.define('notes.later', { subscribe: async () => true })
",
    );
    for name in ["notes.text", "notes.one", "notes.null", "notes.none", "notes.object", "notes.boxed"] {
        assert!(!server.decides(name, RuleUse::Subscribe, None, "alice"), "{name}");
    }
    assert_eq!(server.events.named("channel_rule_failed").len(), 6, "{:?}", server.events.all());
    assert!(server.decides("notes.yes", RuleUse::Subscribe, None, "alice"));
    assert!(server.decides("notes.later", RuleUse::Subscribe, None, "alice"));
}

/// F4: `ctx.db` acts for the user of the run: alice cannot read a note of bob (`null`), bob can (the twin). The module's
/// `db`, which has full authority, has no place in a rule.
#[test]
fn ctx_db_acts_for_the_user() {
    let server = server(
        "channels.define('notes.note', { subscribe: async (ctx) => (await ctx.db.get('notes/notes', ctx.key)) !== null })
channels.define('notes.global', { subscribe: async () => {
    try { await db.find('notes/notes', {}); return true } catch (error) { return error.code === 'unavailable_here' ? false : true }
} })
",
    );
    server.note("n1", "bob");
    let note = test_id("n1");
    assert!(!server.decides("notes.note", RuleUse::Subscribe, Some(&note), "alice"));
    assert!(server.decides("notes.note", RuleUse::Subscribe, Some(&note), "bob"));
    assert!(!server.decides("notes.global", RuleUse::Subscribe, None, "bob"));
}

/// F5: a rule that runs past the call limit is `false`, with a log line.
#[test]
fn a_rule_past_its_limit_is_false() {
    let server = server("channels.define('notes.slow', { subscribe: async () => { await __test.wait('never'); return true } })\n");
    let task = server.spawn_rule("notes.slow", RuleUse::Subscribe, None, "alice");
    server.pool.wait_for_requests_for_tests("wait:never", 1);
    server.timer.advance(Duration::from_secs(11));
    server.pool.wake_limits_for_tests();
    assert_eq!(server.finish(task), Ok(false));
    let failed = server.events.named("channel_rule_failed");
    assert_eq!(failed.len(), 1, "{:?}", server.events.all());
    assert!(failed[0].message.contains("ran out of time"), "{:?}", failed[0]);
}
