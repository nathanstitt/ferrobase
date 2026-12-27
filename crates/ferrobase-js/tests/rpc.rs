//! `rpc.define`, the function table and `Pool::rpc` (plan 2d-1, Task 4, a security task): the place of the class `Route`,
//! the context, the commit sequence of a call, the answers of a throw, the names, and the rights of the caller (the scope
//! check, the recheck before a write, begin and commit, the authority of `ctx.db`).
//!
//! Test rules: no sleep, no bound on elapsed time. The pool has a held timer (no limit comes by real time). A test waits
//! on a result, on a count of the pool, or on a gate. `HANG_GUARD` is a failure path.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ferrobase_data::{Authority, CollectionName, Database, Durability, Options, PackageName, Schema, User, Value, test_id};
use ferrobase_js::rpc::{FunctionScope, RpcAnswer, RpcFailure, RpcRequest};
use ferrobase_js::{
    Bundle, CallError, CallerCheck, CallerGone, ClientAddress, LoadError, Pool, PoolSettings, RawRegistration, Recheck, Registrations,
    RouteIdentity, RouteLimits, RouteScopes, RuntimeSettings, RuntimeThread, TokenKey,
};
use serde_json::{Value as Json, json};
use support::{HANG_GUARD, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "data": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        },
        "vault": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": { "_user": { "role": { "_eq": "admin" } } },
                "create": {},
                "update": {},
                "delete": {}
            }
        }
    }
}"#;

const PRELUDE: &str = "import { rpc, reject, db, kv, jobs, codes } from 'ferrobase:server'
";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn collection(name: &str) -> CollectionName {
    CollectionName::parse(name).unwrap()
}

fn user(name: &str, role: &str) -> User {
    ferrobase_data::test_user(test_id(name), role)
}

/// Alice, a member, who signed in with a session (no scopes).
fn alice() -> RouteIdentity {
    RouteIdentity { user: user("alice", "member"), scopes: None, mark: None, session: None, recheck: None }
}

fn limits() -> RouteLimits {
    RouteLimits {
        call: Duration::from_secs(10),
        call_wall: Duration::from_secs(30),
        stream_call: Duration::from_secs(10),
        wait: Duration::ZERO,
    }
}

fn settings() -> PoolSettings {
    shared_settings(1, 8)
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    after: Arc<ferrobase_js::Jobs>,
    runtime: tokio::runtime::Runtime,
    events: support::Events,
}

fn server(code: &str) -> Server {
    server_with(code, settings())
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
    pool.attach_token_key(Arc::new(FixedKey));
    let runtime = tokio_runtime_with(&events);
    let after = {
        let _in = runtime.enter();
        support::after_runner(&pool, &db)
    };
    Server { _dir: dir, db, pool, after, runtime, events }
}

/// The keys of `codes` and `tokens`: a keyed hash with fixed keys.
struct FixedKey;

fn mac_of(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    use hmac::{KeyInit, Mac};
    let mut mac = <hmac::Hmac<sha2::Sha256> as KeyInit>::new_from_slice(key).unwrap();
    for part in parts {
        mac.update(&u64::try_from(part.len()).unwrap().to_be_bytes());
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

impl TokenKey for FixedKey {
    fn token_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], ferrobase_data::DbError> {
        Ok(mac_of(b"test token key", parts))
    }

    fn code_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], ferrobase_data::DbError> {
        Ok(mac_of(b"test code key", parts))
    }
}

fn request(args: Json, identity: RouteIdentity) -> RpcRequest {
    RpcRequest { args, call_id: "call-1".to_string(), request_id: "request-1".to_string(), identity, client: None }
}

impl Server {
    /// Calls `name` with `args` as `identity`; a call that gives no answer in `HANG_GUARD` fails the test.
    fn call(&self, name: &str, args: Json, identity: RouteIdentity) -> Result<RpcAnswer, RpcFailure> {
        self.call_from(name, args, identity, None)
    }

    /// The same, from the client address `client`.
    fn call_from(&self, name: &str, args: Json, identity: RouteIdentity, client: Option<ClientAddress>) -> Result<RpcAnswer, RpcFailure> {
        let found = self.pool.find_function(name);
        assert!(found.is_some(), "the pool finds no function {name}");
        let (pool, found) = (self.pool.clone(), found.unwrap_or_else(|| panic!("no function {name}")));
        let request = RpcRequest { client, ..request(args, identity) };
        self.runtime.block_on(async move {
            match tokio::time::timeout(HANG_GUARD, pool.rpc(found, request, limits())).await {
                Ok(answer) => answer,
                Err(_) => panic!("the call did not answer in {HANG_GUARD:?}"),
            }
        })
    }

    /// The same, as a task: the test goes on while the call runs.
    fn spawn_call(&self, name: &str, args: Json, identity: RouteIdentity) -> tokio::task::JoinHandle<Result<RpcAnswer, RpcFailure>> {
        let found = self.pool.find_function(name);
        assert!(found.is_some(), "the pool finds no function {name}");
        let (pool, found) = (self.pool.clone(), found.unwrap_or_else(|| panic!("no function {name}")));
        ferrobase_log::spawn_on(self.runtime.handle(), async move { pool.rpc(found, request(args, identity), limits()).await })
    }

    /// Waits until a call waits at the gate `name`.
    fn wait_at(&self, gate: &str) {
        self.pool.wait_for_requests_for_tests(&format!("wait:{gate}"), 1);
    }

    fn finish(&self, task: tokio::task::JoinHandle<Result<RpcAnswer, RpcFailure>>) -> Result<RpcAnswer, RpcFailure> {
        self.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, task).await.expect("an answer").unwrap() })
    }

    fn ok(&self, name: &str, args: Json) -> RpcAnswer {
        match self.call(name, args, alice()) {
            Ok(answer) => answer,
            Err(failure) => panic!("{name} failed: {failure:?}"),
        }
    }

    fn failed(&self, name: &str, args: Json) -> RpcFailure {
        match self.call(name, args, alice()) {
            Ok(answer) => panic!("{name} must fail; it gave {answer:?}"),
            Err(failure) => failure,
        }
    }

    /// The sequence number of the last commit of the database.
    fn db_seq(&self) -> u64 {
        self.db.seq().unwrap()
    }

    fn count(&self, owner: &str) -> i64 {
        let owner = owner.to_string();
        self.db
            .read_for_tests(move |conn| conn.query_row("SELECT count(*) FROM \"notes_notes\" WHERE owner = ?1", [owner], |row| row.get(0)))
            .unwrap()
    }

    fn table_count(&self, table: &str) -> i64 {
        let sql = match table {
            "_jobs" => "SELECT count(*) FROM _jobs",
            "_kv" => "SELECT count(*) FROM _kv",
            "_kv_limits" => "SELECT count(*) FROM _kv_limits",
            "_route_codes" => "SELECT count(*) FROM _route_codes",
            "used codes" => "SELECT count(*) FROM _route_codes WHERE used_at IS NOT NULL",
            other => panic!("no count statement for {other}"),
        };
        self.db.read_for_tests(move |conn| conn.query_row(sql, [], |row| row.get(0))).unwrap()
    }
}

fn code_of(failure: &RpcFailure) -> String {
    match &*failure.error {
        CallError::Thrown { code: Some(code), .. } => code.clone(),
        other => format!("{other:?}"),
    }
}

fn alice_id() -> String {
    test_id("alice")
}

/// P1 (B3): a call runs on a place of the class `Route`: it counts as a call of the pool, and with each route place taken
/// the next call is `server_busy`.
#[test]
fn a_function_runs_on_a_route_place() {
    let server = server_with(
        "rpc.define('notes.add', async () => { await __test.wait('p1'); return { n: 1 } })
rpc.define('notes.ping', () => 'pong')",
        PoolSettings { route_calls: 1, ..settings() },
    );
    let first = server.spawn_call("notes.add", Json::Null, alice());
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let busy = server.failed("notes.ping", Json::Null);
    assert_eq!(code_of(&busy), "server_busy");
    assert_eq!(busy.seq, None);
    server.pool.open_for_tests("p1");
    let answer = server.finish(first).unwrap();
    assert_eq!((answer.value, answer.seq), (json!({ "n": 1 }), None));
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    assert_eq!(server.ok("notes.ping", Json::Null).value, json!("pong"));
}

/// Ruling 16 of user-sql-read: a function of `rpc.define` reads with `ctx.db.read` as a route does, so it has the route
/// memory of its package (`routeMemoryMb`): its runtime and its `read.all` cap are 64 MiB in a package with
/// `routeMemoryMb: 64`. A function of a package with no value has the memory of a call (16 MiB).
#[test]
fn a_function_has_the_route_memory_of_its_package() {
    const MEMORY: &str =
        "rpc.define('notes.memory', async () => JSON.parse(await __test.request(JSON.stringify({ op: 'test.memory' }))).memoryBytes)";
    let mut raised = bundle(&format!("{PRELUDE}{MEMORY}"));
    raised.route_memory.insert(PackageName::parse("notes").unwrap(), 64 * 1024 * 1024);
    let raised = server_on(raised, settings());
    assert_eq!(raised.ok("notes.memory", Json::Null).value, json!(64 * 1024 * 1024), "a function of a package with routeMemoryMb: 64");
    let normal = server(MEMORY);
    assert_eq!(normal.ok("notes.memory", Json::Null).value, json!(support::CALL_MEMORY), "a function of a package with no routeMemoryMb");
}

/// P2: the context has the caller, its session, `db`, `admin`, `auth` and the call id, and no `params` and no `route`.
#[test]
fn ctx_has_the_route_fields_and_the_call_id() {
    let server = server(
        "rpc.define('notes.ctx', (args, ctx) => ({ id: ctx.user.id, role: ctx.user.role, call: ctx.call.id, session: ctx.session, keys: Object.keys(ctx).sort(), args }))",
    );
    let answer = server.ok("notes.ctx", json!({ "a": [1, 2] }));
    assert_eq!(
        answer.value,
        json!({
            "id": alice_id(),
            "role": "member",
            "call": "call-1",
            "session": { "kind": "user", "package": null, "reason": null },
            "keys": ["admin", "auth", "call", "client", "db", "limit", "session", "user"],
            "args": { "a": [1, 2] },
        })
    );
    assert_eq!(answer.seq, None);
}

/// G19: `ctx.client` of an RPC function is the client address that the server gave the call, frozen; `null` for a call
/// with no socket peer.
#[test]
fn an_rpc_call_gives_ctx_client_or_null() {
    let server = server(
        "rpc.define('notes.client', (args, ctx) => ({ client: ctx.client, frozen: ctx.client === null || Object.isFrozen(ctx.client) }))",
    );
    let address: std::net::IpAddr = "203.0.113.9".parse().unwrap();
    let client = ClientAddress { address, network: "203.0.113.9/32".parse().unwrap() };
    let given = server.call_from("notes.client", Json::Null, alice(), Some(client)).expect("the call answers");
    assert_eq!(given.value, json!({ "client": { "address": "203.0.113.9", "network": "203.0.113.9/32" }, "frozen": true }));
    let none = server.call_from("notes.client", Json::Null, alice(), None).expect("the call answers");
    assert_eq!(none.value, json!({ "client": null, "frozen": true }));
}

/// G19, ruling 6: `ctx.limit` of an RPC function is the same function object as `kv.limit`.
#[test]
fn ctx_limit_is_kv_limit_in_an_rpc_function() {
    let server = server("rpc.define('notes.limit', (args, ctx) => typeof kv.limit === 'function' && ctx.limit === kv.limit)");
    assert_eq!(server.ok("notes.limit", Json::Null).value, json!(true));
}

const WRITES: &str = "
rpc.define('notes.writes', async (args, ctx) => {
    await ctx.db.create('notes/notes', { owner: ctx.user.id, title: 'one' })
    await ctx.db.transaction(async (tx) => {
        await tx.create('notes/notes', { owner: ctx.user.id, title: 'two' })
        await tx.create('notes/notes', { owner: ctx.user.id, title: 'three' })
    })
    return null
})
rpc.define('notes.transactionThenWrite', async (args, ctx) => {
    await ctx.db.transaction(async (tx) => {
        await tx.create('notes/notes', { owner: ctx.user.id, title: 'tx' })
    })
    return null
})
rpc.define('notes.read', async (args, ctx) => (await ctx.db.find('notes/notes', {})).length)
rpc.define('notes.readInTransaction', async (args, ctx) =>
    ctx.db.transaction(async (tx) => (await tx.find('notes/notes', {})).length)
)
rpc.define('notes.writeOnce', async (args, ctx) => {
    await ctx.db.create('notes/notes', { owner: ctx.user.id, title: 'by writer' })
    return null
})
rpc.define('notes.refused', async (args, ctx) => {
    await ctx.db.create('notes/notes', { owner: ctx.user.id, title: 'passes' })
    await ctx.db.create('notes/notes', { owner: 'someone-else', title: 'refused' })
})
rpc.define('notes.rawSql', async (args, ctx) => {
    await ctx.admin.db.sql`INSERT INTO notes_notes (id, title, owner) VALUES (${args.id}, 'raw', ${ctx.user.id})`
    return null
})
rpc.define('notes.rawNoChange', async (args, ctx) => {
    await ctx.admin.db.sql`UPDATE notes_notes SET title = 'x' WHERE id = ${args.id}`
    return null
})
rpc.define('notes.rawRead', async (args, ctx) => (await ctx.admin.db.sql`SELECT count(*) AS n FROM notes_notes`)[0].n)
";

/// Q1: a function that writes once outside a transaction and then in one gives the sequence of the last commit, which is
/// larger than the first.
#[test]
fn the_seq_is_the_largest_commit() {
    let server = server(WRITES);
    let before = server.db_seq();
    let answer = server.ok("notes.writes", Json::Null);
    let after = server.db_seq();
    // The insert outside a transaction is `before + 1`; the transaction is one commit, `before + 2`.
    assert_eq!(after, before + 2);
    assert_eq!(answer.seq, Some(before + 2), "the transaction's commit, not the first insert");
    assert_eq!(server.count(&alice_id()), 3);
    // The twin: a transaction alone gives its own commit.
    let single = server.ok("notes.transactionThenWrite", Json::Null);
    assert_eq!(single.seq, Some(after + 1));
}

/// Q2: a function with no write has no sequence, also one that reads.
#[test]
fn a_function_with_no_write_has_no_seq() {
    let server = server(WRITES);
    server.ok("notes.writes", Json::Null);
    let answer = server.ok("notes.read", Json::Null);
    assert_eq!((answer.value, answer.seq), (json!(3), None));
}

/// Q3: a refused write keeps the sequence of the earlier write; the failure is `rule_denied`.
#[test]
fn a_refused_write_keeps_the_earlier_seq() {
    let server = server(WRITES);
    let before = server.db_seq();
    let failure = server.failed("notes.refused", Json::Null);
    assert_eq!(code_of(&failure), "rule_denied");
    assert_eq!(failure.seq, Some(before + 1));
    assert_eq!(server.count(&alice_id()), 1);
}

/// Q4 (B2): a raw SQL write outside a transaction gives its commit sequence; the twin that changes no row has none.
#[test]
fn a_raw_sql_write_gives_its_seq() {
    let server = server(WRITES);
    let before = server.db_seq();
    let answer = server.ok("notes.rawSql", json!({ "id": test_id("raw") }));
    assert_eq!(server.db_seq(), before + 1);
    assert_eq!(answer.seq, Some(before + 1));
    let unchanged = server.ok("notes.rawNoChange", json!({ "id": "no-such-row" }));
    assert_eq!(unchanged.seq, None, "a statement that changes no row makes no commit");
    assert_eq!(server.db_seq(), before + 1);
    assert_eq!(server.ok("notes.rawRead", Json::Null).seq, None, "a read has no commit");
}

const RESULTS: &str = "
rpc.define('notes.throws', () => { throw new Error('secret detail') })
rpc.define('notes.rejects', () => { throw reject('min_length', 'too short', { field: 'title' }) })
rpc.define('notes.appCode', () => { throw __test.fail('conflict', 'taken', { field: 'x', reason: 'y' }) })
rpc.define('notes.undefinedResult', () => undefined)
rpc.define('notes.bigint', () => 10n)
rpc.define('notes.cycle', () => { const a = {}; a.a = a; return a })
";

fn thrown(failure: &RpcFailure) -> (Option<String>, Option<String>, Option<String>, String) {
    match &*failure.error {
        CallError::Thrown { code, reason, field, message, .. } => (code.clone(), reason.clone(), field.clone(), message.clone()),
        other => panic!("{other:?}"),
    }
}

/// R1: a throw with no code is `server_error` with a fixed message; the text of the throw does not reach the answer.
#[test]
fn a_throw_is_server_error() {
    let server = server(RESULTS);
    let (code, reason, field, message) = thrown(&server.failed("notes.throws", Json::Null));
    assert_eq!(code.as_deref(), Some("server_error"));
    assert_eq!((reason, field), (None, None));
    assert_eq!(message, "the server could not answer this request");
    assert!(!message.contains("secret"));
    // The log line names a function, not a route.
    let failed = server.events.named("rpc_failed");
    assert_eq!(failed.len(), 1, "{:?}", server.events.all());
    assert!(failed[0].message.contains("the function threw"), "{:?}", failed[0]);
    assert!(server.events.named("route_failed").is_empty(), "{:?}", server.events.all());
}

/// G121-(3), ruling R21: a function that runs out of memory after a write ends `OutOfMemory` with the seq of the write,
/// and the log has one `error` event `rpc_failed`, as a route has `route_failed`.
#[test]
fn an_rpc_that_runs_out_of_memory_logs_rpc_failed() {
    let server = server(
        "rpc.define('notes.fills', async (args, ctx) => {
    await ctx.db.create('notes/notes', { owner: ctx.user.id, title: 'stored' })
    const a = []
    for (;;) a.push({ i: a.length })
})",
    );
    let failure = server.failed("notes.fills", Json::Null);
    assert_eq!((&*failure.error, failure.seq), (&CallError::OutOfMemory, Some(server.db_seq())));
    let failed = server.events.named("rpc_failed");
    assert_eq!(failed.len(), 1, "{:?}", server.events.all());
    assert_eq!(failed[0].level, tracing::Level::ERROR);
    assert_eq!(failed[0].message, "rpc_failed: the function ran out of memory");
}

const LEAKS: &str = "
rpc.define('notes.badSql', async (args, ctx) => { await ctx.admin.db.sql`SELECT * FROM secret_table_name` })
rpc.define('notes.storage', () => { throw __test.fail('storage', 'disk I/O error at /var/secret/path') })
rpc.define('notes.denied', () => { throw __test.fail('rule_denied', 'the rule of vault hides this', { field: 'vault' }) })
rpc.define('notes.unknownCode', () => { throw __test.fail('weird_code', 'internal detail') })
";

/// R5: an error of the data layer that a function does not catch is `server_error` with the fixed message: no SQLite text,
/// no table name and no path reaches the client. The same answer as a route gives (one whitelist).
#[test]
fn an_uncaught_data_error_is_server_error() {
    let server = server(LEAKS);
    for name in ["notes.badSql", "notes.storage", "notes.unknownCode"] {
        let (code, reason, field, message) = thrown(&server.failed(name, Json::Null));
        assert_eq!(code.as_deref(), Some("server_error"), "{name}");
        assert_eq!((reason, field), (None, None), "{name}");
        assert_eq!(message, "the server could not answer this request", "{name}");
    }
}

/// R6: `rule_denied` has the fixed message of a route; the text of the rule does not reach the client.
#[test]
fn rule_denied_has_the_fixed_message() {
    let server = server(LEAKS);
    let (code, _, _, message) = thrown(&server.failed("notes.denied", Json::Null));
    assert_eq!(code.as_deref(), Some("rule_denied"));
    assert_eq!(message, "this request is not permitted");
}

/// R2: `reject` keeps its reason and field.
#[test]
fn reject_keeps_reason_and_field() {
    let server = server(RESULTS);
    let (code, reason, field, message) = thrown(&server.failed("notes.rejects", Json::Null));
    assert_eq!(
        (code.as_deref(), reason.as_deref(), field.as_deref(), message.as_str()),
        (Some("rejected"), Some("min_length"), Some("title"), "too short")
    );
    let (code, reason, field, message) = thrown(&server.failed("notes.appCode", Json::Null));
    assert_eq!((code.as_deref(), reason.as_deref(), field.as_deref(), message.as_str()), (Some("conflict"), Some("y"), Some("x"), "taken"));
}

/// R3: `undefined` is `null`.
#[test]
fn undefined_is_null() {
    let server = server(RESULTS);
    assert_eq!(server.ok("notes.undefinedResult", Json::Null).value, Json::Null);
}

/// R4: a result that JSON cannot write (a `BigInt`, a cycle) is `server_error`.
#[test]
fn a_bigint_result_is_server_error() {
    let server = server(RESULTS);
    for name in ["notes.bigint", "notes.cycle"] {
        let (code, _, _, message) = thrown(&server.failed(name, Json::Null));
        assert_eq!(code.as_deref(), Some("server_error"), "{name}");
        assert_eq!(message, "the server could not answer this request", "{name}");
    }
}

fn notes() -> PackageName {
    PackageName::parse("notes").unwrap()
}

fn untimed() -> RuntimeSettings {
    RuntimeSettings { load_limit: Duration::from_secs(3600), ..RuntimeSettings::default() }
}

fn load(code: &str) -> (RuntimeThread, Vec<RawRegistration>) {
    let bundle = support::single(notes(), format!("{PRELUDE}{code}"), None, "test-build");
    RuntimeThread::start(&bundle, &untimed()).unwrap_or_else(|error| panic!("the load failed: {error}"))
}

fn access() -> ferrobase_data::PackageAccess {
    ferrobase_data::PackageAccess::single(notes())
}

fn check(code: &str) -> Result<Registrations, LoadError> {
    let (_runtime, raw) = load(code);
    Registrations::check(raw, &schema(), &access())
}

/// The code and the message of the registration error of a bundle that loads.
fn refusal_of(code: &str) -> (&'static str, String) {
    match check(code) {
        Ok(table) => panic!("the table must be refused; it is {table:?}"),
        Err(LoadError::Registration { code, message, .. }) => (code, message),
        Err(other) => panic!("the error must be a registration error; it is {other:?}"),
    }
}

/// N1: a second define of a name is `rpc_name_taken`; the twin with two names loads, and the table has both.
#[test]
fn a_second_define_is_rpc_name_taken() {
    let (code, message) = refusal_of("rpc.define('notes.add', () => 1)\nrpc.define('notes.add', () => 2)\n");
    assert_eq!(code, "rpc_name_taken");
    assert!(message.contains("notes.add"), "{message}");
    let table = check("rpc.define('notes.add', () => 1)\nrpc.define('notes.sub', () => 2, { scope: 'read' })\n").unwrap();
    let names: Vec<&String> = table.functions.keys().collect();
    assert_eq!(names, ["notes.add", "notes.sub"]);
    assert_eq!(table.functions["notes.add"].scope, FunctionScope::Write, "the default scope is write");
    assert_eq!(table.functions["notes.sub"].scope, FunctionScope::Read);
    assert_eq!(table.functions["notes.sub"].package, notes());
    assert_eq!((table.functions["notes.add"].index, table.functions["notes.sub"].index), (0, 1));
}

/// N2: the package part of the name is the package of the module.
#[test]
fn another_package_is_rpc_name_package() {
    let (code, message) = refusal_of("rpc.define('other.add', () => 1)\n");
    assert_eq!(code, "rpc_name_package");
    assert!(message.contains("other.add") && message.contains("notes."), "{message}");
    assert!(check("rpc.define('notes.add', () => 1)\n").is_ok(), "the twin: the own package loads");
}

/// N3: a bad name or scope is refused (`registration`, the code of a bad `routes.get` option); the twin of 64 characters
/// passes.
#[test]
fn a_bad_name_is_refused() {
    let long = "a".repeat(65);
    let limit = "a".repeat(64);
    let bad = [
        "rpc.define('notes.Add', () => 1)".to_string(),
        "rpc.define('notes.', () => 1)".to_string(),
        "rpc.define('notes', () => 1)".to_string(),
        "rpc.define('notes.1a', () => 1)".to_string(),
        "rpc.define('notes.a-b', () => 1)".to_string(),
        "rpc.define('notes.a.b', () => 1)".to_string(),
        "rpc.define(42, () => 1)".to_string(),
        format!("rpc.define('notes.{long}', () => 1)"),
        "rpc.define('notes.add', 'not a function')".to_string(),
        "rpc.define('notes.add', () => 1, { scope: 'admin' })".to_string(),
        "rpc.define('notes.add', () => 1, { scope: 1 })".to_string(),
    ];
    for code in bad {
        let (refused, message) = refusal_of(&format!("{code}\n"));
        assert_eq!(refused, "registration", "{code}: {message}");
        assert!(message.starts_with("rpc.define:"), "{code}: {message}");
    }
    let table = check(&format!("rpc.define('notes.{limit}', () => 1)\nrpc.define('notes.aB9', () => 1, {{ scope: 'write' }})\n")).unwrap();
    assert!(table.functions.contains_key(&format!("notes.{limit}")));
    assert!(table.functions.contains_key("notes.aB9"));
}

/// N4: `define` after the load throws `unavailable_here`, as `routes.get` does.
#[test]
fn define_after_the_load_throws() {
    let (runtime, _) = load("globalThis.late = rpc\n");
    let code = runtime
        .eval_for_tests("try { late.define('notes.late', () => {}); 'no error' } catch (error) { `${error.name} ${error.code}` }")
        .unwrap();
    assert_eq!(code, "FerrobaseError unavailable_here");
}

/// `define` returns the frozen `{ name }`.
#[test]
fn define_returns_its_name() {
    let (runtime, _) = load("globalThis.made = rpc.define('notes.add', () => 1)\n");
    assert_eq!(runtime.eval_for_tests("JSON.stringify(made) + Object.isFrozen(made)").unwrap(), "{\"name\":\"notes.add\"}true");
}

/// K1: a caller whose token may read and may not write cannot write through `ctx.db`: the scope refusal of a route, for
/// a write and for a begin. The twin with a write scope writes. A read still works.
#[test]
fn a_read_caller_cannot_write() {
    let server = server(WRITES);
    let reader = RouteIdentity { scopes: Some(RouteScopes { read: true, write: false }), ..alice() };
    let failure = server.call("notes.refused", Json::Null, reader.clone()).unwrap_err();
    assert_eq!(code_of(&failure), "insufficient_scope");
    assert_eq!(failure.seq, None);
    let failure = server.call("notes.transactionThenWrite", Json::Null, reader.clone()).unwrap_err();
    assert_eq!(code_of(&failure), "insufficient_scope", "a begin is a write");
    assert_eq!(server.count(&alice_id()), 0);
    assert_eq!(server.call("notes.read", Json::Null, reader).unwrap().value, json!(0));
    let writer = RouteIdentity { scopes: Some(RouteScopes { read: true, write: true }), ..alice() };
    assert!(server.call("notes.transactionThenWrite", Json::Null, writer).is_ok());
    assert_eq!(server.count(&alice_id()), 1);
}

/// Fix H ruling R9: a caller whose token may write and may not read gets no data through `ctx.db`: a read is
/// `insufficient_scope`, also a read in a transaction of `ctx.db`. A write still passes. The twin with `read` and
/// `write` reads the count.
#[test]
fn a_write_caller_cannot_read() {
    let server = server(WRITES);
    let writer_only = RouteIdentity { scopes: Some(RouteScopes { read: false, write: true }), ..alice() };
    server.ok("notes.writeOnce", Json::Null);
    let failure = server.call("notes.read", Json::Null, writer_only.clone()).unwrap_err();
    assert_eq!(code_of(&failure), "insufficient_scope");
    let failure = server.call("notes.readInTransaction", Json::Null, writer_only.clone()).unwrap_err();
    assert_eq!(code_of(&failure), "insufficient_scope", "a read in a transaction needs read");
    assert!(server.call("notes.writeOnce", Json::Null, writer_only).is_ok(), "a write needs write only");
    assert_eq!(server.count(&alice_id()), 2);
    let both = RouteIdentity { scopes: Some(RouteScopes { read: true, write: true }), ..alice() };
    assert_eq!(server.call("notes.read", Json::Null, both.clone()).unwrap().value, json!(2));
    assert_eq!(server.call("notes.readInTransaction", Json::Null, both).unwrap().value, json!(2));
}

/// A check of a caller that a test switches off.
struct Switch {
    gone: AtomicBool,
    identity: RouteIdentity,
}

impl CallerCheck for Switch {
    fn check(&self) -> Result<RouteIdentity, CallerGone> {
        if self.gone.load(Ordering::SeqCst) { Err(CallerGone::Ended) } else { Ok(self.identity.clone()) }
    }
}

fn watched() -> (Arc<Switch>, RouteIdentity) {
    let switch = Arc::new(Switch { gone: AtomicBool::new(false), identity: alice() });
    let identity = RouteIdentity { recheck: Some(Recheck(switch.clone())), ..alice() };
    (switch, identity)
}

const GATED: &str = "
rpc.define('notes.twoWrites', async (args, ctx) => {
    await ctx.db.create('notes/notes', { owner: ctx.user.id, title: 'first' })
    await __test.wait(args.gate)
    await ctx.db.create('notes/notes', { owner: ctx.user.id, title: 'second' })
})
rpc.define('notes.beginAfterGate', async (args, ctx) => {
    await __test.wait(args.gate)
    await ctx.db.transaction(async (tx) => { await tx.create('notes/notes', { owner: ctx.user.id, title: 'tx' }) })
})
rpc.define('notes.commitAfterGate', async (args, ctx) => {
    await ctx.db.transaction(async (tx) => {
        await tx.create('notes/notes', { owner: ctx.user.id, title: 'tx' })
        await __test.wait(args.gate)
    })
})
rpc.define('notes.adminWrite', async (args, ctx) => {
    await __test.wait(args.gate)
    await ctx.admin.db.create('notes/notes', { owner: ctx.user.id, title: 'admin' })
})
";

/// G1: the recheck runs before each write: a caller that is gone between two writes cannot make the second one, and the
/// call keeps the sequence of the first. The twin: with the caller still there, both writes pass.
#[test]
fn a_caller_that_is_gone_cannot_write() {
    let server = server(GATED);
    let before = server.db_seq();
    // The twin: a caller who stays makes both writes.
    let (_, identity) = watched();
    let task = server.spawn_call("notes.twoWrites", json!({ "gate": "stays" }), identity);
    server.wait_at("stays");
    server.pool.open_for_tests("stays");
    assert_eq!(server.finish(task).unwrap().seq, Some(before + 2));
    assert_eq!(server.count(&alice_id()), 2);
    // A caller who is gone after the first write cannot make the second.
    let (switch, identity) = watched();
    let task = server.spawn_call("notes.twoWrites", json!({ "gate": "leaves" }), identity);
    server.wait_at("leaves");
    switch.gone.store(true, Ordering::SeqCst);
    server.pool.open_for_tests("leaves");
    let failure = server.finish(task).unwrap_err();
    assert_eq!(code_of(&failure), "session_ended");
    assert_eq!(failure.seq, Some(before + 3), "the first write of the call stays, with its sequence");
    assert_eq!(server.count(&alice_id()), 3);
}

/// G4: the write of `ctx.admin.db` runs the same recheck: the authority of the admin view is not the authority of a caller
/// who is gone.
#[test]
fn a_caller_that_is_gone_cannot_write_as_admin() {
    let server = server(GATED);
    let (switch, identity) = watched();
    let task = server.spawn_call("notes.adminWrite", json!({ "gate": "admin" }), identity);
    server.wait_at("admin");
    switch.gone.store(true, Ordering::SeqCst);
    server.pool.open_for_tests("admin");
    let failure = server.finish(task).unwrap_err();
    assert_eq!(code_of(&failure), "session_ended");
    assert_eq!(server.count(&alice_id()), 0);
}

const OTHER_WRITES: &str = "
jobs.define('noop', () => null)
rpc.define('notes.rawAfterGate', async (args, ctx) => {
    await __test.wait(args.gate)
    await ctx.admin.db.sql`INSERT INTO notes_notes (id, title, owner) VALUES (${args.id}, 'raw', ${ctx.user.id})`
})
rpc.define('notes.kvSetAfterGate', async (args) => {
    await __test.wait(args.gate)
    await kv.set('k', 1)
})
rpc.define('notes.kvDeleteAfterGate', async (args) => {
    await __test.wait(args.gate)
    await kv.delete('k')
})
rpc.define('notes.enqueueAfterGate', async (args) => {
    await __test.wait(args.gate)
    await jobs.enqueue('noop', {})
})
";

impl Server {
    /// A call of `name` that waits at the gate `gate` before its write; when `gone`, the caller is gone when the gate opens.
    fn gated(&self, name: &str, gate: &str, gone: bool) -> Result<RpcAnswer, RpcFailure> {
        let (switch, identity) = watched();
        let task = self.spawn_call(name, json!({ "gate": gate, "id": test_id(gate) }), identity);
        self.wait_at(gate);
        switch.gone.store(gone, Ordering::SeqCst);
        self.pool.open_for_tests(gate);
        self.finish(task)
    }

    /// The same for a caller that is gone: the call must fail with `session_ended` and no commit.
    fn gated_gone(&self, name: &str, gate: &str) {
        let failure = match self.gated(name, gate, true) {
            Ok(answer) => panic!("{name}: a caller that is gone must be refused; the call gave {answer:?}"),
            Err(failure) => failure,
        };
        assert_eq!(code_of(&failure), "session_ended", "{name}");
        assert_eq!(failure.seq, None, "{name}");
    }
}

/// G5: the recheck runs before a raw statement, an enqueue and a KV write too: a caller that is gone cannot make any of
/// them, and nothing is written. Each has a twin: a caller who stays makes the write.
#[test]
fn a_caller_that_is_gone_cannot_write_by_sql_enqueue_or_kv() {
    let server = server(OTHER_WRITES);
    server.gated("notes.rawAfterGate", "raw-stays", false).unwrap();
    assert_eq!(server.count(&alice_id()), 1, "the twin makes the raw write");
    server.gated_gone("notes.rawAfterGate", "raw-gone");
    assert_eq!(server.count(&alice_id()), 1, "the raw write of the gone caller left no row");

    server.gated("notes.kvSetAfterGate", "kvset-stays", false).unwrap();
    assert_eq!(server.table_count("_kv"), 1, "the twin sets the key");
    server.gated_gone("notes.kvDeleteAfterGate", "kvdel-gone");
    assert_eq!(server.table_count("_kv"), 1, "the gone caller does not delete the key");
    server.gated("notes.kvDeleteAfterGate", "kvdel-stays", false).unwrap();
    assert_eq!(server.table_count("_kv"), 0, "the twin deletes the key");
    server.gated_gone("notes.kvSetAfterGate", "kvset-gone");
    assert_eq!(server.table_count("_kv"), 0, "the gone caller does not set the key");

    server.gated("notes.enqueueAfterGate", "enq-stays", false).unwrap();
    assert_eq!(server.table_count("_jobs"), 1, "the twin enqueues a job");
    server.gated_gone("notes.enqueueAfterGate", "enq-gone");
    assert_eq!(server.table_count("_jobs"), 1, "the gone caller enqueues no job");
}

const LIMIT_WRITES: &str = "
rpc.define('notes.limitAfterGate', async (args) => {
    await __test.wait(args.gate)
    return kv.limit({ key: 'l', max: 5, windowMs: 60000 })
})
";

/// G19, Review Focus 5: a hit of `kv.limit` is a write, so the recheck runs before it: a caller that is gone is refused
/// `session_ended` and the hit does not count. The twin: a caller who stays counts one hit.
#[test]
fn kv_limit_of_a_gone_caller_is_refused_and_does_not_count() {
    let server = server(LIMIT_WRITES);
    server.gated_gone("notes.limitAfterGate", "limit-gone");
    assert_eq!(server.table_count("_kv_limits"), 0, "the gone caller made no counter");
    let answer = server.gated("notes.limitAfterGate", "limit-stays", false).unwrap();
    assert_eq!(answer.value, json!({ "allowed": true, "remaining": 4, "retryAfterMs": 0 }), "the twin counts the first hit");
    assert_eq!(server.table_count("_kv_limits"), 1);
}

const CODE_WRITES: &str = "
rpc.define('notes.issueAfterGate', async (args) => {
    await __test.wait(args.gate)
    return codes.issue({ purpose: 'login', subject: 'alice', ttl: 60000 })
})
rpc.define('notes.redeemAfterGate', async (args) => {
    const issued = await codes.issue({ purpose: 'login', subject: 'alice', ttl: 60000 })
    await __test.wait(args.gate)
    return codes.redeem({ id: issued.id, code: issued.code, purpose: 'login' })
})
";

/// G5, the codes: `codes.issue` and `codes.redeem` write the table of the codes, so the recheck runs before each. A caller
/// that is gone cannot issue a code or use one. Each has a twin: a caller who stays issues a code, and uses one.
#[test]
fn a_caller_that_is_gone_cannot_issue_or_redeem_a_code() {
    let server = server(CODE_WRITES);
    let issued = server.gated("notes.issueAfterGate", "issue-stays", false).unwrap();
    assert!(issued.value["id"].is_string() && issued.value["code"].is_string(), "{issued:?}");
    assert_eq!(server.table_count("_route_codes"), 1, "the twin issues a code");
    server.gated_gone("notes.issueAfterGate", "issue-gone");
    assert_eq!(server.table_count("_route_codes"), 1, "the gone caller issues no code");

    let redeemed = server.gated("notes.redeemAfterGate", "redeem-stay", false).unwrap();
    assert_eq!(redeemed.value, json!("alice"), "the redeem gives the subject of the code");
    assert_eq!(server.table_count("used codes"), 1, "the twin uses its code");
    server.gated_gone("notes.redeemAfterGate", "redeem-gone");
    assert_eq!(server.table_count("_route_codes"), 3, "each redeem call issued its code before the gate");
    assert_eq!(server.table_count("used codes"), 1, "the gone caller does not use its code");
}

/// G6: a function found before a swap runs on the generation that it was found in (spec 8.2 step 9), and a function found
/// after the swap runs the new code.
#[test]
fn a_function_found_before_a_swap_runs_on_the_held_generation() {
    let server = server("rpc.define('notes.which', () => 'one')");
    let old = server.pool.find_function("notes.which").unwrap();
    server.pool.swap(bundle(&format!("{PRELUDE}rpc.define('notes.which', () => 'two')"))).unwrap();
    let answer = server.runtime.block_on(server.pool.clone().rpc(old, request(Json::Null, alice()), limits())).unwrap();
    assert_eq!(answer.value, json!("one"));
    assert_eq!(server.ok("notes.which", Json::Null).value, json!("two"));
}

/// G7: the call fails closed when the entry does not match the table of the generation that it runs on: a found function
/// with the index of another function never runs that function.
#[test]
fn an_entry_that_is_not_in_the_table_never_runs_another_function() {
    let server = server(
        "rpc.define('notes.a', () => 'a')
rpc.define('notes.b', async (args, ctx) => { await ctx.db.create('notes/notes', { owner: ctx.user.id, title: 'b ran' }); return 'b' })",
    );
    let mut found = server.pool.find_function("notes.a").unwrap();
    found.entry.index = server.pool.find_function("notes.b").unwrap().entry.index;
    let failure = server.runtime.block_on(server.pool.clone().rpc(found, request(Json::Null, alice()), limits())).unwrap_err();
    assert_eq!(code_of(&failure), "server_busy");
    assert_eq!(server.count(&alice_id()), 0, "the function b did not run");
}

/// G2: the recheck also runs before a begin and before a commit; a caller that is gone at either end gets
/// `session_ended`, and the transaction leaves no row.
#[test]
fn a_caller_that_is_gone_cannot_begin_or_commit() {
    let server = server(GATED);
    // Begin.
    let (switch, identity) = watched();
    let task = server.spawn_call("notes.beginAfterGate", json!({ "gate": "begin" }), identity);
    server.wait_at("begin");
    switch.gone.store(true, Ordering::SeqCst);
    server.pool.open_for_tests("begin");
    let failure = server.finish(task).unwrap_err();
    assert_eq!(code_of(&failure), "session_ended");
    assert_eq!(server.count(&alice_id()), 0);
    // Commit: the write inside the transaction passes, the caller goes, the commit is refused.
    let (switch, identity) = watched();
    let task = server.spawn_call("notes.commitAfterGate", json!({ "gate": "commit" }), identity);
    server.wait_at("commit");
    switch.gone.store(true, Ordering::SeqCst);
    server.pool.open_for_tests("commit");
    let failure = server.finish(task).unwrap_err();
    assert_eq!(code_of(&failure), "session_ended");
    assert_eq!(server.count(&alice_id()), 0, "the transaction did not commit");
    assert_eq!(failure.seq, None);
}

/// A1: `ctx.db` acts for the caller with the rules of the caller; `ctx.admin.db` has full authority.
#[test]
fn ctx_db_has_the_rights_of_the_caller() {
    let server = server(
        "rpc.define('notes.vault', async (args, ctx) => ({
    caller: (await ctx.db.find('notes/vault', {})).length,
    admin: (await ctx.admin.db.find('notes/vault', {})).length,
}))
rpc.define('notes.other', async (args, ctx) => {
    await ctx.db.create('notes/notes', { owner: args.owner, title: 'x' })
})
rpc.define('notes.global', async () => {
    try { await db.find('notes/notes', {}); return 'allowed' } catch (error) { return error.code }
})
",
    );
    server
        .db
        .write_as(
            &Authority::Full,
            vec![ferrobase_data::Op::Insert {
                collection: collection("notes/vault"),
                row: [("id".to_string(), Value::Text(test_id("v1"))), ("title".to_string(), Value::Text("secret".to_string()))].into(),
            }],
        )
        .unwrap();
    assert_eq!(server.ok("notes.vault", Json::Null).value, json!({ "caller": 0, "admin": 1 }));
    let admin = RouteIdentity { user: user("root", "admin"), ..alice() };
    assert_eq!(server.call("notes.vault", Json::Null, admin).unwrap().value, json!({ "caller": 1, "admin": 1 }));
    // A member cannot create a row for another user: the rule of the caller holds, also for an id that the text names.
    let failure = server.failed("notes.other", json!({ "owner": test_id("bob") }));
    assert_eq!(code_of(&failure), "rule_denied");
    assert_eq!(server.count(&test_id("bob")), 0);
    // The module's `db` has no place in a call.
    assert_eq!(server.ok("notes.global", Json::Null).value, json!("unavailable_here"));
}

/// H1: a call has no way to answer as a route: a `respond` request is refused.
#[test]
fn a_function_cannot_respond_as_a_route() {
    let server = server(
        "rpc.define('notes.noRespond', async () => JSON.parse(await __test.request('{\"op\":\"respond\",\"h\":1,\"status\":200,\"headers\":\"\",\"body\":\"none\"}')))",
    );
    let answer = server.ok("notes.noRespond", Json::Null);
    assert_eq!(answer.value["error"]["code"], json!("unavailable_here"), "{}", answer.value);
    assert!(answer.value["error"]["message"].as_str().unwrap_or_default().contains("works only in a route call"), "{}", answer.value);
}

/// F1: a call on a swapped generation: the function that was found runs on the generation that held it; a function that
/// the table of this generation does not have is not run.
#[test]
fn an_unknown_name_is_not_found() {
    let server = server("rpc.define('notes.add', () => 1)");
    assert!(server.pool.find_function("notes.add").is_some());
    assert!(server.pool.find_function("notes.missing").is_none());
    assert!(server.pool.find_function("add").is_none());
    assert!(server.pool.find_function("other.add").is_none());
}

/// Two loads that differ only in the scope of a function are `registration_differs`: the compare of the tables covers
/// the scope, which decides who may call the function. The scope text has a random part in a band that
/// `__test.loads()` sets (1 in the load of the thread, 2 in the load of the call), so the two texts differ by
/// construction. The loads of a pool start share no state and get no input that differs, so this test uses the load of a
/// call; the compare of the pool start (`same_table`) has the deterministic `scope` case of RT9 in `pool.rs`.
#[test]
fn two_loads_that_differ_only_in_a_scope_are_registration_differs() {
    let code = format!(
        "{PRELUDE}jobs.define('probe', () => 1)\n\
         rpc.define('notes.add', () => 1, {{ scope: String(__test.loads() * 1000 + Math.floor(Math.random() * 1000)) }})\n"
    );
    let (raw, end) = support::call_runtime_end(&code);
    let drawn = raw.iter().find_map(|registration| registration.scope.clone()).unwrap_or_default();
    assert_eq!(
        end,
        ferrobase_js::CallEnd::LoadFailed("registration_differs".to_string()),
        "the scope of the thread: {drawn}; the call load draws a scope in [2000, 3000)"
    );
}

/// `ctx.db.read` of a function (plan user-sql-read): a read with SQL as the caller, with the read rule of the caller. The
/// twin: `ctx.admin.db` sees both notes.
#[test]
fn a_function_reads_with_sql_as_its_caller() {
    let server = server(
        "rpc.define('notes.titles', async (args, ctx) => {
    await ctx.db.create('notes/notes', { title: 'mine', owner: ctx.user.id })
    await ctx.admin.db.create('notes/notes', { title: 'theirs', owner: args.other })
    const own = await ctx.db.read(async (read) => read.all(read.sql`SELECT title FROM ${read.table('notes/notes')} ORDER BY title`))
    return { own: own.map((row) => row.title), all: (await ctx.admin.db.find('notes/notes', {})).length }
})",
    );
    let answer = server.ok("notes.titles", json!({ "other": test_id("bob") }));
    assert_eq!(answer.value, json!({ "own": ["mine"], "all": 2 }));
}

/// The hooks of the test of the hook context of `rpc.define`, as `CONTEXT_HOOKS` of `route_calls.rs`: the `before` hook of
/// `notes/notes` puts the `user`, the `authority` and the `origin` of its context in the title and writes a row of
/// `notes/vault`; the `beforeCommit` and the `after` hook write a row of `notes/vault` too. Each of these writes has full
/// authority, and the `before` hook of `notes/vault` adds what it sees. Each function answers the title of its note.
const RPC_CONTEXT_HOOKS: &str = "import { hooks } from 'ferrobase:server'
const seen = (ctx) => JSON.stringify({ user: ctx.user === null ? null : ctx.user.id, authority: ctx.authority, origin: ctx.origin })
hooks.before('notes/notes', 'create', async (ctx) => {
    ctx.record.title = 'before:' + seen(ctx)
    await ctx.db.create('notes/vault', { title: 'nested:' + seen(ctx) })
})
hooks.beforeCommit('notes/notes', async (ctx) => { await ctx.db.create('notes/vault', { title: 'commit:' + seen(ctx) }) })
hooks.after('notes/notes', 'create', async (ctx) => { await ctx.db.create('notes/vault', { title: 'after:' + seen(ctx) }) })
hooks.before('notes/vault', 'create', (ctx) => { ctx.record.title = ctx.record.title + '|vault:' + seen(ctx) })
rpc.define('notes.userMake', async (args, ctx) => (await ctx.db.create('notes/notes', { owner: ctx.user.id })).title)
rpc.define('notes.adminMake', async (args, ctx) => (await ctx.admin.db.create('notes/notes', { owner: ctx.user.id })).title)
rpc.define('notes.userTx', async (args, ctx) =>
    (await ctx.db.transaction((tx) => tx.create('notes/notes', { owner: ctx.user.id }))).title)
";

impl Server {
    /// The titles of the rows of `notes/vault` after the `after` runs settled.
    fn vault_titles(&self) -> std::collections::BTreeSet<String> {
        self.runtime.block_on(support::settle(&self.after));
        let rows = self.db.find_records(&Authority::Full, &collection("notes/vault"), None, &[], None).unwrap();
        rows.into_iter()
            .map(|row| match row.get("title") {
                Some(Value::Text(title)) => title.clone(),
                other => panic!("a vault row with the title {other:?}"),
            })
            .collect()
    }
}

/// The hook context of a write of `rpc.define`: `user` is the caller for `ctx.db`, for `ctx.db.transaction` and for
/// `ctx.admin.db`; `authority` is `user` for the first two and `full` for the last, in the `before`, the `beforeCommit`
/// and the `after` hook; each of the three sees the origin `server` (a write of server code). The `before` hooks of the
/// writes of the `before` and the `beforeCommit` hook (full authority) keep the caller and see the origin `hook`; that of
/// the write of the `after` run has no caller and sees the origin `server`.
#[test]
fn the_hooks_of_an_rpc_write_see_the_caller_and_the_authority_of_the_write() {
    let alice = alice_id();
    let seen =
        |user: Option<&str>, authority: &str, origin: &str| json!({ "user": user, "authority": authority, "origin": origin }).to_string();
    for (name, authority) in [("notes.userMake", "user"), ("notes.adminMake", "full"), ("notes.userTx", "user")] {
        let server = server(RPC_CONTEXT_HOOKS);
        let title = format!("before:{}", seen(Some(&alice), authority, "server"));
        assert_eq!(server.ok(name, Json::Null).value, json!(title), "{name}");
        let vault: std::collections::BTreeSet<String> = [
            format!("nested:{}|vault:{}", seen(Some(&alice), authority, "server"), seen(Some(&alice), "full", "hook")),
            format!("commit:{}|vault:{}", seen(Some(&alice), authority, "server"), seen(Some(&alice), "full", "hook")),
            format!("after:{}|vault:{}", seen(Some(&alice), authority, "server"), seen(None, "full", "server")),
        ]
        .into_iter()
        .collect();
        assert_eq!(server.vault_titles(), vault, "{name}");
    }
}

/// The functions of the token tests: each builds an object in JS whose key is `key`, with the JSON text of `{"a":1}` as
/// its value. `notes.tokenRow` writes it in the json field `data` and gives the code and the message of a refusal;
/// `notes.tokenResult` gives it as the result.
const TOKENS: &str = "
rpc.define('notes.tokenRow', async ({ key, title }, ctx) => {
    try {
        await ctx.db.create('notes/notes', { owner: ctx.user.id, title, data: { [key]: '{\"a\":1}' } })
        return 'stored'
    } catch (error) {
        return { code: error.code, message: error.message }
    }
})
rpc.define('notes.tokenResult', ({ key }) => ({ [key]: '{\"a\":1}' }))
";

impl Server {
    /// The stored text of the json field `data` of each row of the title `title`.
    fn data_of(&self, title: &str) -> Vec<Option<String>> {
        let title = title.to_string();
        self.db
            .read_for_tests(move |conn| {
                let mut statement = conn.prepare("SELECT data FROM \"notes_notes\" WHERE title = ?1")?;
                statement.query_map([title], |row| row.get(0))?.collect::<Result<Vec<Option<String>>, _>>()
            })
            .unwrap()
    }
}

/// A row whose json field holds the serde_json `RawValue` token object, built in JS, is refused as each db request that
/// is not a JSON object is (`server_error`, a defect of the request), and no row is stored: the parse of the request must
/// not put the JSON of the string in its place. A key that only looks like the token is stored as it is.
#[test]
fn a_db_request_with_the_raw_value_token_key_is_refused() {
    let server = server(TOKENS);
    let refused = server.ok("notes.tokenRow", json!({ "key": "$serde_json::private::RawValue", "title": "token" })).value;
    assert_eq!(refused["code"], "server_error", "the token key: {refused}");
    let message = refused["message"].as_str().unwrap_or_default();
    assert!(message.contains("the request is not a JSON object"), "{message}");
    assert!(message.contains("the JSON has a key that is reserved"), "{message}");
    assert!(server.data_of("token").is_empty(), "the token key stored no row");

    let similar = server.ok("notes.tokenRow", json!({ "key": "$serde_json::private::RawValue ", "title": "similar" })).value;
    assert_eq!(similar, json!("stored"));
    let stored = server.data_of("similar");
    let values: Vec<Json> = stored.iter().flatten().map(|text| serde_json::from_str(text).unwrap()).collect();
    assert_eq!(values, vec![json!({ "$serde_json::private::RawValue ": "{\"a\":1}" })], "a similar key is stored as it is");
}

/// An rpc result that holds the `RawValue` token object reaches the caller as the failure of a result that cannot be
/// read (`server_error` with the fixed message, a `rpc_failed` line), never as the JSON of its string. A key that only
/// looks like the token is the result as it is.
#[test]
fn an_rpc_result_with_the_raw_value_token_key_is_a_failure() {
    let server = server(TOKENS);
    let result = server.call("notes.tokenResult", json!({ "key": "$serde_json::private::RawValue" }), alice());
    assert!(result.is_err(), "the token key must fail; it gave {result:?}");
    let (code, reason, field, message) = thrown(&result.unwrap_err());
    assert_eq!(code.as_deref(), Some("server_error"));
    assert_eq!((reason, field), (None, None));
    assert_eq!(message, "the server could not answer this request");
    let failed = server.events.named("rpc_failed");
    assert!(failed.iter().any(|event| event.message.contains("the result of a function is not JSON")), "{:?}", server.events.all());

    let similar = server.ok("notes.tokenResult", json!({ "key": "$serde_json::private::RawValue " })).value;
    assert_eq!(similar, json!({ "$serde_json::private::RawValue ": "{\"a\":1}" }));
}
