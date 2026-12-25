//! `db.audit.event(event)` of server code (design `docs/specs/2026-12-22-audit-core-design.md`, section 12): the global
//! `db`, `db.withActor(userId)`, `ctx.admin.db` and the handle of a transaction write an event of the package of the
//! module. Outside a transaction an event is a commit of its own; on a transaction it joins that commit. The actor is that
//! of the origin: a job records `job`, `withActor` the user, the caller of a route `user` and the caller. A bad event is
//! `audit_event`; a named actor that is no enabled user is `unknown_actor`.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. Each server has a held
//! `TestTimer`. A test waits on `Jobs::idle()` of the job runner and of the after runner. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    AuditEntry, AuditSet, Authority, CollectionName, Database, Durability, NewJob, Options, Origin, PackageName, Schema, SessionKindValue,
    SessionValues, User, Value, test_id,
};
use ferrobase_js::{
    JobSettings, Jobs, Pool, PoolSettings, RouteIdentity, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody,
};
use support::{CALL_MEMORY, HANG_GUARD, TestTimer, bundle};

/// The core collection `audit`, as `crates/ferrobase/core/schema.compiled.json` has it (with a read rule that no user passes).
const CORE: &str = r#"{"formatVersion":6,"collections":{"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq","collection","op"],"unique":false},{"fields":["collection","at","_seq","id","op"],"unique":false},{"fields":["actor","at","_seq","collection"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

/// `notes/results` (registered with the audit log) and `notes/log` (the outcome of a job, not registered).
const NOTES: &str = r#"{"formatVersion":6,"collections":{
    "results":{"fields":{"name":{"type":"text","required":true}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "log":{"fields":{"name":{"type":"text","required":true}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

/// `other/x`: a collection of another package.
const OTHER: &str = r#"{"formatVersion":6,"collections":{
    "x":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

const CODE: &str = "import { jobs, routes, db, hooks } from 'ferrobase:server'
hooks.after('notes/results', 'create', async ({ record, run }) => {
    if (record.name !== 'after') return
    await db.audit.event({ kind: 'by.after', collection: 'results', record: record.id, detail: {} })
    if (run.attempt === 1) throw new Error('the first attempt fails after its event')
    await db.create('notes/log', { name: `after:${run.attempt}` })
})
const run = async (work) => { try { await work(); return 'ok' } catch (error) { return error.code ?? error.name } }
jobs.define('events', async ({ payload }) => {
    const codes = []
    codes.push(await run(() => db.audit.event({ kind: 'by.job', collection: 'results', record: 'r1', detail: { n: 1 } })))
    codes.push(await run(() => db.withActor(payload.alice).audit.event({ kind: 'by.name', detail: {} })))
    for (const who of payload.refused) codes.push(await run(() => db.withActor(who).audit.event({ kind: 'refused', detail: {} })))
    codes.push(await run(() => db.audit.event({ kind: 'Bad', detail: {} })))
    codes.push(await run(() => db.audit.event({ kind: 'big', detail: { t: 'x'.repeat(1100) } })))
    codes.push(await run(() => db.audit.event({ kind: 'foreign', collection: 'other/x', detail: {} })))
    codes.push(await run(() => db.audit.event({ kind: 'extra', detail: {}, actor: 'someone' })))
    codes.push(await run(() => db.audit.event('x')))
    codes.push(await run(() => db.transaction(async (tx) => {
        await tx.create('notes/results', { id: payload.r2, name: 'in tx' })
        await tx.audit.event({ kind: 'in.tx', collection: 'results', record: payload.r2, detail: {} })
    })))
    codes.push(await run(() => db.transaction(async (tx) => {
        for (let i = 0; i < 64; i++) await tx.audit.event({ kind: 'bulk', detail: { i } })
        await tx.audit.event({ kind: 'bulk', detail: { i: 64 } })
    })))
    codes.push(await run(() => db.transaction(async (tx) => {
        await tx.audit.event({ kind: 'rolled.back', detail: {} })
        throw new Error('no')
    })))
    codes.push(typeof db.as({ id: payload.alice, role: 'member' }).audit)
    await db.create('notes/log', { name: codes.join(' ') })
})
jobs.define('again', async ({ payload }) => {
    await db.audit.event({ kind: payload.first, detail: {} })
    await db.create('notes/log', { id: payload.id, name: 'between' })
    await db.audit.event({ kind: 'last', detail: {} })
    if (payload.fail) throw new Error('the run fails after its writes')
    return 'done'
})
jobs.define('swap', async ({ payload }) => {
    await db.audit.event({ kind: payload.first, detail: {} })
    if (payload.fail) throw new Error('the run fails after its event')
    return 'done'
})
routes.get('/event', async (request, ctx) => {
    await ctx.admin.db.audit.event({ kind: 'by.caller', detail: {} })
    return Response.json({ db: typeof ctx.db.audit })
})
";

fn collection(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), NOTES).unwrap()).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("other").unwrap(), OTHER).unwrap()).unwrap();
    let entry =
        || AuditEntry { fields: vec!["name".into()], redact: Vec::new(), parent: None, readers: ferrobase_data::AuditReaders::Rule };
    schema.set_audit(AuditSet::new([(collection("notes/results"), entry())]));
    schema.validate().unwrap();
    schema
}

fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 8 * CALL_MEMORY,
        after_calls: 8,
        ..PoolSettings::default()
    }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    /// The after runner (ruling 8 of g88).
    after: Arc<Jobs>,
}

/// A server of [`CODE`] with `users` (alice enabled, carol disabled, dave deleted) and the job runner.
fn server() -> Server {
    let timer = TestTimer::held();
    let pool = Pool::start_with_timer(bundle(CODE), Arc::new(schema()), settings(), timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    // The data layer reads `users` to check an actor; this test server has no core `users` collection, only its table.
    let users = [(test_id("alice"), 0, 0), (test_id("carol"), 1, 0), (test_id("dave"), 0, 1)];
    db.with_writer(move |conn| {
        conn.execute_batch(
            "CREATE TABLE users (id TEXT PRIMARY KEY, disabled INTEGER NOT NULL DEFAULT 0, deleted INTEGER NOT NULL DEFAULT 0) STRICT",
        )?;
        for (id, disabled, deleted) in users {
            conn.execute("INSERT INTO users (id, disabled, deleted) VALUES (?1, ?2, ?3)", rusqlite::params![id, disabled, deleted])?;
        }
        Ok::<(), rusqlite::Error>(())
    })
    .unwrap()
    .unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let source = pool.clone();
    let (jobs, after) = Jobs::start_pair(
        Arc::new(move || source.clone()),
        db.clone(),
        JobSettings::for_pool(&settings()),
        // A failed `after` attempt is due again at once: J5 needs no move of the clock.
        JobSettings { retry_base: Duration::ZERO, ..JobSettings::for_after(&settings()) },
    )
    .unwrap();
    Server { _dir: dir, db, pool, jobs, after }
}

/// One event row: (kind, collection, record, actor_kind, actor, package, _seq).
type Event = (String, Option<String>, Option<String>, String, Option<String>, String, i64);

impl Server {
    async fn idle(&self) {
        if tokio::time::timeout(HANG_GUARD, self.jobs.idle()).await.is_err() {
            panic!("the job runner did not become idle in {HANG_GUARD:?}");
        }
        if tokio::time::timeout(HANG_GUARD, self.after.idle()).await.is_err() {
            panic!("the after runs did not settle in {HANG_GUARD:?}");
        }
    }

    /// Each event row, in commit order and then by id.
    fn events(&self) -> Vec<Event> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare(
                    "SELECT kind, collection, record, actor_kind, actor, package, _seq FROM audit WHERE op = 'event' ORDER BY _seq, id",
                )?;
                statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)))?
                    .collect()
            })
            .unwrap()
    }

    /// The `_seq` of the create row of the record `id`.
    fn create_seq(&self, id: &str) -> i64 {
        let id = id.to_string();
        self.db
            .read_for_tests(move |conn| {
                conn.query_row("SELECT _seq FROM audit WHERE op = 'create' AND record = ?1", [id], |row| row.get(0))
            })
            .unwrap()
    }

    /// The names of the rows of `notes/log`.
    fn log(&self) -> Vec<String> {
        self.db
            .find_records(&Authority::Full, &collection("notes/log"), None, &[], None)
            .unwrap()
            .into_iter()
            .map(|row| match row.get("name") {
                Some(Value::Text(name)) => name.clone(),
                other => panic!("a log row has no name: {other:?}"),
            })
            .collect()
    }
}

fn kinds(events: &[Event]) -> Vec<&str> {
    events.iter().map(|event| event.0.as_str()).collect()
}

/// J1: the events of a job: `db.audit.event` records `job`, `db.withActor` the user; an actor that is unknown, disabled
/// or deleted is `unknown_actor`; a bad kind, a big detail, a collection of another package and a field that is not of an
/// event are `audit_event`, and a value that is not an object a `TypeError`. In a transaction the event has the number of
/// the create of the transaction; a transaction with a 65th event, and one that throws, write none. `db.as(user)` has no
/// `audit`. The package of each row is `notes`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_events_of_a_job() {
    let server = server();
    let refused = [test_id("nobody"), test_id("carol"), test_id("dave")];
    let payload = serde_json::json!({ "alice": test_id("alice"), "refused": refused, "r2": test_id("r2") });
    let job = NewJob { package: "notes".into(), name: "events".into(), payload: payload.to_string(), key: None, delay_ms: 0 };
    server.db.enqueue_job(&Origin::new("audit-event".into(), None), job, None).unwrap();
    server.idle().await;

    let codes = "ok ok unknown_actor unknown_actor unknown_actor audit_event audit_event audit_event audit_event TypeError ok \
                 audit_event Error undefined";
    assert_eq!(server.log(), [codes]);
    let events = server.events();
    assert_eq!(kinds(&events), ["by.job", "by.name", "in.tx"]);
    let notes = || "notes".to_string();
    let shape = |event: &Event| (event.0.clone(), event.1.clone(), event.2.clone(), event.3.clone(), event.4.clone(), event.5.clone());
    assert_eq!(shape(&events[0]), ("by.job".into(), Some("notes/results".into()), Some("r1".into()), "job".into(), None, notes()));
    assert_eq!(shape(&events[1]), ("by.name".into(), None, None, "user".into(), Some(test_id("alice")), notes()));
    assert_eq!(shape(&events[2]), ("in.tx".into(), Some("notes/results".into()), Some(test_id("r2")), "job".into(), None, notes()));
    assert_eq!(events[2].6, server.create_seq(&test_id("r2")), "the event and the create of the transaction share a commit");
}

fn limits() -> RouteLimits {
    RouteLimits {
        call: Duration::from_secs(10),
        call_wall: Duration::from_secs(30),
        stream_call: Duration::from_secs(10),
        wait: Duration::ZERO,
    }
}

/// J2: `ctx.admin.db.audit.event` in a route records `user` and the caller; `ctx.db` of the route (it acts for the
/// caller) has no `audit`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_event_of_a_route_records_its_caller() {
    let server = server();
    let matched = match server.pool.find_route("notes", "GET", "/event") {
        RouteLookup::Found(found) => found,
        other => panic!("GET /event finds no route: {other:?}"),
    };
    let user = User { id: test_id("alice").into(), role: "member".into(), session: SessionValues::of(SessionKindValue::User, false) };
    let caller = RouteIdentity { user, scopes: None, mark: None, session: None, recheck: None };
    let request = RouteRequest {
        matched,
        method: "GET".to_string(),
        url: "https://app.test/event".to_string(),
        headers: Vec::new(),
        caller: Some(caller),
        client: None,
        body: None,
        request_id: "request-1".to_string(),
        session_slot: None,
    };
    let answer = tokio::time::timeout(HANG_GUARD, server.pool.route(request, limits())).await.expect("the route answers");
    let RouteResponse::Head { status, body, .. } = answer else { panic!("an error answer") };
    let RouteResponseBody::Bytes(bytes) = body else { panic!("a body in memory") };
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json, serde_json::json!({ "db": "undefined" }));
    let events = server.events();
    assert_eq!(kinds(&events), ["by.caller"]);
    assert_eq!((events[0].3.as_str(), events[0].4.clone()), ("user", Some(test_id("alice"))));
}

/// The job id of the runs of J3 and J4: a ULID, as the id of each row of `_jobs` is.
const JOB: &str = "01JKAUDITEVENT000000000000";

impl Server {
    /// One run of the job `name` as a run of the job `JOB`, with `payload`.
    async fn run(&self, name: &str, payload: serde_json::Value) -> Result<String, ferrobase_js::CallError> {
        let payload = payload.to_string();
        tokio::time::timeout(HANG_GUARD, self.pool.run_job_for_tests(JOB, name, &payload)).await.expect("the run ends")
    }

    fn seq(&self) -> u64 {
        self.db.seq().unwrap()
    }
}

/// J3: an event outside a transaction takes the next order number of the job run, as a record write does: a run again
/// gets the stored answer of each event that committed, and writes no row and makes no commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_again_of_a_job_writes_its_events_once() {
    let server = server();
    let payload = |fail: bool| serde_json::json!({ "first": "first", "id": test_id("l1"), "fail": fail });
    assert!(server.run("again", payload(true)).await.is_err(), "the first run throws after its writes");
    let after = server.seq();
    assert_eq!(server.run("again", payload(false)).await, Ok("\"done\"".to_string()));
    assert_eq!(kinds(&server.events()), ["first", "last"], "the run again wrote no event");
    assert_eq!(server.seq(), after, "the run again made no commit");
}

/// J4: a run again that writes another event at the place of an event diverges (spec 11.4): the event is a new write,
/// and the run does not fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_again_with_another_event_diverges() {
    let server = server();
    let payload = |first: &str, fail: bool| serde_json::json!({ "first": first, "fail": fail });
    assert!(server.run("swap", payload("first", true)).await.is_err(), "the first run throws after its event");
    assert_eq!(server.run("swap", payload("other", false)).await, Ok("\"done\"".to_string()));
    assert_eq!(kinds(&server.events()), ["first", "other"]);
}

/// J5 (merge item M5): an event of an `after` run takes the write key of its place, as the event of a job run does
/// (`TopCall::job` is the id of the `after` row). The first attempt throws after its event; the second attempt gets the
/// stored answer of that event, writes no second row, and ends. Mutation: an `after` run with no job id → each attempt
/// writes its own event, and the kinds are `by.after` two times.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_of_an_after_run_is_written_once_over_its_attempts() {
    let server = server();
    let row = [("id".to_string(), Value::Text(test_id("ra"))), ("name".to_string(), Value::Text("after".to_string()))].into();
    let insert = ferrobase_data::Op::Insert { collection: collection("notes/results"), row };
    server.db.system_write(vec![insert], |_| Ok(())).unwrap();
    server.idle().await;
    assert_eq!(server.log(), ["after:2"], "the second attempt ended");
    let events = server.events();
    assert_eq!(kinds(&events), ["by.after"], "the second attempt wrote no event");
    assert_eq!((events[0].1.as_deref(), events[0].2.clone()), (Some("notes/results"), Some(test_id("ra"))));
}
