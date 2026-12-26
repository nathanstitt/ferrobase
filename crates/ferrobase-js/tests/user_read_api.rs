//! `ctx.db.read` of `ferrobase:server` (plan user-sql-read, Task 11): a read with SQL as a user, its fragments, its
//! streams, its signal, its limits and the places where it does not work. Rust is the authority: a test of each Rust check
//! sends a hand-made request through `__test.request`, which skips the checks of the JS half.
//!
//! Test rules: no sleep and no bound on elapsed time; `HANG_GUARD` is a failure path only. The clocks of the pool and of
//! the database are held: no limit comes by real time.
use crate::data_support;
use crate::support;

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrobase_data::{Database, Durability, HookLimits, HookTimer, Options, PackageAccess, PackageName, Peers, Schema, User, test_id};
use ferrobase_js::{
    Bundle, Pool, PoolDataSteps, PoolSettings, RouteIdentity, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody,
};
use ferrobase_migrate::{DataStep, Direction};
use serde_json::{Value as Json, json};
use support::{HANG_GUARD, TestTimer, collect_events, shared_settings, tokio_runtime_with};

/// `members` (a user in a company), `accounts` and `lines`: a user reads the accounts and the lines of its companies.
const BOOKS: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "members": {
            "fields": { "company": { "type": "text", "required": true }, "member": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "accounts": {
            "fields": { "code": { "type": "text", "required": true }, "company": { "type": "text", "required": true } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "member": { "_user": "id" }, "company": { "_field": "company" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "lines": {
            "fields": {
                "account": { "type": "text", "required": true },
                "amount": { "type": "int", "required": true },
                "company": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "member": { "_user": "id" }, "company": { "_field": "company" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

/// A package that is installed and is no peer of `books`.
const CRM: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "deals": { "fields": { "title": { "type": "text", "required": false } }, "indexes": [], "rules": { "read": {} } }
    }
}"#;

const PRELUDE: &str = "import { routes, jobs, hooks, db, reject } from 'ferrobase:server'
// Opens four reads, one in the other, and then a fifth: the code of the fifth, or 'four' when it worked.
const fourDeep = (user, depth = 1) => db.as(user).read(async () => {
    if (depth < 4) return fourDeep(user, depth + 1)
    try { await db.as(user).read(async () => 'fifth'); return 'worked' } catch (error) { return error.code }
})
";

fn package(name: &str) -> PackageName {
    PackageName::parse(name).unwrap()
}

fn schema() -> Schema {
    let core = include_str!("../../ferrobase/core/schema.compiled.json").replace("\"$managerRoles\"", "\"manager\"");
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core).unwrap();
    schema.merge(Schema::from_compiled(&package("books"), BOOKS).unwrap()).unwrap();
    schema.merge(Schema::from_compiled(&package("crm"), CRM).unwrap()).unwrap();
    schema.validate().unwrap();
    schema
}

fn user(name: &str, role: &str) -> User {
    ferrobase_data::test_user(test_id(name), role)
}

fn identity(name: &str, role: &str) -> RouteIdentity {
    RouteIdentity { user: user(name, role), scopes: None, mark: None, session: None, recheck: None }
}

/// The rows of the tests: alice is in company c1 and bob in c2; mia is a manager in no company.
fn rows() -> String {
    let [alice, bob, mia, c1, c2] = ["alice", "bob", "mia", "c1", "c2"].map(test_id);
    let [a1, a2] = ["a1", "a2"].map(test_id);
    format!(
        r#"INSERT INTO "users" ("id", "name", "role", "email") VALUES ('{alice}', 'Alice', 'member', 'a@x'),
            ('{bob}', 'Bob', 'member', 'b@x'), ('{mia}', 'Mia', 'manager', 'm@x');
        INSERT INTO "books_members" ("id", "company", "member") VALUES ('{m1}', '{c1}', '{alice}'), ('{m2}', '{c2}', '{bob}');
        INSERT INTO "books_accounts" ("id", "code", "company") VALUES ('{a1}', '100', '{c1}'), ('{a2}', '200', '{c2}');
        INSERT INTO "books_lines" ("id", "account", "amount", "company") VALUES ('{l1}', '{a1}', 10, '{c1}'), ('{l2}', '{a1}', 5, '{c1}'),
            ('{l3}', '{a2}', 7, '{c2}');"#,
        m1 = test_id("m1"),
        m2 = test_id("m2"),
        l1 = test_id("l1"),
        l2 = test_id("l2"),
        l3 = test_id("l3"),
    )
}

/// The payload of a job: the three users and the ids of the rows.
fn payload() -> String {
    let user_json = |name: &str, role: &str| json!({ "id": test_id(name), "role": role });
    json!({
        "alice": user_json("alice", "member"), "bob": user_json("bob", "member"), "mia": user_json("mia", "manager"),
        "c1": test_id("c1"), "c2": test_id("c2"),
    })
    .to_string()
}

/// A clock of tests whose time moves only when the test moves it, and that counts the reads of each thread: the progress
/// handler of a statement that runs reads it many times on the thread of its read.
struct TickTimer {
    base: Instant,
    ticks: Mutex<HashMap<std::thread::ThreadId, u64>>,
}

impl TickTimer {
    fn new() -> Arc<TickTimer> {
        Arc::new(TickTimer { base: Instant::now(), ticks: Mutex::default() })
    }

    fn clear(&self) {
        self.ticks.lock().unwrap().clear();
    }

    /// The most reads of the clock by one thread since the last `clear`.
    fn most(&self) -> u64 {
        self.ticks.lock().unwrap().values().copied().max().unwrap_or(0)
    }
}

impl HookTimer for TickTimer {
    fn now(&self) -> Instant {
        *self.ticks.lock().unwrap().entry(std::thread::current().id()).or_default() += 1;
        self.base
    }

    fn thread_cpu(&self) -> Option<Duration> {
        Some(Duration::ZERO)
    }

    fn held(&self) -> bool {
        true
    }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
    _events: support::Events,
}

impl Drop for Server {
    /// The shutdown ends each read that is still open (a failed test can leave one), before the runtime and the pool go:
    /// the task of a read holds the database, so without it the drop of the runtime waits for the read, and a failed
    /// test hangs.
    fn drop(&mut self) {
        let _ = self.db.shutdown();
    }
}

fn bundle(code: &str) -> Bundle {
    // After the fingerprint step of the server build (ruling B of g88): a `hooks.after` call needs its hash.
    let mut bundle = support::single(package("books"), format!("{PRELUDE}{code}"), None, "engine-test");
    bundle.access = PackageAccess::new([(package("books"), Peers::default()), (package("crm"), Peers::default())].into());
    bundle
}

fn server(code: &str) -> Server {
    server_timed(code, shared_settings(1, 8), TestTimer::held())
}

fn server_timed(code: &str, settings: PoolSettings, timer: Arc<dyn HookTimer>) -> Server {
    server_with(code, settings, timer, HookLimits::default())
}

/// A server whose pool has `settings` and whose database has the hook limits `limits` (the server gives both the same
/// limits).
fn server_with(code: &str, settings: PoolSettings, timer: Arc<dyn HookTimer>, limits: HookLimits) -> Server {
    server_of(bundle(code), settings, timer, limits)
}

/// The server of the bundle `bundle`, as `server_with`.
fn server_of(bundle: Bundle, settings: PoolSettings, timer: Arc<dyn HookTimer>, limits: HookLimits) -> Server {
    let events = collect_events();
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer, hook_limits: limits, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    let rows = rows();
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(&rows))).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let runtime = tokio_runtime_with(&events);
    Server { _dir: dir, db, pool, runtime, _events: events }
}

impl Server {
    /// The result of the job `name` with the payload of the tests, as JSON.
    fn ran(&self, name: &str) -> Json {
        let (pool, name, payload) = (self.pool.clone(), name.to_string(), payload());
        let text = self.runtime.block_on(async move {
            match tokio::time::timeout(HANG_GUARD, pool.run_for_tests(&name, &payload)).await {
                Ok(result) => result.unwrap_or_else(|error| panic!("the job {name} failed: {error:?}")),
                Err(_) => panic!("the job {name} did not end in {HANG_GUARD:?}"),
            }
        });
        serde_json::from_str(&text).unwrap_or(Json::String(text))
    }

    /// The JSON body of the answer of the route `GET path` for `caller`; a status other than 200 fails the test.
    fn route(&self, path: &str, caller: RouteIdentity) -> Json {
        let matched = match self.pool.find_route("books", "GET", path) {
            RouteLookup::Found(found) => found,
            other => panic!("GET {path} finds no route: {other:?}"),
        };
        let request = RouteRequest {
            matched,
            method: "GET".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: Some(caller),
            client: None,
            body: None,
            request_id: "request-1".to_string(),
            session_slot: None,
        };
        let limits = RouteLimits {
            call: Duration::from_secs(10),
            call_wall: Duration::from_secs(30),
            stream_call: Duration::from_secs(10),
            wait: Duration::ZERO,
        };
        let pool = self.pool.clone();
        let answer = self.runtime.block_on(async move {
            match tokio::time::timeout(HANG_GUARD, pool.route(request, limits)).await {
                Ok(answer) => answer,
                Err(_) => panic!("the route did not answer in {HANG_GUARD:?}"),
            }
        });
        let (status, body) = match answer {
            RouteResponse::Head { status, body, .. } => (status, self.runtime.block_on(read_all(body)).expect("a whole body")),
            RouteResponse::Error { status, code, message, .. } => panic!("an error answer: {status} {code}: {message}"),
        };
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        serde_json::from_slice(&body).unwrap_or_else(|error| panic!("the body is not JSON: {error}"))
    }

    /// The kinds of the read requests that the calls made, in order (`read:<kind>`, noted by the test server).
    fn read_requests(&self) -> Vec<String> {
        self.pool.requests_for_tests().into_iter().filter(|text| text.starts_with("read:")).collect()
    }

    /// True when every reader of the database is back in the pool.
    fn readers_free(&self) -> bool {
        self.db.wait_readers_free_for_tests(HANG_GUARD)
    }
}

async fn read_all(body: RouteResponseBody) -> Result<Vec<u8>, io::Error> {
    match body {
        RouteResponseBody::Empty => Ok(Vec::new()),
        RouteResponseBody::Bytes(bytes) => Ok(bytes.to_vec()),
        RouteResponseBody::Stream(mut chunks) => {
            let mut all = Vec::new();
            while let Some(chunk) = chunks.recv().await {
                all.extend_from_slice(&chunk?);
            }
            Ok(all)
        }
    }
}

fn names(list: &[&str]) -> Json {
    Json::Array(list.iter().map(|name| Json::from(*name)).collect())
}

/// The join of a route reads only the rows of the caller, and `read.collections()` is the exact set that the statement
/// read: the two tables and the collection of their rules.
#[test]
fn a_route_reads_a_join_as_its_caller() {
    let server = server(
        "routes.get('/join', async (request, ctx) => Response.json(await ctx.db.read(async (read) => {
    const l = read.alias('l')
    const rows = await read.all(read.sql`SELECT a.code AS code, sum(${l}.${read.field('books/lines', 'amount')}) AS total
        FROM ${read.table('books/lines')} AS ${l} JOIN ${read.table('books/accounts')} AS a ON a.id = ${l}.account
        GROUP BY a.code ORDER BY a.code`)
    return { rows, collections: read.collections() }
})))",
    );
    let collections = names(&["books/accounts", "books/lines", "books/members"]);
    assert_eq!(
        server.route("/join", identity("alice", "member")),
        json!({ "rows": [{ "code": "100", "total": 15 }], "collections": collections })
    );
    assert_eq!(
        server.route("/join", identity("bob", "member")),
        json!({ "rows": [{ "code": "200", "total": 7 }], "collections": collections })
    );
    assert!(server.readers_free(), "each read gave its reader back");
}

/// A streamed route body (the pattern of the README): the `fn` of `db.read` stays pending while a `ReadableStream` pulls
/// the batches of `read.stream`, one batch for each pull, and ends after the last batch. The result has more rows than one
/// batch, and the read gives its reader back.
#[test]
fn a_route_streams_its_body_from_read_stream() {
    let server = server(
        "routes.get('/streamed', async (request, ctx) => {
    let iterator = null
    let failure = null
    let opened
    const isOpen = new Promise((resolve) => { opened = resolve })
    let finish
    const finished = new Promise((resolve) => { finish = resolve })
    const reading = ctx.db.read(async (read) => {
        const q = read.sql`WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < ${10})
            SELECT c.x AS x, l.amount AS amount FROM c CROSS JOIN ${read.table('books/lines')} AS l ORDER BY c.x, l.amount`
        iterator = read.stream(q, { batch: 3 })[Symbol.asyncIterator]()
        opened()
        await finished
    }).catch((error) => { failure = error; opened() })
    const encoder = new TextEncoder()
    let batches = 0
    const body = new ReadableStream({
        async pull(controller) {
            await isOpen
            if (failure !== null) throw failure
            let step
            try {
                step = await iterator.next()
            } catch (error) {
                finish()
                throw error
            }
            if (step.done) {
                finish()
                await reading
                if (failure !== null) throw failure
                controller.enqueue(encoder.encode((batches === 0 ? '[' : ',') + JSON.stringify({ batches }) + ']'))
                controller.close()
                return
            }
            controller.enqueue(encoder.encode((batches === 0 ? '[' : ',') + JSON.stringify(step.value).slice(1, -1)))
            batches += 1
        },
        cancel() { finish() },
    })
    return new Response(body, { headers: { 'content-type': 'application/json' } })
})",
    );
    let mut expected: Vec<Json> = (1..=10).flat_map(|x| [json!({ "x": x, "amount": 5 }), json!({ "x": x, "amount": 10 })]).collect();
    expected.push(json!({ "batches": 7 }));
    assert_eq!(server.route("/streamed", identity("alice", "member")), Json::Array(expected), "20 rows of alice in batches of 3");
    assert!(server.readers_free(), "the read gave its reader back after the last batch");
}

/// `read.table(c, where)` gives the rows of the filter that the read rule also passes. A filter that names no field of
/// the collection, the user or a value that no field holds is `invalid_request`.
#[test]
fn a_table_with_a_where_gives_the_rows_of_the_filter() {
    let server = server(
        "jobs.define('where', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const sum = async (where) => {
        try {
            const rows = await read.all(read.sql`SELECT sum(l.amount) AS total FROM ${read.table('books/lines', where)} AS l`)
            return rows[0].total
        } catch (error) { return error.code === undefined ? error.name : error.code }
    }
    return [
        await sum({ amount: { _gt: 5 } }),
        await sum({ _or: [{ amount: { _eq: 5 } }, { amount: { _eq: 7 } }] }),
        await sum({ company: { _eq: payload.c2 } }),
        await sum(undefined),
        await sum({ nope: { _eq: 1 } }),
        await sum({ amount: { _eq: { _user: 'id' } } }),
        await sum({ _exists: { _collection: 'members', _on: {} } }),
    ]
}))",
    );
    assert_eq!(server.ran("where"), json!([10, 5, null, 15, "invalid_request", "invalid_request", "invalid_request"]));
}

/// An unknown collection, field or alias, and a collection of a package that is no peer, throw at once, in the turn of
/// the call: no request goes to Rust for them.
#[test]
fn unknown_names_throw_synchronously_before_any_request() {
    let server = server(
        "jobs.define('names', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const tries = [
        () => read.table('books/nope'), () => read.table('nope'), () => read.table(7),
        () => read.field('books/lines', 'nope'), () => read.field('books/nope', 'amount'),
        () => read.alias('1a'), () => read.alias('a'.repeat(65)), () => read.alias('books_lines'), () => read.alias('USERS'),
        () => read.alias('_x'), () => read.table('crm/deals'), () => read.field('crm/deals', 'title'),
        () => read.alias('a'.repeat(64)), () => read.field('books/lines', 'id'),
    ]
    const codes = []
    for (const attempt of tries) {
        try { attempt(); codes.push('worked') } catch (error) { codes.push(error.code === undefined ? error.name : error.code) }
    }
    return codes
}))",
    );
    assert_eq!(
        server.ran("names"),
        json!([
            "invalid_request",
            "invalid_request",
            "TypeError",
            "invalid_request",
            "invalid_request",
            "invalid_request",
            "invalid_request",
            "invalid_request",
            "invalid_request",
            "invalid_request",
            "collection_not_a_peer",
            "collection_not_a_peer",
            "worked",
            "worked",
        ])
    );
    assert_eq!(server.read_requests(), ["read:begin", "read:end"], "no name check made a request");
}

/// The scan refuses a table name in the text: the message names the word, the piece and the byte.
#[test]
fn a_table_name_in_the_text_is_invalid_request_naming_the_word_the_piece_and_the_byte() {
    let server = server(
        "jobs.define('direct', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    try { await read.all(read.sql`SELECT * FROM books_lines`); return 'worked' } catch (error) { return [error.code, error.message] }
}))",
    );
    let answer = server.ran("direct");
    assert_eq!(answer[0], "invalid_request", "{answer}");
    let message = answer[1].as_str().unwrap();
    assert!(message.contains(r#"the word "books_lines" of piece 0 at byte 14"#), "{message}");
}

/// Rust checks each name and each peer of a piece list again: a hand-made list reaches Rust with no check of the JS half.
#[test]
fn rust_checks_each_name_and_peer_of_a_hand_made_piece_list() {
    let server = server(
        "jobs.define('by_hand', async ({ payload }) => {
    const ask = async (fields) => JSON.parse(await __test.request(JSON.stringify({ op: 'read', name: 't', view: 'global', as: payload.alice, ...fields })))
    const id = (await ask({ kind: 'begin' })).read
    const lists = [
        ['SELECT 1 FROM ', { t: 'crm/deals' }],
        ['SELECT 1 FROM ', { t: 'books/nope' }],
        ['SELECT 1 FROM ', { t: 'no such name' }],
        ['SELECT ', { f: ['books/lines', 'nope'] }, ' FROM ', { t: 'books/lines' }, ' AS l'],
        ['SELECT 1 AS ', { a: '1a' }],
        ['SELECT 1 AS ', { a: 'books_lines' }],
        ['SELECT 1 AS ', { x: 1 }],
        ['SELECT ', { p: 3 }],
    ]
    const codes = []
    for (const pieces of lists) {
        const answer = await ask({ kind: 'all', read: id, pieces, values: [] })
        codes.push(answer.error === undefined ? 'worked' : answer.error.code)
    }
    const count = ['SELECT count(*) AS n FROM ', { t: 'books/lines' }, ' AS l']
    const good = await ask({ kind: 'all', read: id, pieces: count, values: [] })
    // The read of alice, named in a request as bob: only the user that began a read can use it.
    const asBob = await ask({ kind: 'all', read: id, pieces: count, values: [], as: payload.bob })
    await ask({ kind: 'end', read: id })
    const after = await ask({ kind: 'all', read: id, pieces: ['SELECT 1 AS one'], values: [] })
    return { codes, good: good.rows, asBob: asBob.error === undefined ? asBob.rows : asBob.error.code, after: after.error.code }
})",
    );
    assert_eq!(
        server.ran("by_hand"),
        json!({
            "codes": [
                "collection_not_a_peer", "invalid_request", "invalid_request", "invalid_request", "invalid_request",
                "invalid_request", "invalid_request", "invalid_request",
            ],
            "good": [{ "n": 2 }],
            "asBob": "invalid_request",
            "after": "invalid_request",
        })
    );
}

/// `db.as(user).read` works in a job.
#[test]
fn db_as_user_read_works_in_a_job() {
    let server = server(
        "jobs.define('job', async ({ payload }) => db.as(payload.bob).read(async (read) =>
    read.all(read.sql`SELECT ${read.field('books/accounts', 'code')} AS code FROM ${read.table('books/accounts')} AS a`)))",
    );
    assert_eq!(server.ran("job"), json!([{ "code": "200" }]));
}

/// `db.as(user).read` works in an `after` hook, as that user, with the rules: a new member row of alice in c2 lets her
/// read the lines of c1 and c2 (22); bob in a new company c3 still reads only the lines of c2 (7).
#[test]
fn db_as_user_read_works_in_an_after_hook() {
    let server = server(
        "hooks.after('books/members', 'create', async ({ record }) => {
    const rows = await db.as({ id: record.member, role: 'member' }).read(async (read) =>
        read.all(read.sql`SELECT sum(${read.field('books/lines', 'amount')}) AS total FROM ${read.table('books/lines')}`))
    await db.create('books/accounts', { code: `${record.member}:${rows[0].total}`, company: 'after' })
})
jobs.define('add', async ({ payload }) => {
    await db.create('books/members', { company: payload.c2, member: payload.alice.id })
    await db.create('books/members', { company: 'c3', member: payload.bob.id })
    return 'added'
})
jobs.define('totals', async () => (await db.find('books/accounts', {})).filter((row) => row.company === 'after').map((row) => row.code).sort())",
    );
    assert_eq!(server.ran("add"), json!("added"));
    // The after runner of the commits of the job (ruling 8 of g88) runs their rows until none runs or is due.
    server.runtime.block_on(async {
        let after = support::after_runner(&server.pool, &server.db);
        support::settle(&after).await;
    });
    let mut want = vec![format!("{}:22", test_id("alice")), format!("{}:7", test_id("bob"))];
    want.sort();
    assert_eq!(server.ran("totals"), json!(want));
}

/// Full authority has no `read`, in JS and in Rust.
#[test]
fn full_authority_has_no_read() {
    let server = server(
        "const code = async (attempt) => { try { await attempt(); return 'worked' } catch (error) { return error.code } }
jobs.define('full', async ({ payload }) => {
    const answer = JSON.parse(await __test.request(JSON.stringify({ op: 'read', kind: 'begin', name: 't', view: 'global', as: null })))
    return [await code(() => db.read(async () => 1)), answer.error.code]
})
routes.get('/admin', async (request, ctx) => Response.json([
    await code(() => ctx.admin.db.read(async () => 1)),
    JSON.parse(await __test.request(JSON.stringify({ op: 'read', kind: 'begin', name: 't', view: 'admin', as: null }))).error.code,
]))",
    );
    assert_eq!(server.ran("full"), json!(["unavailable_here", "unavailable_here"]));
    assert_eq!(server.route("/admin", identity("alice", "member")), json!(["unavailable_here", "unavailable_here"]));
}

/// In a transaction a read is `unavailable_here`: a new read, in JS and in Rust, and a read that opened before it.
#[test]
fn a_read_in_a_transaction_is_unavailable_here() {
    let server = server(
        "jobs.define('tx', async ({ payload }) => {
    const alice = payload.alice
    const out = []
    await db.transaction(async () => {
        try { await db.as(alice).read(async () => 1); out.push('worked') } catch (error) { out.push(error.code) }
        const answer = JSON.parse(await __test.request(JSON.stringify({ op: 'read', kind: 'begin', name: 't', view: 'global', as: alice })))
        out.push(answer.error === undefined ? 'worked' : answer.error.code)
    })
    await db.as(alice).read(async (read) => {
        await db.transaction(async () => {
            try { await read.all(read.sql`SELECT 1 AS one`); out.push('worked') } catch (error) { out.push(error.code) }
        })
        out.push((await read.all(read.sql`SELECT 1 AS one`))[0].one)
    })
    return out
})",
    );
    assert_eq!(server.ran("tx"), json!(["unavailable_here", "unavailable_here", "unavailable_here", 1]));
}

/// A call has at most four open reads; when they end, a read opens again.
#[test]
fn a_fifth_open_read_is_invalid_request() {
    let server = server(
        "jobs.define('five', async ({ payload }) => [await fourDeep(payload.alice), await db.as(payload.alice).read(async () => 'again')])",
    );
    assert_eq!(server.ran("five"), json!(["invalid_request", "again"]));
    assert!(server.readers_free());
}

/// A `break` of a stream closes its statement: the next stream of the read opens.
#[test]
fn a_stream_break_closes_the_statement() {
    let server = server(
        "jobs.define('stream', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const q = read.sql`SELECT value AS v FROM json_each(${[1, 2, 3, 4, 5]})`
    const seen = []
    for await (const batch of read.stream(q, { batch: 2 })) { seen.push(batch.map((row) => row.v)); break }
    const all = []
    for await (const batch of read.stream(q, { batch: 2 })) all.push(batch.map((row) => row.v))
    let thrown = null
    try {
        for await (const batch of read.stream(q, { batch: 1 })) throw new Error('in the loop')
    } catch (error) { thrown = error.message }
    const after = []
    for await (const batch of read.stream(q)) after.push(batch.length)
    return { seen, all, thrown, after }
}))",
    );
    assert_eq!(server.ran("stream"), json!({ "seen": [[1, 2]], "all": [[1, 2], [3, 4], [5]], "thrown": "in the loop", "after": [5] }));
}

/// An abort of `signal` while the statement runs stops it, and the call gets `signal.reason`. The read goes on.
#[test]
fn a_signal_abort_mid_statement_rejects_with_the_reason() {
    let timer = TickTimer::new();
    let server = server_timed(
        "jobs.define('abort', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const controller = new AbortController()
    __test.echoBytes(undefined, { hold: 'go' }).then(() => controller.abort('stop'))
    const running = read.all(read.sql`WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) AS n FROM c`,
        { signal: controller.signal })
    __test.mark('sent')
    try {
        await running
        return 'ended'
    } catch (error) {
        return error === 'stop' ? ['reason', (await read.all(read.sql`SELECT 1 AS one`))[0].one] : [error.code, error.message]
    }
}))",
        shared_settings(1, 8),
        timer.clone(),
    );
    let (pool, payload) = (server.pool.clone(), payload());
    let job = ferrobase_log::spawn_on(server.runtime.handle(), async move { pool.run_for_tests("abort", &payload).await });
    support::seen(&server.pool, "mark:sent");
    // The progress handler of the statement reads the clock on the thread of the read: many reads by one thread show
    // that the statement runs.
    timer.clear();
    let started = Instant::now();
    while timer.most() < 20_000 {
        assert!(started.elapsed() < HANG_GUARD, "the statement did not run in {HANG_GUARD:?}");
        std::thread::yield_now();
    }
    server.pool.open_for_tests("go");
    let text = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, job).await }).expect("the job ends").unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Json>(&text).unwrap(), json!(["reason", 1]));
    assert!(server.pool.requests_for_tests().iter().any(|text| text.starts_with(r#"{"op":"read.cancel""#)), "the abort sent a cancel");
}

/// The statement of a read runs until the progress handler has read the clock 20,000 times on one thread.
fn wait_until_the_statement_runs(timer: &TickTimer) {
    timer.clear();
    let started = Instant::now();
    while timer.most() < 20_000 {
        assert!(started.elapsed() < HANG_GUARD, "the statement did not run in {HANG_GUARD:?}");
        std::thread::yield_now();
    }
}

/// `read.cancel` stops only a read that the package of the request began as the user that the request names: a cancel
/// by hand that names bob for the read of alice stops nothing, and the abort of the signal then stops the statement.
#[test]
fn a_cancel_of_another_user_stops_nothing() {
    let timer = TickTimer::new();
    let server = server_timed(
        "jobs.define('other', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const controller = new AbortController()
    __test.echoBytes(undefined, { hold: 'go' }).then(() => controller.abort('stop'))
    const running = read.all(read.sql`WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) AS n FROM c`,
        { signal: controller.signal })
    await __test.echoBytes(undefined, { hold: 'bob' })
    // The read of this call is read 1.
    await __test.request(JSON.stringify({ op: 'read.cancel', h: 9001, read: 1, as: { id: payload.bob.id } }))
    __test.mark('sent')
    try {
        await running
        return 'ended'
    } catch (error) {
        return error === 'stop' ? 'reason' : error.code
    }
}))",
        shared_settings(1, 8),
        timer.clone(),
    );
    let (pool, payload) = (server.pool.clone(), payload());
    let job = ferrobase_log::spawn_on(server.runtime.handle(), async move { pool.run_for_tests("other", &payload).await });
    wait_until_the_statement_runs(&timer);
    server.pool.open_for_tests("bob");
    support::seen(&server.pool, "mark:sent");
    wait_until_the_statement_runs(&timer);
    server.pool.open_for_tests("go");
    let text = server.runtime.block_on(async { tokio::time::timeout(HANG_GUARD, job).await }).expect("the job ends").unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Json>(&text).unwrap(), json!("reason"), "the cancel as bob stopped nothing");
}

/// `fn` settles while a transaction that it did not await is open: the end of the read is served in the transaction, so
/// the read ends (four reads open after it).
#[test]
fn a_read_ends_while_a_transaction_is_open() {
    let server = server(
        "jobs.define('open_tx', async ({ payload }) => {
    const alice = payload.alice
    let opened
    let release
    const isOpen = new Promise((resolve) => { opened = resolve })
    const gate = new Promise((resolve) => { release = resolve })
    let tx
    await db.as(alice).read(async (read) => {
        await read.all(read.sql`SELECT 1 AS one`)
        tx = db.transaction(async () => { opened(); await gate })
        await isOpen
    })
    release()
    await tx
    const four = (depth) => db.as(alice).read(async () => (depth < 4 ? four(depth + 1) : 'four'))
    return four(1)
})",
    );
    assert_eq!(server.ran("open_tx"), json!("four"));
}

/// A read in a transaction gets the text of a read in a transaction, from each view.
#[test]
fn a_read_in_a_transaction_names_the_transaction() {
    let server = server(
        "jobs.define('tx_text', async ({ payload }) => {
    const out = []
    await db.transaction(async (tx) => {
        for (const view of [db.as(payload.alice), tx]) {
            try { await view.read(async () => 1) } catch (error) { out.push(error.message) }
        }
    })
    return out
})",
    );
    let messages = server.ran("tx_text");
    let messages = messages.as_array().unwrap();
    assert_eq!(messages.len(), 2, "{messages:?}");
    for message in messages {
        assert!(message.as_str().unwrap().contains("while a transaction is open: a transaction reads on the writer"), "{message}");
    }
}

/// A read that the code leaves open ends with its call: the reader goes back to the pool.
#[test]
fn the_end_of_the_call_drops_its_reads() {
    let server = server(
        "jobs.define('leave', async ({ payload }) => {
    let opened
    const ready = new Promise((resolve) => { opened = resolve })
    db.as(payload.alice).read(async (read) => {
        await read.all(read.sql`SELECT 1 AS one`)
        opened()
        await new Promise(() => {})
    })
    await ready
    return 'left'
})",
    );
    assert_eq!(server.ran("leave"), json!("left"));
    assert!(server.readers_free(), "the end of the call ended the read");
}

/// A throw in `fn` ends the read (four reads open again after it), and the call gets the throw.
#[test]
fn a_throw_in_fn_ends_the_read_and_the_call_gets_the_throw() {
    let server = server(
        "jobs.define('throw', async ({ payload }) => {
    let message = null
    try {
        await db.as(payload.alice).read(async (read) => { await read.all(read.sql`SELECT 1 AS one`); throw new Error('boom') })
    } catch (error) { message = error.message }
    return [message, await fourDeep(payload.alice)]
})",
    );
    assert_eq!(server.ran("throw"), json!(["boom", "invalid_request"]));
    assert!(server.readers_free());
}

/// `read.all` stops at the memory limit of the call (16 MiB): `too_many_rows`, with a message that names `read.stream`.
#[test]
fn read_all_past_the_call_memory_is_too_many_rows() {
    let server = server(
        "jobs.define('big', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const rows = (count) => read.sql`SELECT printf('%*s', 1048576, 'x') AS v FROM json_each(${Array.from({ length: count }, () => 1)})`
    let big
    try { await read.all(rows(17)); big = 'worked' } catch (error) { big = [error.code, error.message.includes('read.stream')] }
    return { big, small: (await read.all(rows(2))).map((row) => row.v.length) }
}))",
    );
    assert_eq!(server.ran("big"), json!({ "big": ["too_many_rows", true], "small": [1_048_576, 1_048_576] }));
}

/// Ruling 17 of user-sql-read: the cap of `read.all` is the memory limit of the call. A route of a package with
/// `routeMemoryMb: 64` reads 20 rows of 1 MiB (above 16 MiB, below 64 MiB); the same route of a package with no
/// `routeMemoryMb` gets `too_many_rows`.
#[test]
fn a_raised_route_reads_past_the_call_memory() {
    let code = "routes.get('/twenty', async (request, ctx) => {
    try {
        const rows = await ctx.db.read(async (read) =>
            read.all(read.sql`SELECT printf('%*s', 1048576, 'x') AS v FROM json_each(${Array.from({ length: 20 }, () => 1)})`))
        return Response.json({ rows: rows.length, bytes: rows.reduce((sum, row) => sum + row.v.length, 0) })
    } catch (error) {
        return Response.json({ code: error.code })
    }
})";
    let mut raised = bundle(code);
    raised.route_memory.insert(package("books"), 64 * 1024 * 1024);
    let raised = server_of(raised, shared_settings(1, 8), TestTimer::held(), HookLimits::default());
    assert_eq!(raised.route("/twenty", identity("alice", "member")), json!({ "rows": 20, "bytes": 20 * 1_048_576 }));
    let normal = server(code);
    assert_eq!(normal.route("/twenty", identity("alice", "member")), json!({ "code": "too_many_rows" }));
}

/// `holdMs` is 1 ms to the operator's maximum (600,000 ms by default), in JS and in Rust.
#[test]
fn a_hold_out_of_range_is_invalid_request() {
    let server = server(
        "jobs.define('hold', async ({ payload }) => {
    const codes = []
    for (const holdMs of [0, 600001, 1.5, '5']) {
        try { await db.as(payload.alice).read(async () => 1, { holdMs }); codes.push('worked') } catch (error) { codes.push(error.code) }
    }
    const answer = JSON.parse(await __test.request(JSON.stringify({ op: 'read', kind: 'begin', name: 't', view: 'global', as: payload.alice, holdMs: 600001 })))
    codes.push(answer.error.code)
    codes.push(await db.as(payload.alice).read(async () => 'held', { holdMs: 600000 }))
    return codes
})",
    );
    assert_eq!(
        server.ran("hold"),
        json!(["invalid_request", "invalid_request", "invalid_request", "invalid_request", "invalid_request", "held"])
    );
}

/// With a `--read-hold-max-ms` below the default hold (120 s), a read that names no `holdMs` works: its hold is the
/// operator's maximum. A `holdMs` above that maximum is still `invalid_request`.
#[test]
fn a_low_hold_maximum_is_the_default_hold() {
    let limits = HookLimits { read_hold_max: Duration::from_secs(60), ..HookLimits::default() };
    let mut settings = shared_settings(1, 8);
    settings.guard_limits = limits;
    let server = server_with(
        "jobs.define('hold', async ({ payload }) => {
    const plain = await db.as(payload.alice).read(async () => 'read')
    let above
    try { await db.as(payload.alice).read(async () => 1, { holdMs: 60001 }); above = 'worked' } catch (error) { above = error.code }
    return [plain, above, await db.as(payload.alice).read(async () => 'held', { holdMs: 60000 })]
})",
        settings,
        TestTimer::held(),
        limits,
    );
    assert_eq!(server.ran("hold"), json!(["read", "invalid_request", "held"]));
}

/// A field of `users` that a field rule hides is null through the API (the real core schema): a member reads only its own
/// email, a manager reads each one.
#[test]
fn a_hidden_users_field_is_null_through_the_api() {
    let server = server(
        "routes.get('/users', async (request, ctx) => Response.json(await ctx.db.read((read) =>
    read.all(read.sql`SELECT ${read.field('users', 'name')} AS name, email FROM ${read.table('users')} AS u ORDER BY name`))))",
    );
    assert_eq!(
        server.route("/users", identity("bob", "member")),
        json!([{ "name": "Alice", "email": null }, { "name": "Bob", "email": "b@x" }, { "name": "Mia", "email": null }])
    );
    assert_eq!(
        server.route("/users", identity("mia", "manager")),
        json!([{ "name": "Alice", "email": "a@x" }, { "name": "Bob", "email": "b@x" }, { "name": "Mia", "email": "m@x" }])
    );
}

/// `ctx.admin.db.as(user).read` of a route reads as `user`, not as the caller.
#[test]
fn admin_db_as_user_reads_as_that_user() {
    let server = server(&format!(
        "routes.get('/as', async (request, ctx) => Response.json(await ctx.admin.db.as({{ id: '{bob}', role: 'member' }}).read((read) =>
    read.all(read.sql`SELECT code FROM ${{read.table('books/accounts')}} AS a`))))",
        bob = test_id("bob")
    ));
    assert_eq!(server.route("/as", identity("alice", "member")), json!([{ "code": "200" }]));
}

/// The module's `db` has no place in a route: its `read` is `unavailable_here`, with and without `as`.
#[test]
fn the_module_db_read_in_a_route_is_unavailable_here() {
    let server = server(&format!(
        "const code = async (attempt) => {{ try {{ await attempt(); return 'worked' }} catch (error) {{ return error.code }} }}
routes.get('/module', async (request, ctx) => Response.json([
    await code(() => db.as({{ id: '{alice}', role: 'member' }}).read(async () => 1)),
    await code(() => db.read(async () => 1)),
]))",
        alice = test_id("alice")
    ));
    assert_eq!(server.route("/module", identity("alice", "member")), json!(["unavailable_here", "unavailable_here"]));
}

/// A guard and a `before` hook have no `read`: each form is `unavailable_here`.
#[test]
fn a_guard_and_a_before_hook_have_no_read() {
    let server = server(
        "const code = async (attempt) => { try { await attempt(); return 'worked' } catch (error) { return error.code } }
// The request by hand, past each JS check: Rust refuses it in a lease.
const byHand = async (view) => {
    const answer = JSON.parse(await __test.request(JSON.stringify({ op: 'read', kind: 'begin', name: 't', view, as: { id: 'u1', role: 'member' } })))
    return answer.error === undefined ? 'worked' : answer.error.code
}
hooks.guard('books/lines', 'create', async (ctx) => {
    throw reject('seen', [await code(() => ctx.db.read(async () => 1)), await byHand('ctx'), await byHand('global')].join(','))
})
hooks.before('books/accounts', 'create', async (ctx) => {
    const user = { id: 'u1', role: 'member' }
    const codes = [await code(() => ctx.db.read(async () => 1)), await code(() => ctx.db.as(user).read(async () => 1)),
        await code(() => db.as(user).read(async () => 1)), await byHand('ctx'), await byHand('global')]
    throw reject('seen', codes.join(','))
})
const refusal = async (write) => { try { await write(); return 'written' } catch (error) { return `${error.reason}:${error.message}` } }
jobs.define('hooks', async ({ payload }) => [
    await refusal(() => db.as(payload.alice).create('books/lines', { account: 'a', amount: 1, company: payload.c1 })),
    await refusal(() => db.create('books/accounts', { code: '300', company: payload.c1 })),
])",
    );
    assert_eq!(
        server.ran("hooks"),
        json!([
            "seen:unavailable_here,unavailable_here,unavailable_here",
            "seen:unavailable_here,unavailable_here,unavailable_here,unavailable_here,unavailable_here",
        ])
    );
}

/// A data step has no `read`: the module's `db.as(user).read` is `unavailable_here`.
#[test]
fn a_data_step_has_no_read() {
    let body = "import { __registerMigrationStep } from 'ferrobase:server'
__registerMigrationStep('books/0002_a', async () => {
    try { await db.as({ id: 'u1', role: 'member' }).read(async () => 1) } catch (error) { throw new Error(`${error.code}: ${error.message}`) }
})
";
    let pool = match Pool::start_with_timer(bundle(body), Arc::new(schema()), support::pool_settings(2), TestTimer::held()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let mut steps = PoolDataSteps { pool: pool.clone(), limit: Duration::from_secs(3600) };
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    let error = steps.run(&conn, &package("books"), "0002_a", Direction::Up).unwrap_err();
    assert!(error.contains("unavailable_here"), "{error}");
}

/// `read.sql` binds null, a boolean, a number, a string, and an array or an object as its JSON text.
#[test]
fn read_sql_binds_each_kind_of_value() {
    let server = server(
        "jobs.define('values', async ({ payload }) => db.as(payload.alice).read((read) => read.all(read.sql`SELECT ${null} AS n,
    ${true} AS b, ${1.5} AS r, ${7} AS i, ${'x'} AS s, (SELECT group_concat(value, '+') FROM json_each(${[1, 2]})) AS a, ${{ k: 1 }} AS o`)))",
    );
    assert_eq!(server.ran("values"), json!([{ "n": null, "b": 1, "r": 1.5, "i": 7, "s": "x", "a": "1+2", "o": "{\"k\":1}" }]));
}

/// A fragment is frozen and is no promise: `await` gives the fragment itself. An object that is not a fragment of the read
/// is refused.
#[test]
fn a_fragment_is_frozen_and_has_no_then() {
    let server = server(
        "jobs.define('frozen', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const fragments = [read.sql`SELECT 1`, read.table('books/lines'), read.field('books/lines', 'amount'), read.alias('l'),
        read.join([read.sql`1`], ', ')]
    let forged
    try { await read.all({ pieces: ['SELECT 1 AS one'] }); forged = 'worked' } catch (error) { forged = error.name }
    return {
        frozen: fragments.map((fragment) => Object.isFrozen(fragment)),
        then: fragments.map((fragment) => 'then' in fragment),
        same: (await fragments[0]) === fragments[0],
        forged,
    }
}))",
    );
    assert_eq!(
        server.ran("frozen"),
        json!({ "frozen": [true, true, true, true, true], "then": [false, false, false, false, false], "same": true, "forged": "TypeError" })
    );
}

/// `read.join` puts a text or a fragment between its fragments.
#[test]
fn read_join_takes_a_text_or_a_fragment_separator() {
    let server = server(
        "jobs.define('join', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const columns = read.join([read.field('books/accounts', 'code'), read.sql`${'k'} AS kind`], ', ')
    const codes = read.join([read.sql`${'100'}`, read.sql`${'200'}`], read.sql`,`)
    return read.all(read.sql`SELECT ${columns} FROM ${read.table('books/accounts')} AS a WHERE a.code IN (${codes})`)
}))",
    );
    assert_eq!(server.ran("join"), json!([{ "code": "100", "kind": "k" }]));
}

/// `read.stream` takes a tagged template too.
#[test]
fn read_stream_takes_a_template() {
    let server = server(
        "jobs.define('template', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const out = []
    for await (const batch of read.stream`SELECT value AS v FROM json_each(${[1, 2, 3]})`) out.push(...batch.map((row) => row.v))
    return out
}))",
    );
    assert_eq!(server.ran("template"), json!([1, 2, 3]));
}

/// `timeoutMs` 1 to 30,000 and `batch` 1 to 1,000 (ruling 30): out of range is `invalid_request` before any request.
#[test]
fn options_out_of_range_are_invalid_request_before_any_request() {
    let server = server(
        "jobs.define('ranges', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const q = read.sql`SELECT 1 AS one`
    const codes = []
    for (const timeoutMs of [0, 30001, 1.5]) {
        try { await read.all(q, { timeoutMs }); codes.push('worked') } catch (error) { codes.push(error.code) }
        try { read.stream(q, { timeoutMs }); codes.push('worked') } catch (error) { codes.push(error.code) }
    }
    for (const batch of [0, 1001]) {
        try { read.stream(q, { batch }); codes.push('worked') } catch (error) { codes.push(error.code) }
    }
    return codes
}))",
    );
    assert_eq!(server.ran("ranges"), Json::Array(vec![Json::from("invalid_request"); 8]));
    assert_eq!(server.read_requests(), ["read:begin", "read:end"]);
}

/// A `signal` that is aborted at the call rejects at once with its reason, with no request.
#[test]
fn an_aborted_signal_at_the_call_rejects_at_once_with_its_reason() {
    let server = server(
        "jobs.define('early', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const controller = new AbortController()
    controller.abort('early')
    const out = []
    try { await read.all(read.sql`SELECT 1 AS one`, { signal: controller.signal }); out.push('worked') } catch (error) { out.push(error) }
    try { for await (const batch of read.stream(read.sql`SELECT 1 AS one`, { signal: controller.signal })) out.push('batch') } catch (error) { out.push(error) }
    return out
}))",
    );
    assert_eq!(server.ran("early"), json!(["early", "early"]));
    assert_eq!(server.read_requests(), ["read:begin", "read:end"]);
}

/// A write text is `forbidden_sql` with the reason `read_only`.
#[test]
fn a_write_text_is_forbidden_sql_read_only() {
    let server = server(
        "jobs.define('write', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    try { await read.all(read.sql`DELETE FROM x`); return 'worked' } catch (error) { return [error.code, error.reason] }
}))",
    );
    assert_eq!(server.ran("write"), json!(["forbidden_sql", "read_only"]));
}

/// `read.collections()` counts only statements that ran: after an `explain` only, it is empty.
#[test]
fn collections_after_an_explain_only_are_empty() {
    let server = server(
        "jobs.define('explain', async ({ payload }) => db.as(payload.alice).read(async (read) => {
    const plan = await read.explain(read.sql`SELECT count(*) AS n FROM ${read.table('books/lines')} AS l`)
    const keys = Object.keys(plan[0]).sort()
    return { planned: plan.length > 0, keys, collections: read.collections() }
}))",
    );
    assert_eq!(server.ran("explain"), json!({ "planned": true, "keys": ["detail", "id", "parent"], "collections": [] }));
}
