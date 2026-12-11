//! The job runner (docs/specs/2026-12-06-js-runtime-3-design.md, sections 11.3 to 11.6; plan 2, Task 3): the claim, a
//! run on a place of a shared thread, the retries, the recovery after a stop, the trim of failed jobs, and
//! `Jobs::idle`.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. Each test has a
//! `TestClock` for the time of the jobs, which only the test moves, and a held `TestTimer` for the limits of the calls:
//! no limit comes by real time. A test waits on `Jobs::idle()`, on a gate, on a request that the pool recorded, or on
//! `Pool::wait_for_counts`. `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, NewJob, Options, Origin, PackageName, Schema, TestClock, Value, test_id,
};
use ferrobase_js::{JobSettings, Jobs, Pool, PoolSettings};
use support::{CALL_MEMORY, Events, HANG_GUARD, TestTimer, bundle, collect_events, seen, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "results": {
            "fields": {
                "name": { "type": "text", "required": true },
                "attempt": { "type": "int", "required": false },
                "text": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs, db } from 'ferrobase:server'\n";

/// The time of the job clock at the start of each test: 2026-01-01, in ms.
const START_MS: i64 = 1_767_225_600_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn results() -> CollectionName {
    CollectionName::parse("notes/results").unwrap()
}

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

/// The pool settings of the tests: one shared thread of 8 places, the default limits (the held timer holds them).
fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 8 * CALL_MEMORY,
        ..PoolSettings::default()
    }
}

/// One row of `_jobs`.
#[derive(Debug, Clone, PartialEq)]
struct JobRow {
    id: String,
    name: String,
    state: String,
    attempts: u32,
    run_at: i64,
    error: Option<String>,
}

/// The server of a test: a database on `clock`, a pool on the held `timer` attached to it, and the runner. The events
/// of the log are in `events`.
struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    clock: TestClock,
    timer: Arc<TestTimer>,
    events: Events,
}

fn server_with_jobs(schema_json: &str, code: &str) -> Server {
    server_with(schema_json, code, settings(), |job_settings| job_settings)
}

/// A server with the pool `settings`, whose job settings are the defaults of the pool changed by `change`. `before`
/// runs on the database before the runner starts.
fn server_with(schema_json: &str, code: &str, settings: PoolSettings, change: impl FnOnce(JobSettings) -> JobSettings) -> Server {
    server_before(schema_json, code, settings, change, |_| {})
}

fn server_before(
    schema_json: &str,
    code: &str,
    settings: PoolSettings,
    change: impl FnOnce(JobSettings) -> JobSettings,
    before: impl FnOnce(&Database),
) -> Server {
    assert_eq!(schema_json, SCHEMA, "the tests of this file have one schema");
    let events = collect_events();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings.clone(), timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at(START_MS);
    let job_settings = change(JobSettings::for_pool(&settings));
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        clock: Arc::new(clock.clone()),
        failed_job_retention: job_settings.failed_retention,
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    before(&db);
    let db = Arc::new(db);
    pool.attach(db.clone());
    let jobs = Jobs::start(pool.clone(), db.clone(), job_settings).unwrap();
    Server { _dir: dir, db, pool, jobs, clock, timer, events }
}

impl Server {
    fn enqueue(&self, name: &str, payload: &str) -> String {
        self.enqueue_after(name, payload, 0)
    }

    fn enqueue_after(&self, name: &str, payload: &str, delay_ms: i64) -> String {
        let origin = Origin { request_id: "jobs-test".to_string(), caller: None, depth: 0, chain: Vec::new() };
        let job = NewJob { name: name.to_string(), payload: payload.to_string(), key: None, delay_ms };
        self.db.enqueue_job(&origin, job, None).unwrap()
    }

    /// Waits for `Jobs::idle`, with the hang guard as its failure path.
    async fn idle(&self) {
        if tokio::time::timeout(HANG_GUARD, self.jobs.idle()).await.is_err() {
            panic!("the jobs did not become idle in {HANG_GUARD:?}; rows: {:?}", self.job_rows());
        }
    }

    fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }

    /// The rows of `notes/results`, as (name, attempt, text).
    fn results(&self) -> Vec<(String, Option<i64>, Option<String>)> {
        self.db
            .find_records(&Authority::Full, &results(), None, &[], None)
            .unwrap()
            .into_iter()
            .map(|row| {
                let name = match row.get("name") {
                    Some(Value::Text(name)) => name.clone(),
                    other => panic!("a result has no name: {other:?}"),
                };
                let attempt = match row.get("attempt") {
                    Some(Value::Int(attempt)) => Some(*attempt),
                    _ => None,
                };
                let text = match row.get("text") {
                    Some(Value::Text(text)) => Some(text.clone()),
                    _ => None,
                };
                (name, attempt, text)
            })
            .collect()
    }

    /// The runs that the jobs recorded as rows.
    fn runs(&self) -> usize {
        self.results().len()
    }

    /// The runs that the jobs marked with `__test.mark('run')`.
    fn marked_runs(&self) -> usize {
        self.pool.requests_for_tests().iter().filter(|text| *text == "mark:run").count()
    }

    /// The attempts that the result rows of `name` recorded, in order.
    fn attempts_of(&self, name: &str) -> Vec<i64> {
        let mut attempts: Vec<i64> =
            self.results().into_iter().filter(|(of, ..)| of == name).filter_map(|(_, attempt, _)| attempt).collect();
        attempts.sort_unstable();
        attempts
    }

    fn job_rows(&self) -> Vec<JobRow> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT id, name, state, attempts, run_at, error FROM _jobs ORDER BY created_at, id")?;
                statement
                    .query_map([], |row| {
                        Ok(JobRow {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            state: row.get(2)?,
                            attempts: row.get(3)?,
                            run_at: row.get(4)?,
                            error: row.get(5)?,
                        })
                    })?
                    .collect()
            })
            .unwrap()
    }

    fn job_row(&self, name: &str) -> JobRow {
        self.job_rows().into_iter().find(|row| row.name == name).unwrap_or_else(|| panic!("no job row {name}"))
    }

    /// The `job_attempt_failed` events of the job `name`, in order.
    fn attempts_failed(&self, name: &str) -> Vec<support::Event> {
        self.events.named("job_attempt_failed").into_iter().filter(|event| event.field("name") == Some(name)).collect()
    }
}

/// The job `always-fails` counts its runs with the mark `run`, then throws. (A count in a row of the database would be
/// a write that each attempt makes again with other values: a divergence of the job write keys, whose new write of the
/// same deterministic id is `conflict`; spec 11.4.)
const FAILS_ALWAYS: &str = "jobs.define('always-fails', async () => {
    __test.mark('run')
    throw new Error('the job fails')
})
";

/// A job that records its run.
const RECORDS: &str =
    "jobs.define('record', async ({ job }) => { await db.create('notes/results', { name: 'record', attempt: job.attempt }) })
";

/// R1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_runs_one_time_and_its_row_is_deleted() {
    let server = server_with_jobs(SCHEMA, RECORDS);
    server.enqueue("record", "{}");
    server.idle().await;
    assert_eq!(server.attempts_of("record"), [1]);
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
}

/// R2: the twin of the last step sees the run, so the steps with no run prove that the run waits for its time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delayed_job_runs_only_after_the_clock_reaches_its_time() {
    let server = server_with_jobs(SCHEMA, RECORDS);
    server.enqueue_after("record", "{}", 60_000);
    server.idle().await;
    assert_eq!(server.runs(), 0, "nothing is due");
    server.advance(ms(59_999));
    server.idle().await;
    assert_eq!(server.runs(), 0, "a run before the time of the job");
    server.advance(ms(1));
    server.idle().await;
    assert_eq!(server.runs(), 1);
}

/// R3. Mutation: the retry delay is not doubled (`retry_base` for each attempt) → the assertion "no run before the
/// delay" of attempt 3 fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_fails_5_times_runs_at_the_stated_delays_and_then_fails() {
    let server = server_with_jobs(SCHEMA, FAILS_ALWAYS);
    server.enqueue("always-fails", "{}");
    server.idle().await;
    assert_eq!(server.marked_runs(), 1);
    for (attempt, delay_ms) in [(2, 10_000), (3, 20_000), (4, 40_000), (5, 80_000)] {
        server.advance(ms(delay_ms - 1));
        server.idle().await;
        assert_eq!(server.marked_runs(), attempt - 1, "no run before the delay of attempt {attempt}");
        server.advance(ms(1));
        server.idle().await;
        assert_eq!(server.marked_runs(), attempt);
    }
    server.advance(ms(3_600_000));
    server.idle().await;
    assert_eq!(server.marked_runs(), 5, "no sixth run");
    let row = &server.job_rows()[0];
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 5));
    assert!(row.error.as_deref().is_some_and(|error| error.contains("the job fails")), "{row:?}");
    let failed = server.events.named("job_failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].level, tracing::Level::ERROR);
    let attempts = server.attempts_failed("always-fails");
    assert_eq!(attempts.len(), 5);
    assert!(attempts.iter().all(|event| event.level == tracing::Level::WARN));
    let numbers: Vec<&str> = attempts.iter().filter_map(|event| event.field("attempt")).collect();
    assert_eq!(numbers, ["1", "2", "3", "4", "5"]);
}

/// R4.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_attempts_of_jobs_define_replace_the_default() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('two', async () => {
    __test.mark('run')
    throw new Error('the job fails')
}, { attempts: 2 })
",
    );
    server.enqueue("two", "{}");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert_eq!(server.marked_runs(), 2);
    let row = server.job_row("two");
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 2));
    server.advance(ms(3_600_000));
    server.idle().await;
    assert_eq!(server.marked_runs(), 2, "a third run");
}

/// R5: with a largest delay of 15 s, the second and the third delay are 15 s (not 20 s and 40 s).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_retry_delay_stops_at_the_largest() {
    let server = server_with(SCHEMA, FAILS_ALWAYS, settings(), |job_settings| JobSettings { retry_max: ms(15_000), ..job_settings });
    server.enqueue("always-fails", "{}");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert_eq!(server.marked_runs(), 2);
    for attempt in [3, 4] {
        server.advance(ms(14_999));
        server.idle().await;
        assert_eq!(server.marked_runs(), attempt - 1, "a run before the largest delay");
        server.advance(ms(1));
        server.idle().await;
        assert_eq!(server.marked_runs(), attempt, "no run at the largest delay");
    }
    let row = server.job_row("always-fails");
    assert_eq!(row.run_at, server.clock_ms() + 15_000);
}

impl Server {
    fn clock_ms(&self) -> i64 {
        use ferrobase_data::Clock;
        self.clock.now_ms()
    }
}

/// R6: a row of a name that the bundle does not define; the twin job of the bundle runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claimed_job_of_an_unknown_name_fails_with_unknown_job() {
    let server = server_with_jobs(SCHEMA, RECORDS);
    server
        .db
        .with_writer(|conn| {
            conn.execute(
                "INSERT INTO _jobs (id, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
                 VALUES (?1, 'ghost', '{}', NULL, 'waiting', 0, 0, NULL, 0, 0)",
                [test_id("ghost")],
            )
        })
        .unwrap()
        .unwrap();
    server.enqueue("record", "{}");
    server.idle().await;
    let ghost = server.job_row("ghost");
    assert_eq!((ghost.state.as_str(), ghost.attempts, ghost.error.as_deref()), ("failed", 1, Some("unknown_job")));
    assert_eq!(server.attempts_of("record"), [1]);
    let unknown = server.events.named("job_unknown");
    assert_eq!(unknown.len(), 1, "{:?}", server.events.all());
    assert_eq!(unknown[0].level, tracing::Level::ERROR);
}

/// R7. Mutation: no job permit (the runner claims while each permit is taken) → the second row is `running` while the
/// first waits at its gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_most_concurrency_jobs_run_at_one_time() {
    let server = server_with(
        SCHEMA,
        "jobs.define('gated', async ({ payload }) => { await __test.wait(payload.gate); await db.create('notes/results', { name: payload.gate }) })\n",
        settings(),
        |job_settings| JobSettings { concurrency: 1, ..job_settings },
    );
    let first = server.enqueue("gated", "{\"gate\":\"a\"}");
    let second = server.enqueue("gated", "{\"gate\":\"b\"}");
    seen(&server.pool, "wait:a");
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    let rows = server.job_rows();
    let row = |id: &str| rows.iter().find(|row| row.id == id).cloned().unwrap();
    assert_eq!((row(&first).state.as_str(), row(&first).attempts), ("running", 1));
    assert_eq!((row(&second).state.as_str(), row(&second).attempts), ("waiting", 0));
    server.pool.open_for_tests("a");
    seen(&server.pool, "wait:b");
    server.pool.open_for_tests("b");
    server.idle().await;
    assert_eq!(server.runs(), 2);
    assert!(server.job_rows().is_empty());
}

/// R8. Mutation: the end of a thread does not count for a job that is not the cause (a run that ends `Recreated` goes
/// back to `waiting` with its attempt given back) → A's result row has `attempt` 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_a_thread_counts_one_attempt_for_each_started_job_of_the_thread() {
    let server = server_with(
        SCHEMA,
        "jobs.define('a', async ({ job }) => { await __test.wait('a'); await db.create('notes/results', { name: 'a', attempt: job.attempt }) })
jobs.define('b', async ({ job }) => {
    if (job.attempt === 1) { await __test.wait('b'); __test.panic() }
    await db.create('notes/results', { name: 'b', attempt: job.attempt })
})
",
        PoolSettings { shared_threads: 1, ..settings() },
        |job_settings| JobSettings { concurrency: 2, ..job_settings },
    );
    server.enqueue("a", "{}");
    server.enqueue("b", "{}");
    seen(&server.pool, "wait:a");
    seen(&server.pool, "wait:b");
    server.pool.open_for_tests("b");
    server.idle().await;
    for name in ["a", "b"] {
        let row = server.job_row(name);
        assert_eq!((row.state.as_str(), row.attempts, row.error.as_deref()), ("waiting", 1, Some("runtime_recreated: panic")), "{name}");
    }
    server.pool.open_for_tests("a");
    server.advance(ms(10_000));
    server.idle().await;
    assert_eq!(server.attempts_of("a"), [2]);
    assert_eq!(server.attempts_of("b"), [2]);
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
}

/// R8b. Mutation: the memory limit ends each started call of the thread (the rule of the first plan) → A's result row
/// has `attempt` 2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_memory_limit_of_one_job_counts_no_attempt_for_another_job() {
    let server = server_with(
        SCHEMA,
        "jobs.define('a', async ({ job }) => { await __test.wait('a'); await db.create('notes/results', { name: 'a', attempt: job.attempt }) })
jobs.define('b', async ({ job }) => {
    if (job.attempt === 1) { __test.block('b'); const a = []; for (;;) a.push({ i: a.length }) }
    await db.create('notes/results', { name: 'b', attempt: job.attempt })
})
",
        PoolSettings { shared_threads: 1, shared_call_memory_bytes: CALL_MEMORY, ..settings() },
        |job_settings| JobSettings { concurrency: 2, ..job_settings },
    );
    // The fill of B runs in the turn of its gate: a fill in a later turn can end `NeverEnds` (facts 13.5).
    let gate_b = server.pool.shared_gate_for_tests(0, "b");
    server.enqueue("a", "{}");
    seen(&server.pool, "wait:a");
    server.enqueue("b", "{}");
    seen(&server.pool, "block:b");
    gate_b.send(()).unwrap();
    server.jobs_ended(1).await;
    let b = server.job_row("b");
    assert_eq!((b.state.as_str(), b.attempts, b.error.as_deref()), ("waiting", 1, Some("out_of_memory")));
    let failed = server.attempts_failed("b");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].field("outcome"), Some("out_of_memory"));
    let a = server.job_row("a");
    assert_eq!((a.state.as_str(), a.attempts), ("running", 1));
    server.pool.open_for_tests("a");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert_eq!(server.attempts_of("a"), [1]);
    assert_eq!(server.attempts_of("b"), [2]);
}

impl Server {
    /// Waits until `count` runs ended (their row was changed after the run), with the hang guard as its failure path.
    async fn jobs_ended(&self, count: u64) {
        if tokio::time::timeout(HANG_GUARD, self.jobs.ended_for_tests(count)).await.is_err() {
            panic!("{count} runs did not end in {HANG_GUARD:?}; rows: {:?}", self.job_rows());
        }
    }
}

/// R9: a row that a stop left `running` goes back to `waiting` and runs again (its attempt counts); a row at its limit
/// becomes `failed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recover_sets_running_rows_to_waiting_and_a_row_at_its_limit_to_failed() {
    let insert = |conn: &rusqlite::Connection, name: &str, attempts: u32| {
        conn.execute(
            "INSERT INTO _jobs (id, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
             VALUES (?1, ?2, '{}', NULL, 'running', ?3, 0, NULL, 0, 0)",
            rusqlite::params![test_id(name), name, attempts],
        )
    };
    let server = server_before(
        SCHEMA,
        "jobs.define('cut', async ({ job }) => { await db.create('notes/results', { name: 'cut', attempt: job.attempt }) })
jobs.define('spent', async ({ job }) => { await db.create('notes/results', { name: 'spent', attempt: job.attempt }) }, { attempts: 3 })
",
        settings(),
        |job_settings| job_settings,
        |db| {
            db.with_writer(move |conn| {
                insert(conn, "cut", 1)?;
                insert(conn, "spent", 3)
            })
            .unwrap()
            .unwrap();
        },
    );
    server.idle().await;
    assert_eq!(server.attempts_of("cut"), [2], "the cut row did not run again");
    assert_eq!(server.attempts_of("spent"), Vec::<i64>::new());
    let spent = server.job_row("spent");
    assert_eq!((spent.state.as_str(), spent.attempts), ("failed", 3));
    assert_eq!(server.job_rows().len(), 1);
}

/// R10: a time-out of a turn, a time-out of the call, and the memory limit are failed attempts. The turn limit (30 ms)
/// is shorter than the call limit (60 ms), so each move of the timer reaches one limit only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timeout_of_a_turn_of_a_call_and_the_memory_limit_are_failed_attempts() {
    let (turn, call) = (ms(30), ms(60));
    let server = server_with(
        SCHEMA,
        "jobs.define('loop', () => { __test.mark('loop'); for (;;) {} }, { attempts: 1 })
jobs.define('wait', async () => { await __test.wait('never') }, { attempts: 1 })
jobs.define('fill', () => { const a = []; for (;;) a.push({ i: a.length }) }, { attempts: 1 })
",
        PoolSettings { turn_limit: turn, call_limit: call, ..settings() },
        |job_settings| job_settings,
    );
    server.enqueue("loop", "{}");
    seen(&server.pool, "mark:loop");
    server.timer.advance(turn);
    server.idle().await;
    server.enqueue("wait", "{}");
    seen(&server.pool, "wait:never");
    server.timer.advance(call);
    server.pool.wake_limits_for_tests();
    server.idle().await;
    server.enqueue("fill", "{}");
    server.idle().await;
    let mut outcomes = Vec::new();
    for name in ["loop", "wait", "fill"] {
        assert_eq!(server.job_row(name).state, "failed", "{name}");
        let failed = server.attempts_failed(name);
        assert_eq!(failed.len(), 1, "{name}");
        outcomes.push((name, failed[0].field("outcome").map(str::to_string), failed[0].field("reason").map(str::to_string)));
    }
    let text = |value: &str| Some(value.to_string());
    assert_eq!(
        outcomes,
        [("loop", text("timeout"), text("turn")), ("wait", text("timeout"), text("call")), ("fill", text("out_of_memory"), None)]
    );
    assert_eq!(server.job_row("fill").error.as_deref(), Some("out_of_memory"));
}

/// R13: the context of a job is the declared one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_job_context_is_the_declared_one() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('context', async (ctx) => {
    const text = [JSON.stringify(Object.keys(ctx).sort()), ctx.job.name, typeof ctx.job.id, JSON.stringify(ctx.payload)].join(' ')
    await db.create('notes/results', { name: 'context', attempt: ctx.job.attempt, text })
})
",
    );
    server.enqueue("context", "{\"n\":7}");
    server.idle().await;
    assert_eq!(
        server.results(),
        [("context".to_string(), Some(1), Some("[\"db\",\"job\",\"payload\"] context string {\"n\":7}".to_string()))]
    );
}

/// R11: the trim removes a failed job after the retention; the twin, failed later, stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_trim_removes_a_failed_job_after_the_retention() {
    let server = server_with_jobs(SCHEMA, RECORDS);
    let retention = JobSettings::for_pool(&settings()).failed_retention;
    let retention_ms = i64::try_from(retention.as_millis()).unwrap();
    let now = START_MS;
    server
        .db
        .with_writer(move |conn| {
            for (name, updated_at) in [("old", now - retention_ms - 1), ("new", now - retention_ms + 1)] {
                conn.execute(
                    "INSERT INTO _jobs (id, name, payload, key, state, attempts, run_at, origin, error, created_at, updated_at) \
                     VALUES (?1, ?2, '{}', NULL, 'failed', 5, 0, NULL, 'x', 0, ?3)",
                    rusqlite::params![test_id(name), name, updated_at],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap()
        .unwrap();
    server.db.trim_now().unwrap();
    let names: Vec<String> = server.job_rows().into_iter().map(|row| row.name).collect();
    assert_eq!(names, ["new"]);
}

/// R12: a step that writes its progress and enqueues the next step in one `db.transaction` moves forward one time, also
/// when a run fails after its transaction and runs again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_step_that_enqueues_the_next_step_in_one_transaction_moves_forward_one_time() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('step', async ({ payload, job }) => {
    await db.transaction(async (tx) => {
        await tx.create('notes/results', { name: 'step', attempt: payload.n })
        if (payload.n < 3) await jobs.enqueue('step', { n: payload.n + 1 })
    })
    if (payload.n === 1 && job.attempt === 1) throw new Error('the first step fails after its transaction')
})
",
    );
    server.enqueue("step", "{\"n\":1}");
    server.idle().await;
    assert_eq!(server.attempts_of("step"), [1, 2, 3]);
    assert_eq!(server.job_rows().len(), 1, "the first step waits for its retry");
    server.advance(ms(10_000));
    server.idle().await;
    assert_eq!(server.attempts_of("step"), [1, 2, 3], "a step moved forward again");
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
}
