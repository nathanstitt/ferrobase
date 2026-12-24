//! The actor of an audit row of server code (design `docs/specs/2026-12-22-audit-core-design.md`, section 4.3): a job
//! and a scheduled run record `job`, an `after` hook records `system`, and `db.withActor(userId)` records that user with
//! the full authority of the `db`. An actor that is no enabled, not-deleted user is refused with `unknown_actor`.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. Each server has a
//! `TestClock` that only the test moves and a held `TestTimer`. A test waits on `Pool::settled()`, `Cron::idle()` and
//! `Jobs::idle()`. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    AuditEntry, AuditSet, Authority, CollectionName, Database, Durability, NewJob, Op, Options, Origin, PackageName, Row, Schema,
    TestClock, Value, test_id,
};
use ferrobase_js::{Cron, JobSettings, Jobs, Pool, PoolSettings};
use support::{CALL_MEMORY, HANG_GUARD, TestTimer, bundle};

/// The core collection `audit`, as `crates/ferrobase/core/schema.compiled.json` has it.
const CORE: &str = r#"{"formatVersion":6,"collections":{"audit":{"fields":{"at":{"type":"date","required":true},"op":{"type":"enum","values":["create","update","delete","event"],"required":true},"collection":{"type":"text","required":false},"record":{"type":"text","required":false},"parent":{"type":"text","required":false},"actor_kind":{"type":"enum","values":["user","system","cli","job"],"required":true},"actor":{"type":"text","required":false},"changes":{"type":"json","required":false},"kind":{"type":"text","required":false},"detail":{"type":"json","required":false},"package":{"type":"text","required":false}},"indexes":[{"fields":["collection","record","at"],"unique":false},{"fields":["collection","parent","at"],"unique":false},{"fields":["at","_seq","collection","op"],"unique":false},{"fields":["collection","at","_seq","id","op"],"unique":false},{"fields":["actor","at","_seq","collection"],"unique":false},{"fields":["kind","at","_seq"],"unique":false}],"rules":{"read":{"_or":[]},"create":null,"update":null,"delete":null}}}}"#;

/// `notes/results` (each user writes it), `notes/locked` (no user creates or changes it: only full authority) and
/// `notes/notes` (the source of the `after` hook). The audit log records `results` and `locked`.
const NOTES: &str = r#"{"formatVersion":6,"collections":{
    "results":{"fields":{"name":{"type":"text","required":true}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "locked":{"fields":{"name":{"type":"text","required":true}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}},
    "notes":{"fields":{"title":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

const PRELUDE: &str = "import { jobs, cron, hooks, db } from 'ferrobase:server'\n";

/// The time of the clock at the start of each test: 2026-01-01T00:00:00Z, in ms.
const START_MS: i64 = 1_767_225_600_000;

fn collection(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("notes").unwrap(), NOTES).unwrap()).unwrap();
    let entry =
        || AuditEntry { fields: vec!["name".into()], redact: Vec::new(), parent: None, readers: ferrobase_data::AuditReaders::Rule };
    schema.set_audit(AuditSet::new([(collection("notes/results"), entry()), (collection("notes/locked"), entry())]));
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

/// The server of a test: a database with `users` (alice enabled, carol disabled, dave deleted and not disabled) whose
/// commits go to the `after` listener, the pool of `code`, the job runner and the scheduler.
struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    clock: TestClock,
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    cron: Arc<Cron>,
}

fn server(code: &str) -> Server {
    let timer = TestTimer::held();
    let pool = Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings(), timer.clone())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer,
        clock: Arc::new(clock.clone()),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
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
    let jobs = Jobs::start(pool.clone(), db.clone(), JobSettings::for_pool(&settings())).unwrap();
    let cron = Cron::start(pool.clone(), db.clone()).unwrap();
    Server { _dir: dir, db, clock, pool, jobs, cron }
}

impl Server {
    /// Enqueues the job `name` of `notes` with `payload`, as a write of no user.
    fn enqueue(&self, name: &str, payload: &str) {
        let job = NewJob { package: "notes".into(), name: name.into(), payload: payload.into(), key: None, delay_ms: 0 };
        self.db.enqueue_job(&Origin::new("audit-actor".into(), None), job, None).unwrap();
    }

    /// Waits for the scheduler, the runner and the `after` runs, with the hang guard as its failure path.
    async fn idle(&self) {
        if tokio::time::timeout(HANG_GUARD, self.cron.idle()).await.is_err() {
            panic!("the scheduler did not become idle in {HANG_GUARD:?}");
        }
        if tokio::time::timeout(HANG_GUARD, self.jobs.idle()).await.is_err() {
            panic!("the job runner did not become idle in {HANG_GUARD:?}");
        }
        if tokio::time::timeout(HANG_GUARD, self.pool.settled()).await.is_err() {
            panic!("the after runs did not settle in {HANG_GUARD:?}");
        }
    }

    /// Each audit row in commit order, as (collection, op, actor_kind, actor).
    fn audited(&self) -> Vec<(String, String, String, Option<String>)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT collection, op, actor_kind, actor FROM audit ORDER BY _seq, record")?;
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect()
            })
            .unwrap()
    }

    /// The names of the rows of `notes/results`, sorted.
    fn results(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .db
            .find_records(&Authority::Full, &collection("notes/results"), None, &[], None)
            .unwrap()
            .into_iter()
            .map(|row| match row.get("name") {
                Some(Value::Text(name)) => name.clone(),
                other => panic!("a result has no name: {other:?}"),
            })
            .collect();
        names.sort();
        names
    }
}

fn row(collection: &str, op: &str, kind: &str, actor: Option<&str>) -> (String, String, String, Option<String>) {
    (collection.into(), op.into(), kind.into(), actor.map(test_id))
}

/// J1: the write of a job records `job` with no actor, and so does the job of a schedule when it is due.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_and_a_scheduled_job_record_the_kind_job() {
    let code = "jobs.define('plain', async ({ payload }) => { await db.create('notes/results', { name: payload.name }) })
cron.schedule('five', '*/5 * * * *', 'plain', { payload: { name: 'scheduled' } })
";
    let server = server(code);
    server.idle().await;
    server.enqueue("plain", r#"{"name":"enqueued"}"#);
    server.idle().await;
    server.clock.advance(Duration::from_secs(5 * 60));
    server.idle().await;

    assert_eq!(server.results(), ["enqueued", "scheduled"]);
    assert_eq!(server.audited(), [row("notes/results", "create", "job", None), row("notes/results", "create", "job", None)]);
}

/// J2: the write of an `after` hook (no caller) records `system`, not the user of the write that woke it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_write_of_an_after_hook_records_the_kind_system() {
    let code = "hooks.after('notes/notes', 'create', async () => { await db.create('notes/results', { name: 'after' }) })\n";
    let server = server(code);
    let alice = ferrobase_data::test_user(test_id("alice"), "member");
    let row_of: Row = [("id".to_string(), Value::Text(test_id("n1")))].into();
    let ops = vec![Op::Insert { collection: collection("notes/notes"), row: row_of }];
    let origin = Origin::new("audit-actor".into(), Some(alice.clone()));
    server.db.write_keyed_with(&Authority::User(alice), origin, None, ops, None).unwrap();
    server.idle().await;

    assert_eq!(server.results(), ["after"]);
    assert_eq!(server.audited(), [row("notes/results", "create", "system", None)]);
}

/// J3: `db.withActor(alice)` writes a row of `notes/locked` that only full authority may create, and changes it by raw
/// SQL and in a transaction: each audit row names alice as the user. An unknown id, a disabled user and a deleted user
/// are refused with `unknown_actor`, and their writes leave no row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_of_with_actor_records_the_user_with_full_authority() {
    let code = "jobs.define('named', async ({ payload }) => {
    const named = db.withActor(payload.user)
    await named.create('notes/locked', { id: payload.id, name: 'created' })
    await named.sql`UPDATE notes_locked SET name = 'by sql'`
    await named.transaction(async (tx) => { await tx.update('notes/locked', payload.id, { name: 'in a transaction' }) })
    await db.create('notes/results', { name: typeof named.as })
    for (const who of payload.refused) {
        try {
            await db.withActor(who).create('notes/results', { name: 'refused' })
        } catch (error) {
            await db.create('notes/results', { name: error.code })
        }
    }
})
";
    let server = server(code);
    let refused = [test_id("nobody"), test_id("carol"), test_id("dave")];
    let payload = serde_json::json!({ "user": test_id("alice"), "id": test_id("l1"), "refused": refused });
    server.enqueue("named", &payload.to_string());
    server.idle().await;

    assert_eq!(server.results(), ["undefined", "unknown_actor", "unknown_actor", "unknown_actor"]);
    let locked = |op: &str| row("notes/locked", op, "user", Some("alice"));
    let own = || row("notes/results", "create", "job", None);
    assert_eq!(server.audited(), [locked("create"), locked("update"), locked("update"), own(), own(), own(), own()]);
}

/// J4 (design 4.4): server code with full authority cannot write `audit`: `db.sql` insert, update and delete, `tx.sql`
/// in a transaction, and `db.create('audit', …)` each fail with `audit_read_only`, and no audit row changes. A
/// transaction that catches the refusal of its `tx.sql` and writes on fails whole at its commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_code_cannot_write_the_audit_log() {
    let code = "jobs.define('forge', async () => {
    await db.create('notes/results', { name: 'seed' })
    const codes = []
    const attempt = async (run) => { try { await run(); codes.push('ok') } catch (error) { codes.push(error.code) } }
    await attempt(() => db.sql`INSERT INTO audit (id, at, op, collection, record, actor_kind, changes) VALUES ('x', 1, 'create', 'notes/results', 'x', 'system', '{}')`)
    await attempt(() => db.sql`UPDATE audit SET op = 'delete'`)
    await attempt(() => db.sql`DELETE FROM audit`)
    await attempt(() => db.transaction(async (tx) => { await tx.sql`DELETE FROM audit` }))
    await attempt(() => db.create('audit', { at: 1, op: 'create', collection: 'notes/results', record: 'x', actor_kind: 'system', changes: {} }))
    // A transaction that catches the refusal and goes on fails whole at its commit.
    await attempt(() => db.transaction(async (tx) => {
        try { await tx.sql`DELETE FROM audit` } catch (error) { }
        await tx.create('notes/results', { name: 'caught' })
    }))
    await db.create('notes/results', { name: codes.join(' ') })
})
";
    let server = server(code);
    server.enqueue("forge", "{}");
    server.idle().await;

    let refused = ["audit_read_only"; 6].join(" ");
    assert_eq!(server.results(), [refused.as_str(), "seed"]);
    let own = || row("notes/results", "create", "job", None);
    assert_eq!(server.audited(), [own(), own()]);
}
