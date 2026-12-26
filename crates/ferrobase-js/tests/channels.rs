//! `channels.define`, the channel table of a generation and the function rules (plan 2d-2, Task 5, a security task): the
//! three rule kinds and the options, the name checks, the bad options, and the run of a function rule on a route place with
//! `ctx = { user, key, db }` (`db` acts for the user; a throw, a result that is not a boolean and a timeout are `false`).
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer (no limit comes by real time). A test waits
//! on a result, on a count of the pool, or on a gate. `HANG_GUARD` is a failure path.
use crate::data_support;
use crate::support;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, Options, PackageAccess, PackageName, Peers, Schema, User, Value, test_id,
};
use ferrobase_js::channels::{AppChannels, ChannelEntry, ChannelRuleOf, ChannelRuleSpec, RowCan, RuleUse};
use ferrobase_js::rpc::RpcRequest;
use ferrobase_js::{
    Bundle, CallError, Class, LoadError, Pool, PoolSettings, RawRegistration, RegistrationKind, Registrations, RouteIdentity, RouteLimits,
    RuntimeSettings, RuntimeThread, TopCall, TopTarget,
};
use serde_json::json;
use support::{HANG_GUARD, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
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
    RouteIdentity { user: user(name, "member"), scopes: None, mark: None, session: None, recheck: None }
}

/// The limit of a call is 10 seconds of the held timer: only `advance` ends it.
fn limits() -> RouteLimits {
    RouteLimits {
        call: Duration::from_secs(10),
        call_wall: Duration::from_secs(30),
        stream_call: Duration::from_secs(10),
        wait: Duration::ZERO,
    }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    after: Arc<ferrobase_js::Jobs>,
    timer: Arc<TestTimer>,
    runtime: tokio::runtime::Runtime,
    events: support::Events,
}

fn server(code: &str) -> Server {
    server_with(code, shared_settings(1, 8))
}

fn server_with(code: &str, settings: PoolSettings) -> Server {
    server_on(bundle(&format!("{PRELUDE}{code}")), settings)
}

fn server_on(bundle: Bundle, settings: PoolSettings) -> Server {
    let events = collect_events();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let runtime = tokio_runtime_with(&events);
    let after = {
        let _in = runtime.enter();
        support::after_runner(&pool, &db)
    };
    Server { _dir: dir, db, pool, after, timer, runtime, events }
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
        ferrobase_log::spawn_on(self.runtime.handle(), async move {
            pool.channel_rule(&channel, rule, key, identity, "request-1".to_string(), limits()).await
        })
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
    let bundle = support::single(notes(), format!("{PRELUDE}{code}"), None, "test-build");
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

/// `define` after the load throws `unavailable_here`, as `routes.get` does; `publish` at the load and outside a call throws
/// `unavailable_here` at once, as `kv.set` does.
#[test]
fn define_after_the_load_and_publish_throw() {
    let (runtime, _) = load(
        "globalThis.late = channels
channels.define('notes.late', { subscribe: 'signedIn' })
try { channels.publish('notes.late', {}); globalThis.atLoad = 'no error' } catch (error) { globalThis.atLoad = `${error.name} ${error.code}` }
",
    );
    let code = runtime
        .eval_for_tests(
            "try { late.define('notes.later', { subscribe: 'signedIn' }); 'no error' } catch (error) { `${error.name} ${error.code}` }",
        )
        .unwrap();
    assert_eq!(code, "FerrobaseError unavailable_here");
    assert_eq!(runtime.eval_for_tests("globalThis.atLoad").unwrap(), "FerrobaseError unavailable_here");
    let published = runtime
        .eval_for_tests("try { late.publish('notes.late', {}); 'no error' } catch (error) { `${error.name} ${error.code}` }")
        .unwrap();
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

/// `ctx.db.read` of a function rule (plan user-sql-read): a read with SQL as the user of the run, with the read rule of
/// that user. The key is a note id: each user passes only for its own note.
#[test]
fn a_function_rule_reads_with_sql_as_its_user() {
    let server = server(
        "channels.define('notes.own', { subscribe: async (ctx) => {
    const rows = await ctx.db.read(async (read) => read.all(read.sql`SELECT id FROM ${read.table('notes/notes')} WHERE id = ${ctx.key}`))
    return rows.length === 1
} })",
    );
    server.note("n1", "alice");
    server.note("n2", "bob");
    let (n1, n2) = (test_id("n1"), test_id("n2"));
    assert!(server.decides("notes.own", RuleUse::Subscribe, Some(&n1), "alice"));
    assert!(!server.decides("notes.own", RuleUse::Subscribe, Some(&n2), "alice"), "the rule of alice hides the note of bob");
    assert!(server.decides("notes.own", RuleUse::Subscribe, Some(&n2), "bob"));
}

/// Ruling 16 of user-sql-read: a function rule keeps the memory of a call (16 MiB) also in a package with
/// `routeMemoryMb: 64`; only the routes and the functions of `rpc.define` of the package get it. The rule passes only
/// for the memory of a call (a throw is `false` too, so `true` is the proof).
#[test]
fn a_function_rule_keeps_the_memory_of_a_call() {
    let code = format!(
        "channels.define('notes.memory', {{ subscribe: async () =>
    JSON.parse(await __test.request(JSON.stringify({{ op: 'test.memory' }}))).memoryBytes === {}
}})",
        support::CALL_MEMORY
    );
    let mut raised = bundle(&format!("{PRELUDE}{code}"));
    raised.route_memory.insert(notes(), 64 * 1024 * 1024);
    let server = server_on(raised, shared_settings(1, 8));
    assert!(server.decides("notes.memory", RuleUse::Subscribe, None, "alice"), "a rule of a package with routeMemoryMb: 64");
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

/// F5: a rule that runs past the call limit is `false`, with a log line. The rule waits off the CPU, so it ends at the
/// wall backstop of the limit (30 s, ruling 14 of g88).
#[test]
fn a_rule_past_its_limit_is_false() {
    let server = server("channels.define('notes.slow', { subscribe: async () => { await __test.wait('never'); return true } })\n");
    let task = server.spawn_rule("notes.slow", RuleUse::Subscribe, None, "alice");
    server.pool.wait_for_requests_for_tests("wait:never", 1);
    server.timer.advance(Duration::from_secs(31));
    server.pool.wake_limits_for_tests();
    assert_eq!(server.finish(task), Ok(false));
    let failed = server.events.named("channel_rule_failed");
    assert_eq!(failed.len(), 1, "{:?}", server.events.all());
    assert!(failed[0].message.contains("ran out of time"), "{:?}", failed[0]);
}

/// The schema of `notes` and of a second package `crm` with a collection `crm/notes`.
fn two_packages() -> Schema {
    let mut schema = schema();
    schema.merge(Schema::from_compiled(&PackageName::parse("crm").unwrap(), SCHEMA).unwrap()).unwrap();
    schema
}

/// The access of a load where `crm` is installed; `notes` has it as a peer when `peer` is true.
fn crm_access(peer: bool) -> PackageAccess {
    let crm = PackageName::parse("crm").unwrap();
    let notes_peers = if peer { Peers { required: [crm.clone()].into(), optional: Default::default() } } else { Peers::default() };
    PackageAccess::new([(notes(), notes_peers), (crm, Peers::default())].into())
}

/// A row rule of an installed package that is not a peer is `collection_not_a_peer`; the twin with the peer loads.
#[test]
fn a_row_rule_of_a_package_that_is_not_a_peer_is_refused() {
    let code = "channels.define('notes.room', { subscribe: { row: 'crm/notes', can: 'read' } })\n";
    let (_runtime, raw) = load(code);
    match Registrations::check(raw.clone(), &two_packages(), &crm_access(false)) {
        Err(LoadError::Registration { code, message, .. }) => {
            assert_eq!(code, "collection_not_a_peer", "{message}");
            assert!(message.starts_with("channels.define:") && message.contains("crm/notes"), "{message}");
        }
        other => panic!("the row rule of a package that is not a peer must be refused; it is {other:?}"),
    }
    let table = Registrations::check(raw, &two_packages(), &crm_access(true)).unwrap();
    assert_eq!(table.channels["notes.room"].subscribe, ChannelRuleSpec::Row { collection: collection("crm/notes"), can: RowCan::Read });
}

/// One raw registration of the package `notes`, as the runtime records it.
fn raw(kind: RegistrationKind, path: &str, operation: Option<&str>, payload: Option<&str>) -> RawRegistration {
    RawRegistration {
        package: notes(),
        kind,
        collection: None,
        operation: operation.map(str::to_string),
        job: (kind == RegistrationKind::Job).then(|| "job".to_string()),
        name: None,
        spec: None,
        payload: payload.map(str::to_string),
        attempts: None,
        concurrency: None,
        method: None,
        path: (kind != RegistrationKind::Job).then(|| path.to_string()),
        public: None,
        stream: None,
        scope: None,
        function: kind != RegistrationKind::Channel,
        position: "server/index.js:1:1".to_string(),
        too_long: None,
    }
}

fn rule(channel: &str, use_of: &str) -> RawRegistration {
    raw(RegistrationKind::ChannelRule, channel, Some(use_of), None)
}

fn channel(name: &str, payload: &str) -> RawRegistration {
    raw(RegistrationKind::Channel, name, None, Some(payload))
}

/// The fail-closed checks of the table: a function rule of a channel is the `ChannelRule` registration of that channel and
/// that use, and each such registration has its channel. A table that the JS half did not make whole is refused; the twin
/// loads.
#[test]
fn a_rule_index_that_is_not_the_rule_of_its_channel_is_refused() {
    let cases: Vec<(&str, Vec<RawRegistration>)> = vec![
        ("a job", vec![raw(RegistrationKind::Job, "", None, None), channel("notes.a", r#"{"subscribe":{"function":0}}"#)]),
        (
            "the rule of another channel",
            vec![
                rule("notes.a", "subscribe"),
                channel("notes.a", r#"{"subscribe":{"function":0}}"#),
                channel("notes.b", r#"{"subscribe":{"function":0}}"#),
            ],
        ),
        ("the rule of the other use", vec![rule("notes.a", "publish"), channel("notes.a", r#"{"subscribe":{"function":0}}"#)]),
        ("an index past the table", vec![channel("notes.a", r#"{"subscribe":{"function":9}}"#)]),
        (
            "a function object with another key",
            vec![rule("notes.a", "subscribe"), channel("notes.a", r#"{"subscribe":{"function":0,"row":"x"}}"#)],
        ),
        ("a rule of no channel", vec![rule("notes.a", "subscribe"), channel("notes.a", r#"{"subscribe":"signedIn"}"#)]),
        (
            "a rule whose channel names another one",
            vec![rule("notes.a", "subscribe"), rule("notes.a", "subscribe"), channel("notes.a", r#"{"subscribe":{"function":1}}"#)],
        ),
    ];
    for (case, registrations) in cases {
        match Registrations::check(registrations, &schema(), &PackageAccess::single(notes())) {
            Err(LoadError::Registration { code, message, .. }) => {
                assert_eq!(code, "registration", "{case}: {message}");
                assert!(message.starts_with("channels.define:"), "{case}: {message}");
            }
            other => panic!("{case}: the table must be refused; it is {other:?}"),
        }
    }
    let unclaimed = Registrations::check(
        vec![rule("notes.a", "subscribe"), channel("notes.a", r#"{"subscribe":"signedIn"}"#)],
        &schema(),
        &PackageAccess::single(notes()),
    );
    match unclaimed {
        Err(LoadError::Registration { message, .. }) => assert!(message.contains("is a function of no channel"), "{message}"),
        other => panic!("an unclaimed rule must be refused; it is {other:?}"),
    }
    let table = Registrations::check(
        vec![
            rule("notes.a", "subscribe"),
            rule("notes.a", "publish"),
            channel("notes.a", r#"{"subscribe":{"function":0},"publish":{"function":1}}"#),
        ],
        &schema(),
        &PackageAccess::single(notes()),
    )
    .unwrap();
    let entry = &table.channels["notes.a"];
    assert_eq!(
        (entry.subscribe.clone(), entry.publish.clone()),
        (ChannelRuleSpec::Function { index: 0 }, Some(ChannelRuleSpec::Function { index: 1 }))
    );
}

/// The attempt of a rule call runs the function only when the registration at its index is the rule of that channel and
/// use in the table of its place; else the call fails closed with no run. The twin runs.
#[test]
fn a_rule_call_whose_target_is_not_that_rule_fails_closed() {
    let server = server("channels.define('notes.a', { subscribe: () => true, publish: () => true })\n");
    let run = |index: usize, use_of: RuleUse| {
        let pool = server.pool.clone();
        server.runtime.block_on(async move {
            let place = tokio::time::timeout(HANG_GUARD, pool.place(Class::Route)).await.expect("a place").expect("a place");
            let origin = ferrobase_data::Origin::new(String::new(), None);
            let call = TopCall {
                target: TopTarget::ChannelRule { index, of: ChannelRuleOf { channel: "notes.a".to_string(), rule: use_of } },
                input: json!({ "user": { "id": test_id("alice"), "role": "member" }, "key": null }).to_string(),
                origin,
                limit: Duration::from_secs(3600),
                wall_limit: ferrobase_js::call_backstop(Duration::from_secs(3600)),
                job: None,
                route: None,
                seq: None,
                listener: None,
            };
            place.run(call).await
        })
    };
    // The index 0 is the subscribe rule, 1 the publish rule, 2 the channel.
    assert_eq!(run(0, RuleUse::Subscribe), Ok("true".to_string()));
    assert_eq!(run(1, RuleUse::Publish), Ok("true".to_string()));
    for (index, use_of) in [(0, RuleUse::Publish), (1, RuleUse::Subscribe), (2, RuleUse::Subscribe), (99, RuleUse::Subscribe)] {
        let error = run(index, use_of).unwrap_err();
        assert!(matches!(&error, CallError::UnknownJob(name) if name.starts_with("channel rule notes.a")), "{index} {use_of:?}: {error:?}");
    }
}

/// A key that is not an option of `channels.define`, or not a key of a row rule, refuses the bundle with `registration`;
/// the twins with the known keys load.
#[test]
fn unknown_keys_are_refused() {
    let bad = [
        ("channels.define('notes.room', { subscribe: 'signedIn', publishPersecond: 5 })", "publishPersecond"),
        ("channels.define('notes.room', { subscribe: 'signedIn', [Symbol('s')]: 1 })", "<symbol>"),
        ("channels.define('notes.room', { subscribe: { row: 'notes/notes', can: 'read', cann: 'x' } })", "cann"),
        ("channels.define('notes.room', { subscribe: 'signedIn', publish: { row: 'notes/notes', can: 'read', id: 1 } })", "id"),
        ("channels.define('notes.room', [])", "length"),
    ];
    for (code, key) in bad {
        let (refused, message) = refusal_of(&format!("{code}\n"));
        assert_eq!(refused, "registration", "{code}: {message}");
        assert!(message.starts_with("channels.define:") && message.contains(&format!("`{key}`")), "{code}: {message}");
    }
    let table = check(
        "channels.define('notes.room', { subscribe: { row: 'notes/notes', can: 'read' }, publish: 'signedIn', maxBytes: 9, publishPerSecond: 2 })\n",
    )
    .unwrap();
    assert_eq!(table.channels["notes.room"].publish_per_second, Some(2));
}

/// A rule acts only for its user: the view `admin` (full authority) is refused in a rule call, also when the request names
/// it. The twin: a function of `rpc.define` keeps `ctx.admin.db`.
#[test]
fn a_rule_has_no_admin_view() {
    let ask = "JSON.parse(await __test.request(JSON.stringify({ op: 'get', name: 'x', view: 'admin', as: null, collection: 'notes/notes', id: ctx.key })))";
    let server = server(&format!(
        "import {{ rpc }} from 'ferrobase:server'
channels.define('notes.reads', {{ subscribe: async (ctx) => {{ const answer = {ask}; return answer.record !== undefined && answer.record !== null }} }})
channels.define('notes.refused', {{ subscribe: async (ctx) => {{ const answer = {ask}; return answer.error !== undefined && answer.error.code === 'unavailable_here' }} }})
rpc.define('notes.admin', async (args, ctx) => {{ const answer = JSON.parse(await __test.request(JSON.stringify({{ op: 'get', name: 'x', view: 'admin', as: null, collection: 'notes/notes', id: args.id }}))); return answer.record === null ? null : answer.record.owner }})
"
    ));
    server.note("n1", "bob");
    let note = test_id("n1");
    assert!(!server.decides("notes.reads", RuleUse::Subscribe, Some(&note), "alice"));
    assert!(server.decides("notes.refused", RuleUse::Subscribe, Some(&note), "alice"));
    let found = server.pool.find_function("notes.admin").unwrap_or_else(|| panic!("no function notes.admin"));
    let (pool, request) = (
        server.pool.clone(),
        RpcRequest {
            args: json!({ "id": note }),
            call_id: "call-1".to_string(),
            request_id: "request-1".to_string(),
            identity: identity("alice"),
            client: None,
        },
    );
    let answer = server.runtime.block_on(async move { tokio::time::timeout(HANG_GUARD, pool.rpc(found, request, limits())).await });
    let answer = answer.unwrap_or_else(|_| panic!("the call did not answer in {HANG_GUARD:?}"));
    assert_eq!(answer.map(|answer| answer.value), Ok(json!(test_id("bob"))));
}

/// A rule acts only for its user and is no route or rpc call: it has no `ctx.auth`, and the raw request `auth.events` is
/// `unavailable_here` in it (the read of the auth event log by managers, Task 4). The service is never called.
#[test]
fn a_rule_has_no_read_of_the_auth_event_log() {
    let server = server(
        "channels.define('notes.audit', { subscribe: async (ctx) => {
    const answer = JSON.parse(await __test.request(JSON.stringify({ op: 'auth.events', h: 1 })))
    return ctx.auth === undefined && answer.error !== undefined && answer.error.code === 'unavailable_here'
} })
",
    );
    let events = Arc::new(support::RecordingEvents::default());
    server.pool.attach_auth_events(events.clone());
    assert!(server.decides("notes.audit", RuleUse::Subscribe, None, "alice"));
    assert!(events.calls().is_empty(), "a rule never reaches the service");
}

// Task 6: `channels.publish`.

/// One publish that the channel service got: the channel, the key and the data.
type Seen = (String, Option<String>, serde_json::Value);

/// A channel service that records each publish. `max` is its bound for a channel with no `maxBytes`; `queue` the most
/// publishes that one transaction holds.
struct Recorder {
    seen: Mutex<Vec<Seen>>,
    max: usize,
    queue: usize,
}

/// The `queue` of `Recorder::attach`.
const QUEUE: usize = 3;

impl AppChannels for Recorder {
    fn publish(&self, channel: &str, key: Option<&str>, data: serde_json::Value) {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).push((channel.to_string(), key.map(str::to_string), data));
    }

    fn max_message_bytes(&self) -> usize {
        self.max
    }

    fn queue_messages(&self) -> usize {
        self.queue
    }
}

impl Recorder {
    /// A recorder that the pool of `server` uses.
    fn attach(server: &Server) -> Arc<Recorder> {
        let recorder = Arc::new(Recorder { seen: Mutex::new(Vec::new()), max: 32, queue: QUEUE });
        server.pool.attach_channels(recorder.clone());
        recorder
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

fn seen(channel: &str, key: Option<&str>, data: serde_json::Value) -> Seen {
    (channel.to_string(), key.map(str::to_string), data)
}

/// The channels and the functions of the publish tests. `attempt` gives `ok`, or the code of the throw (the name of an
/// error with no code).
const PUBLISH: &str = "import { hooks, rpc } from 'ferrobase:server'
channels.define('notes.room', { subscribe: 'signedIn' })
hooks.after('notes/notes', 'create', async () => { await channels.publish('notes.room', { after: 'create' }) })
jobs.define('announce', async ({ payload }) => { await channels.publish('notes.room', { job: payload.n }) })
channels.define('notes.small', { subscribe: 'signedIn', maxBytes: 16 })
channels.define('notes.cursors', { subscribe: { row: 'notes/notes', can: 'read' } })
channels.define('notes.ruled', { subscribe: async () => { await channels.publish('notes.room', { from: 'rule' }); return true } })
const attempt = async (run) => { try { await run(); return 'ok' } catch (error) { return error.code === undefined ? error.name : error.code } }
rpc.define('notes.publish', async (args) => attempt(() => channels.publish(args.channel, args.data)))
rpc.define('notes.undefined', async () => attempt(() => channels.publish('notes.room', undefined)))
rpc.define('notes.number', async () => attempt(() => channels.publish(7, {})))
rpc.define('notes.inTx', async (args, ctx) => {
    const answer = await ctx.db.transaction(async () => {
        await channels.publish('notes.room:k1', { n: 1 })
        await channels.publish('notes.room', { n: 2 })
        await __test.wait('t1')
        return 'committed'
    })
    await channels.publish('notes.room', { n: 3 })
    return answer
})
rpc.define('notes.rollback', async (args, ctx) => {
    let published = false
    try {
        await ctx.db.transaction(async () => {
            await channels.publish('notes.room:k1', { n: 4 })
            published = true
            throw new Error('no')
        })
    } catch {
        return published ? 'rolled back' : 'not published'
    }
    return 'committed'
})
rpc.define('notes.manyInTx', async (args, ctx) => ctx.db.transaction(async () => {
    for (let n = 0; n < args.count; n++) {
        const code = await attempt(() => channels.publish('notes.room', { n }))
        if (code !== 'ok') return { sent: n, code }
    }
    return { sent: args.count, code: 'ok' }
}))
";

impl Server {
    /// Starts the function `function` for alice with `args`, as a task.
    fn spawn_call(&self, function: &str, args: serde_json::Value) -> tokio::task::JoinHandle<serde_json::Value> {
        let found = self.pool.find_function(function).unwrap_or_else(|| panic!("no function {function}"));
        let request = RpcRequest {
            args,
            call_id: "call-1".to_string(),
            request_id: "request-1".to_string(),
            identity: identity("alice"),
            client: None,
        };
        let pool = self.pool.clone();
        ferrobase_log::spawn_on(self.runtime.handle(), async move {
            match pool.rpc(found, request, limits()).await {
                Ok(answer) => answer.value,
                Err(failure) => panic!("the call failed: {failure:?}"),
            }
        })
    }

    /// The value of the function `function` for alice with `args`.
    fn call(&self, function: &str, args: serde_json::Value) -> serde_json::Value {
        let task = self.spawn_call(function, args);
        self.runtime.block_on(async {
            match tokio::time::timeout(HANG_GUARD, task).await {
                Ok(answer) => answer.unwrap(),
                Err(_) => panic!("the call did not answer in {HANG_GUARD:?}"),
            }
        })
    }

    /// The answer of `channels.publish(channel, data)` in a function.
    fn publish(&self, channel: &str, data: serde_json::Value) -> serde_json::Value {
        self.call("notes.publish", json!({ "channel": channel, "data": data }))
    }
}

/// T0: a publish outside a transaction goes to the service at once, with its channel, its key and its data, in a function
/// and in a rule. Data that is not JSON and a channel that is not text are a `TypeError`.
#[test]
fn a_publish_outside_a_transaction_is_delivered() {
    let server = server(PUBLISH);
    let recorder = Recorder::attach(&server);
    assert_eq!(server.publish("notes.room:k1", json!({ "a": [1, "two"] })), json!("ok"));
    assert_eq!(server.publish("notes.room", json!(null)), json!("ok"));
    assert!(server.decides("notes.ruled", RuleUse::Subscribe, None, "alice"));
    assert_eq!(
        recorder.seen(),
        vec![
            seen("notes.room", Some("k1"), json!({ "a": [1, "two"] })),
            seen("notes.room", None, json!(null)),
            seen("notes.room", None, json!({ "from": "rule" })),
        ]
    );
    assert_eq!(server.call("notes.undefined", json!(null)), json!("TypeError"));
    assert_eq!(server.call("notes.number", json!(null)), json!("TypeError"));
    assert_eq!(recorder.seen().len(), 3);
    // An after hook of a write and a job publish too.
    server.note("n1", "alice");
    server.runtime.block_on(support::settle(&server.after));
    let pool = server.pool.clone();
    let ran = server
        .runtime
        .block_on(async move { tokio::time::timeout(HANG_GUARD, pool.run_job_for_tests("job-1", "announce", "{\"n\":7}")).await });
    assert!(matches!(ran, Ok(Ok(_))), "{ran:?}");
    let later: Vec<Seen> = recorder.seen().into_iter().skip(3).collect();
    assert_eq!(
        later,
        vec![seen("notes.room", None, json!({ "after": "create" })), seen("notes.room", None, json!({ "job": 7 }))],
        "{:?}",
        server.events.all()
    );
}

/// G115: `channels.publish` reads its data in one pass, so a getter runs once. A cycle with two paths back to itself is
/// refused at once, with the error of data that is not JSON, and nothing goes out.
#[test]
fn a_publish_reads_its_data_once() {
    let server = server(
        "import { rpc } from 'ferrobase:server'
channels.define('notes.room', { subscribe: 'signedIn' })
rpc.define('notes.reads', async () => { let reads = 0; await channels.publish('notes.room', { get a() { reads += 1; return reads } }); return reads })
rpc.define('notes.cycle', async () => {
    const wide = {}; wide.x = wide; wide.y = wide
    try { await channels.publish('notes.room', wide); return 'ok' } catch (error) { return `${error.name} ${error.message}` }
})
",
    );
    let recorder = Recorder::attach(&server);
    assert_eq!(server.call("notes.reads", json!(null)), json!(1));
    assert_eq!(recorder.seen(), vec![seen("notes.room", None, json!({ "a": 1 }))]);
    assert_eq!(server.call("notes.cycle", json!(null)), json!("TypeError channels.publish: the data must be JSON"));
    assert_eq!(recorder.seen().len(), 1, "the cycle went out");
}

/// T1 (B1): a publish inside `db.transaction` waits for the commit. While the callback waits on its gate, the service has
/// nothing; after the commit it has both messages in their order, then the publish after the transaction.
#[test]
fn a_publish_in_a_transaction_waits_for_the_commit() {
    let server = server(PUBLISH);
    let recorder = Recorder::attach(&server);
    let task = server.spawn_call("notes.inTx", json!(null));
    server.pool.wait_for_requests_for_tests("wait:t1", 1);
    assert_eq!(recorder.seen(), Vec::<Seen>::new(), "a publish of an open transaction went out");
    server.pool.open_for_tests("t1");
    let answer = server.runtime.block_on(async {
        match tokio::time::timeout(HANG_GUARD, task).await {
            Ok(answer) => answer.unwrap(),
            Err(_) => panic!("the call did not answer in {HANG_GUARD:?}"),
        }
    });
    assert_eq!(answer, json!("committed"));
    assert_eq!(
        recorder.seen(),
        vec![
            seen("notes.room", Some("k1"), json!({ "n": 1 })),
            seen("notes.room", None, json!({ "n": 2 })),
            seen("notes.room", None, json!({ "n": 3 })),
        ]
    );
}

/// T2: a rollback drops the publish of its transaction: the publish resolved, the callback threw, and the service got
/// nothing. The twin: a publish after it goes out.
#[test]
fn a_rollback_drops_the_publish() {
    let server = server(PUBLISH);
    let recorder = Recorder::attach(&server);
    assert_eq!(server.call("notes.rollback", json!(null)), json!("rolled back"));
    assert_eq!(recorder.seen(), Vec::<Seen>::new(), "the publish of a rolled-back transaction went out");
    assert_eq!(server.publish("notes.room:k1", json!({ "n": 5 })), json!("ok"));
    assert_eq!(recorder.seen(), vec![seen("notes.room", Some("k1"), json!({ "n": 5 }))]);
}

/// T2b (ruling AG): one transaction holds at most `queueMessages` publishes (`QUEUE`, 3, here). The fourth throws
/// `rate_limited`; the callback catches it and returns, and the commit hands on the three that the transaction held. The
/// twin: a transaction of exactly three passes. Publishes outside a transaction have no such bound.
#[test]
fn the_publishes_that_a_transaction_holds_are_bounded() {
    let server = server(PUBLISH);
    let recorder = Recorder::attach(&server);
    assert_eq!(server.call("notes.manyInTx", json!({ "count": QUEUE })), json!({ "sent": QUEUE, "code": "ok" }));
    assert_eq!(recorder.seen().len(), QUEUE);
    assert_eq!(server.call("notes.manyInTx", json!({ "count": QUEUE + 1 })), json!({ "sent": QUEUE, "code": "rate_limited" }));
    let held: Vec<Seen> = (0..QUEUE).map(|n| seen("notes.room", None, json!({ "n": n }))).collect();
    assert_eq!(recorder.seen()[QUEUE..], held[..], "the commit handed on the publishes that the transaction held");
    for n in 0..=QUEUE {
        assert_eq!(server.publish("notes.room", json!({ "n": n })), json!("ok"));
    }
    assert_eq!(recorder.seen().len(), 3 * QUEUE + 1);
}

/// T3: a package publishes only to its own channels: `crm` to a channel of `notes` is `channel_name_package`; a channel
/// that no package defines is `unknown_channel`. The twin: `crm` to its own channel goes out.
#[test]
fn another_package_is_refused() {
    let crm = PackageName::parse("crm").unwrap();
    let crm_code = "import { channels, rpc } from 'ferrobase:server'
channels.define('crm.room', { subscribe: 'signedIn' })
rpc.define('crm.publish', async (args) => { try { await channels.publish(args.channel, {}); return 'ok' } catch (error) { return error.code } })
";
    let entries = [(notes(), format!("{PRELUDE}{PUBLISH}")), (crm.clone(), crm_code.to_string())];
    let bundle = Bundle {
        modules: entries
            .iter()
            .map(|(package, code)| ferrobase_js::BundleModule {
                name: format!("server/{package}.js"),
                code: support::fingerprinted(code),
                map: None,
            })
            .collect(),
        packages: entries
            .iter()
            .map(|(package, _)| ferrobase_js::BundlePackage { package: package.clone(), entry: format!("server/{package}.js") })
            .collect(),
        access: PackageAccess::new([(notes(), Peers::default()), (crm.clone(), Peers::default())].into()),
        grants: ferrobase_data::PackageGrants::app_code([notes(), crm]),
        build_id: "publish".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    };
    let server = server_on(bundle, shared_settings(1, 8));
    let recorder = Recorder::attach(&server);
    let from_crm = |channel: &str| server.call("crm.publish", json!({ "channel": channel }));
    assert_eq!(from_crm("notes.room"), json!("channel_name_package"));
    assert_eq!(from_crm("notes.room:k1"), json!("channel_name_package"));
    assert_eq!(from_crm("crm.none"), json!("unknown_channel"));
    assert_eq!(server.publish("notes.none", json!({})), json!("unknown_channel"));
    assert_eq!(server.publish("crm.room", json!({})), json!("channel_name_package"));
    assert_eq!(recorder.seen(), Vec::<Seen>::new());
    assert_eq!(from_crm("crm.room"), json!("ok"));
    assert_eq!(recorder.seen(), vec![seen("crm.room", None, json!({}))]);
}

/// T4: the JSON text of the data must fit the channel's `maxBytes`, else the service's bound (`message_too_large`); the
/// twins at each bound go out.
#[test]
fn too_large_is_refused() {
    let server = server(PUBLISH);
    let recorder = Recorder::attach(&server);
    // `{"a":"…"}` is 8 bytes and the text.
    let data = |length: usize| json!({ "a": "x".repeat(length) });
    assert_eq!(server.publish("notes.small", data(9)), json!("message_too_large"));
    assert_eq!(server.publish("notes.room", data(25)), json!("message_too_large"));
    assert_eq!(recorder.seen(), Vec::<Seen>::new());
    assert_eq!(server.publish("notes.small", data(8)), json!("ok"));
    assert_eq!(server.publish("notes.room", data(24)), json!("ok"));
    assert_eq!(recorder.seen(), vec![seen("notes.small", None, data(8)), seen("notes.room", None, data(24))]);
}

/// The key rules of a `chsub` (Task 2): 1 to 128 bytes, no control character, no U+2028 or U+2029; a channel with a row
/// rule takes a row id. The twins at the bounds go out.
#[test]
fn a_bad_key_is_refused() {
    let server = server(PUBLISH);
    let recorder = Recorder::attach(&server);
    let long = "k".repeat(129);
    let row = test_id("n1");
    for channel in [
        "notes.room:".to_string(),
        format!("notes.room:{long}"),
        "notes.room:a\u{1}b".to_string(),
        "notes.room:a\u{7f}b".to_string(),
        "notes.room:a\u{2028}b".to_string(),
        "notes.room:a\u{2029}b".to_string(),
        "notes.cursors".to_string(),
        "notes.cursors:room-1".to_string(),
    ] {
        assert_eq!(server.publish(&channel, json!({})), json!("invalid_channel_key"), "{channel:?}");
    }
    assert_eq!(recorder.seen(), Vec::<Seen>::new());
    let longest = "k".repeat(128);
    assert_eq!(server.publish(&format!("notes.room:{longest}"), json!({})), json!("ok"));
    assert_eq!(server.publish(&format!("notes.cursors:{row}"), json!({})), json!("ok"));
    assert_eq!(server.publish("notes.room:a:b", json!({})), json!("ok"));
    assert_eq!(
        recorder.seen(),
        vec![
            seen("notes.room", Some(&longest), json!({})),
            seen("notes.cursors", Some(&row), json!({})),
            seen("notes.room", Some("a:b"), json!({})),
        ]
    );
}

/// T5: with no channel service, `channels.publish` is `unavailable_here`. The twin:
/// with the service attached, the same publish goes out.
#[test]
fn no_service_is_unavailable_here() {
    let server = server(PUBLISH);
    assert_eq!(server.publish("notes.room", json!({})), json!("unavailable_here"));
    let recorder = Recorder::attach(&server);
    assert_eq!(server.publish("notes.room", json!({})), json!("ok"));
    assert_eq!(recorder.seen(), vec![seen("notes.room", None, json!({}))]);
}
