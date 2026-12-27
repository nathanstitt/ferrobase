//! The job runner (docs/specs/2026-12-06-js-runtime-3-design.md, sections 11.3 to 11.6; plan 2, Task 3): the claim, a
//! run on a place of a shared thread, the retries, the recovery after a stop, the trim of failed jobs, and
//! `Jobs::idle`.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. Each test has a
//! `TestClock` for the time of the jobs, which only the test moves, and a held `TestTimer` for the limits of the calls:
//! no limit comes by real time. A test waits on `Jobs::idle()`, on a gate, on a request that the pool recorded, or on
//! `Pool::wait_for_counts`. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, NewJob, Options, Origin, PackageName, Schema, TestClock, Value, test_id,
};
use ferrobase_js::{Class, JobSettings, Jobs, Pool, PoolSettings};
use support::{CALL_MEMORY, Events, HANG_GUARD, TestTimer, bundle, collect_events, seen, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "results": {
            "fields": {
                "name": { "type": "text", "required": true },
                "attempt": { "type": "int", "required": false },
                "text": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "other": {
            "fields": {
                "name": { "type": "text", "required": true }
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
        server_sessions: 1,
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
    /// The after runner of the pair (`Jobs::start_pair`): the job runner with `wait_for_after` waits for it.
    after: Arc<Jobs>,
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
    let start = |pool: Arc<Pool>, database, job_settings: JobSettings| {
        let after_settings = job_settings.for_after_of(pool.settings());
        let source: ferrobase_js::JobsPoolSource = Arc::new(move || pool.clone());
        Jobs::start_pair(source, database, job_settings, after_settings).unwrap()
    };
    server_on(schema_json, code, settings, change, before, start)
}

/// As [`server_before`], with the runner that `start` makes from the pool of the server.
fn server_on(
    schema_json: &str,
    code: &str,
    settings: PoolSettings,
    change: impl FnOnce(JobSettings) -> JobSettings,
    before: impl FnOnce(&Database),
    start: impl FnOnce(Arc<Pool>, Arc<Database>, JobSettings) -> (Arc<Jobs>, Arc<Jobs>),
) -> Server {
    assert_eq!(schema_json, SCHEMA, "the tests of this file have one schema");
    let events = collect_events();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings.clone(), timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let job_settings = change(JobSettings::for_pool(&settings));
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        clock: Arc::new(clock.clone()),
        failed_job_retention: job_settings.failed_retention,
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    before(&db);
    let db = Arc::new(db);
    pool.attach(db.clone());
    let (jobs, after) = start(pool.clone(), db.clone(), job_settings);
    Server { _dir: dir, db, pool, jobs, after, clock, timer, events }
}

impl Server {
    fn enqueue(&self, name: &str, payload: &str) -> String {
        self.enqueue_after(name, payload, 0)
    }

    fn enqueue_after(&self, name: &str, payload: &str, delay_ms: i64) -> String {
        self.enqueue_with(name, payload, None, delay_ms)
    }

    fn enqueue_with(&self, name: &str, payload: &str, key: Option<&str>, delay_ms: i64) -> String {
        let origin = Origin::new("jobs-test".to_string(), None);
        let job = NewJob {
            package: "notes".to_string(),
            name: name.to_string(),
            payload: payload.to_string(),
            key: key.map(str::to_string),
            delay_ms,
        };
        self.db.enqueue_job(&origin, job, None).unwrap()
    }

    /// Waits for `Jobs::idle`, with the hang guard as its failure path.
    async fn idle(&self) {
        if tokio::time::timeout(HANG_GUARD, self.jobs.idle()).await.is_err() {
            panic!("the jobs did not become idle in {HANG_GUARD:?}; rows: {:?}", self.job_rows());
        }
        support::settle(&self.after).await;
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
    fn attempts_failed(&self, name: &str) -> Vec<ferrobase_testlog::Event> {
        self.events.named("job_attempt_failed").into_iter().filter(|event| event.field("name") == Some(name)).collect()
    }
}

/// The job `always-fails` counts its runs in a row (with its attempt), then throws. Each attempt writes with its own
/// key (spec 11.4), so each run makes a new row; with no key, a run again would diverge and update the row of the run
/// before (create-as-update).
const FAILS_ALWAYS: &str = "jobs.define('always-fails', async ({ job }) => {
    await db.create('notes/results', { name: 'always-fails', attempt: job.attempt }, { key: `always-fails-attempt-${job.attempt}` })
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

/// The writer refuses the end: the run is reported, and its row stays `running` for the recovery of the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_end_is_reported_and_the_row_stays_running() {
    let server = server_with_jobs(SCHEMA, RECORDS);
    server.db.refuse_job_ends_for_tests(true);
    let id = server.enqueue("record", "{}");
    server.idle().await;
    let unended = server.jobs.unended();
    assert_eq!(unended.len(), 1, "{unended:?}");
    assert_eq!((unended[0].id.as_str(), unended[0].package.as_str(), unended[0].name.as_str()), (id.as_str(), "notes", "record"));
    assert!(unended[0].error.contains("refused for the test"), "{unended:?}");
    let rows = server.job_rows();
    assert_eq!(rows.iter().map(|row| row.state.as_str()).collect::<Vec<_>>(), ["running"], "{rows:?}");
    let events = server.events.named("job_end_failed");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].level, tracing::Level::ERROR, "{events:?}");
}

/// The runner keeps the last 20 runs with a refused end, and counts them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_runner_keeps_20_refused_ends_and_counts_all() {
    let server = server_with_jobs(SCHEMA, RECORDS);
    server.db.refuse_job_ends_for_tests(true);
    for _ in 0..21 {
        server.enqueue("record", "{}");
    }
    server.idle().await;
    assert_eq!(server.jobs.unended().len(), 20);
    assert_eq!(server.jobs.unended_total(), 21);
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
    assert_eq!(server.runs(), 1);
    for (attempt, delay_ms) in [(2, 10_000), (3, 20_000), (4, 40_000), (5, 80_000)] {
        server.advance(ms(delay_ms - 1));
        server.idle().await;
        assert_eq!(server.runs(), attempt - 1, "no run before the delay of attempt {attempt}");
        server.advance(ms(1));
        server.idle().await;
        assert_eq!(server.runs(), attempt);
    }
    server.advance(ms(3_600_000));
    server.idle().await;
    assert_eq!(server.runs(), 5, "no sixth run");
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
        "jobs.define('two', async ({ job }) => {
    await db.create('notes/results', { name: 'two', attempt: job.attempt }, { key: `two-of-attempt-${job.attempt}` })
    throw new Error('the job fails')
}, { attempts: 2 })
",
    );
    server.enqueue("two", "{}");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert_eq!(server.runs(), 2);
    let row = server.job_row("two");
    assert_eq!((row.state.as_str(), row.attempts), ("failed", 2));
    server.advance(ms(3_600_000));
    server.idle().await;
    assert_eq!(server.runs(), 2, "a third run");
}

/// R5: with a largest delay of 15 s, the second and the third delay are 15 s (not 20 s and 40 s).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_retry_delay_stops_at_the_largest() {
    let server = server_with(SCHEMA, FAILS_ALWAYS, settings(), |job_settings| JobSettings { retry_max: ms(15_000), ..job_settings });
    server.enqueue("always-fails", "{}");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert_eq!(server.runs(), 2);
    for attempt in [3, 4] {
        server.advance(ms(14_999));
        server.idle().await;
        assert_eq!(server.runs(), attempt - 1, "a run before the largest delay");
        server.advance(ms(1));
        server.idle().await;
        assert_eq!(server.runs(), attempt, "no run at the largest delay");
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
                "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
                 VALUES (?1, 'job', 'notes', 'ghost', '{}', NULL, 'waiting', 0, 0, NULL, 0, 0)",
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
    // The claim takes the lowest `run_at`, then the lowest id; two ids of one millisecond have a random order. So the
    // second job is due 1 ms later: the first job is always the one that runs first.
    let first = server.enqueue("gated", "{\"gate\":\"a\"}");
    let second = server.enqueue_after("gated", "{\"gate\":\"b\"}", 1);
    server.advance(ms(1));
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
            "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
             VALUES (?1, 'job', 'notes', ?2, '{}', NULL, 'running', ?3, 0, NULL, 0, 0)",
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
/// is shorter than the call limit (60 ms), so each move of the timer reaches one limit only. The call that waits off
/// the CPU ends at the wall backstop of its limit (ruling 14 of g88).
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
    server.timer.advance(ferrobase_js::call_backstop(call));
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
                    "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, error, created_at, \
                     updated_at) VALUES (?1, 'job', 'notes', ?2, '{}', NULL, 'failed', 5, 0, NULL, 'x', 0, ?3)",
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

/// The insert of a `running` row of the job `name` with the key `key` and its `attempts`, as a stop leaves it.
fn insert_running(conn: &rusqlite::Connection, id: &str, name: &str, key: &str, attempts: u32) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
         VALUES (?1, 'job', 'notes', ?2, '{}', ?3, 'running', ?4, 0, NULL, 0, 0)",
        rusqlite::params![id, name, key, attempts],
    )
}

/// Q1 (review of Task 3): while a keyed job runs, a twin with the same name and key waits (spec 11.2). The retry of the
/// running job would make a second waiting row of the key: the running row ends `replaced` (an event names both ids),
/// the twin runs in its place, and a later start of the runner does not fail. Mutation: the retry sets the row back to
/// `waiting` → the unique index refuses it, and the row stays `running`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn q1_a_retry_while_a_keyed_twin_waits_is_replaced_by_the_twin() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('k', async ({ payload }) => {
    if (payload.first) { await __test.wait('g'); throw new Error('the first fails') }
    await db.create('notes/results', { name: 'twin' })
})
",
    );
    let first = server.enqueue_with("k", "{\"first\":true}", Some("dedupe"), 0);
    seen(&server.pool, "wait:g");
    let twin = server.enqueue_with("k", "{\"first\":false}", Some("dedupe"), 60_000);
    assert_ne!(first, twin);
    server.pool.open_for_tests("g");
    server.idle().await;
    let row = |id: &str| server.job_rows().into_iter().find(|row| row.id == id);
    assert_eq!(row(&first).map(|row| row.state), Some("replaced".to_string()));
    // The row keeps the error of its own attempt, and names its twin.
    let error = row(&first).and_then(|row| row.error).unwrap_or_default();
    assert!(error.starts_with("the first fails\n"), "{error}");
    assert!(error.ends_with(&format!("\nreplaced_by: {twin}")), "{error}");
    let replaced = server.events.named("job_replaced");
    assert_eq!(replaced.len(), 1, "{:?}", server.events.all());
    assert_eq!((replaced[0].field("job_id"), replaced[0].field("by")), (Some(first.as_str()), Some(twin.as_str())));
    assert!(replaced[0].field("package").is_some(), "{:?}", replaced[0]);
    server.advance(ms(60_000));
    server.idle().await;
    assert_eq!(server.runs(), 1);
    assert_eq!(row(&twin), None);
    // A later start (its recovery) does not fail on the `replaced` row. It comes when no job is due: a second runner
    // that started while the twin waited could claim the twin and then be dropped with it.
    assert!(Jobs::start(server.pool.clone(), server.db.clone(), JobSettings::for_pool(&settings())).is_ok());
}

/// Q1, the form of a stop during the run: a stop left the keyed row `running` while its twin waits. The recovery of the
/// start sets the running row to `replaced`, the start does not fail, and the twin runs. Mutation: the recovery sets
/// the row back to `waiting` → `Jobs::start` fails on the unique index.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn q1_a_recovery_while_a_keyed_twin_waits_is_replaced_by_the_twin() {
    let (cut, twin) = (test_id("cut"), test_id("twin"));
    let (cut_row, twin_row) = (cut.clone(), twin.clone());
    let server = server_before(
        SCHEMA,
        "jobs.define('k', async () => { await db.create('notes/results', { name: 'ran' }) })\n",
        settings(),
        |job_settings| job_settings,
        move |db| {
            db.with_writer(move |conn| {
                insert_running(conn, &cut_row, "k", "dedupe", 1)?;
                conn.execute(
                    "INSERT INTO _jobs (id, kind, package, name, payload, key, state, attempts, run_at, origin, created_at, updated_at) \
                     VALUES (?1, 'job', 'notes', 'k', '{}', 'dedupe', 'waiting', 0, 0, NULL, 0, 0)",
                    [&twin_row],
                )
            })
            .unwrap()
            .unwrap();
        },
    );
    server.idle().await;
    let rows = server.job_rows();
    assert_eq!(rows.iter().map(|row| (row.id.as_str(), row.state.as_str())).collect::<Vec<_>>(), [(cut.as_str(), "replaced")]);
    assert_eq!(
        rows[0].error.as_deref(),
        Some(format!("server_stopped: the server stopped during the attempt\nreplaced_by: {twin}").as_str()),
        "the row keeps the error of its own attempt (the stop), and names its twin"
    );
    assert_eq!(server.runs(), 1, "the twin did not run");
}

/// Q3 (review of Task 3): a replayed `db.transaction` does not run its callback; the ids of the run come from the order
/// numbers of the writes, so the create after it gets the same id as in run 1, and the run does not diverge. Mutation:
/// the ids count each `makeId` call → the create after the transaction gets another id, and the run diverges.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn q3_a_replayed_transaction_keeps_the_ids_of_the_later_writes() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('t', async ({ job }) => {
    await db.transaction(async (tx) => { await tx.create('notes/results', { name: 'in-tx' }) })
    await db.create('notes/results', { name: 'after' })
    await db.create('notes/results', { name: 'later' })
    if (job.attempt === 1) throw new Error('fail after the writes')
})
",
    );
    server.enqueue("t", "{}");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert!(server.events.named("job_replay_diverged").is_empty(), "a run again of the same code diverged");
    assert_eq!(server.runs(), 3);
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
}

/// Q4 (review of Task 3): a write with an own key that only run 1 makes takes its ids from its key, so the later writes
/// keep their ids, and the run does not diverge. Mutation: the ids count each `makeId` call → run 2 diverges.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn q4_an_own_key_write_of_one_run_does_not_move_the_ids() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('o', async ({ job }) => {
    if (job.attempt === 1) await db.create('notes/results', { name: 'once' }, { key: 'only-in-run-one-xx' })
    await db.create('notes/results', { name: 'every' })
    if (job.attempt === 1) throw new Error('fail after the writes')
})
",
    );
    server.enqueue("o", "{}");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert!(server.events.named("job_replay_diverged").is_empty(), "a run again of the same code diverged");
    assert_eq!(server.runs(), 2);
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
}

/// Q2 (review of Task 3): two jobs that take turns on one shared thread keep the ids of their own job.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn q2_interleaved_jobs_on_one_shared_thread_keep_their_own_ids() {
    let server = server_with(
        SCHEMA,
        "import { newId } from 'ferrobase:server'
jobs.define('ids', async ({ payload, job }) => {
    const a = newId()
    await __test.wait(payload.gate)
    const b = newId()
    await db.create('notes/results', { name: payload.gate, text: [job.id, a, b].join(' ') })
})
",
        PoolSettings { shared_threads: 1, ..settings() },
        |job_settings| JobSettings { concurrency: 2, ..job_settings },
    );
    server.enqueue("ids", "{\"gate\":\"a\"}");
    seen(&server.pool, "wait:a");
    server.enqueue("ids", "{\"gate\":\"b\"}");
    seen(&server.pool, "wait:b");
    server.pool.open_for_tests("a");
    server.pool.open_for_tests("b");
    server.idle().await;
    for (name, _, text) in server.results() {
        let text = text.unwrap();
        let parts: Vec<&str> = text.split(' ').collect();
        let want = [ferrobase_data::job_ulid(parts[0], "n:0:0").unwrap(), ferrobase_data::job_ulid(parts[0], "n:0:1").unwrap()];
        assert_eq!([parts[1], parts[2]], [want[0].as_str(), want[1].as_str()], "{name}");
    }
}

/// A claim that fails (a trigger refuses it) makes the runner wait on the job clock: 1 s, doubled at each failure, at
/// most 60 s, with one `job_claim_failed` event for each step. When the claim works again, the job runs, and the next
/// failure waits 1 s again. Mutations: no backoff (the runner waits for the next event, and the due job is that event)
/// → the second failure comes with no move of the clock; no cap → the seventh wait is 64 s, so the eighth failure does
/// not come at 60 s (its hang guard fails the test); no reset after a claim that worked → the last step is 60000.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_claim_waits_with_a_backoff_on_the_clock() {
    let server = server_with_jobs(SCHEMA, RECORDS);
    let refuse = "CREATE TRIGGER refuse_claim BEFORE UPDATE OF state ON _jobs WHEN NEW.state = 'running' \
                  BEGIN SELECT RAISE(ABORT, 'the test refuses the claim'); END";
    server.db.with_writer(move |conn| conn.execute_batch(refuse)).unwrap().unwrap();
    server.enqueue("record", "{}");
    let failures = |count| {
        let wait = server.jobs.claims_failed_for_tests(count);
        async move { tokio::time::timeout(HANG_GUARD, wait).await.unwrap_or_else(|_| panic!("{count} claims did not fail")) }
    };
    // The wait doubles from 1 s and stops at 60 s: each failure comes only after the test moves the clock by the wait
    // before it.
    let doubling = [1_000_u64, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000];
    for (count, wait) in (1..).zip(doubling) {
        failures(count).await;
        server.advance(ms(wait));
    }
    failures(9).await;
    let steps = |events: Vec<ferrobase_testlog::Event>| -> Vec<String> {
        events.iter().map(|event| event.field("backoff_ms").unwrap_or("none").to_string()).collect()
    };
    let expected: Vec<String> = doubling.iter().chain([60_000].iter()).map(ToString::to_string).collect();
    assert_eq!(steps(server.events.named("job_claim_failed")), expected, "the wait doubles and stops at 60 s");
    server.db.with_writer(|conn| conn.execute_batch("DROP TRIGGER refuse_claim")).unwrap().unwrap();
    server.advance(ms(60_000));
    server.idle().await;
    assert_eq!(server.attempts_of("record"), [1]);
    // After a claim that worked, the next failure waits 1 s again.
    server.db.with_writer(move |conn| conn.execute_batch(refuse)).unwrap().unwrap();
    server.enqueue("record", "{}");
    failures(10).await;
    let last = steps(server.events.named("job_claim_failed")).pop();
    assert_eq!(last.as_deref(), Some("1000"), "the wait starts again at 1 s after a claim that worked");
}

/// Final review of 3a, item 9: a claim that meets a writer that has stopped (the stop of the server: `server_busy`) is
/// no fault of the claim: one `debug` event `job_claim_stopped`, and no `job_claim_failed` at the level `error`.
/// Mutation: the old log → a `job_claim_failed` event at ERROR for each claim after the stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_after_the_stop_of_the_writer_is_not_an_error() {
    let server = server_with_jobs(SCHEMA, RECORDS);
    server.enqueue_after("record", "{}", 1_000);
    server.db.shutdown().unwrap();
    let failed = server.jobs.claims_failed_for_tests(1);
    server.advance(ms(1_000));
    tokio::time::timeout(HANG_GUARD, failed).await.unwrap_or_else(|_| panic!("no claim came after the stop"));
    assert!(server.events.named("job_claim_failed").is_empty(), "{:?}", server.events.named("job_claim_failed"));
    let stopped = server.events.named("job_claim_stopped");
    assert!(!stopped.is_empty(), "no job_claim_stopped event");
    assert!(stopped.iter().all(|event| event.level == tracing::Level::DEBUG), "{stopped:?}");
}

/// `Jobs::running` counts the runs of claimed jobs only: a claim that is in flight and finds no due job (the runner
/// claims at each wake, here the enqueue of a job that is not due) is no run. `idle` still waits for that claim. The
/// failure that this test pins: a wake of the runner after `idle` made `running` 1 with no job (main CI,
/// `jobs_follow_the_current_pool`). Mutation: `running` reads the count of the claims → 1 while the claim is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_that_finds_no_due_job_is_no_run() {
    let server = server_with_jobs(SCHEMA, RECORDS);
    server.idle().await;
    let (held, go) = server.db.hold_next_write_for_tests("jobs");
    server.enqueue_after("record", "{}", 60_000);
    tokio::time::timeout(HANG_GUARD, held).await.unwrap_or_else(|_| panic!("the wake gave no claim")).unwrap();
    assert_eq!(server.jobs.running(), 0, "a claim in flight is no run");
    drop(go);
    server.idle().await;
    server.advance(ms(60_000));
    server.idle().await;
    assert_eq!((server.runs(), server.jobs.running()), (1, 0));
}

/// Q5 (review of Task 3): a job whose promise nothing can resolve is a failed attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn q5_never_ends_is_a_failed_attempt() {
    let server = server_with_jobs(SCHEMA, "jobs.define('n', () => new Promise(() => {}), { attempts: 1 })\n");
    server.enqueue("n", "{}");
    server.idle().await;
    let row = server.job_row("n");
    assert_eq!((row.state.as_str(), row.error.as_deref()), ("failed", Some("error: never_ends")));
}

impl Server {
    /// The rows of `notes/results` as (id, name, text), sorted by id.
    fn rows_with_ids(&self) -> Vec<(String, String, Option<String>)> {
        let mut rows: Vec<(String, String, Option<String>)> = self
            .db
            .find_records(&Authority::Full, &results(), None, &[], None)
            .unwrap()
            .into_iter()
            .map(|row| {
                let text = |name: &str| match row.get(name) {
                    Some(Value::Text(text)) => Some(text.clone()),
                    _ => None,
                };
                (text("id").unwrap_or_default(), text("name").unwrap_or_default(), text("text"))
            })
            .collect();
        rows.sort();
        rows
    }
}

/// Q6 (review of the job fixes; the ruling of 2026-12-10 that the owner accepted): a create whose id is a `newId()` of
/// the run diverges in the rerun (other values); the first run made the row, so the create becomes an update of that
/// row with the new values, and the job ends. Mutation: no create-as-update (the create goes out as a create) → each
/// rerun fails with `conflict`, and the job ends `failed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn q6_a_rerun_create_of_an_id_of_the_run_updates_the_row_of_the_first_run() {
    let server = server_with_jobs(
        SCHEMA,
        "import { newId } from 'ferrobase:server'
jobs.define('d', async ({ job }) => {
    const a = newId()
    await db.create('notes/results', { id: a, name: 'v' + job.attempt })
    if (job.attempt === 1) throw new Error('fail after the write')
}, { attempts: 3 })
",
    );
    let job = server.enqueue("d", "{}");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
    let id = ferrobase_data::job_ulid(&job, "n:0:0").unwrap();
    assert_eq!(server.rows_with_ids(), [(id, "v2".to_string(), None)], "one row with the latest values");
    let events = server.events.named("job_create_as_update");
    assert_eq!(events.len(), 1, "{:?}", server.events.all());
    assert_eq!((events[0].field("job_id"), events[0].field("collection")), (Some(job.as_str()), Some("notes/results")));
}

/// The twin of Q6 (G130): a create with an id that the app gave, of a row that the first run made, becomes an update
/// too, so the job does not fail for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rerun_create_of_an_id_that_the_app_gave_updates_the_row_of_the_first_run() {
    let given = test_id("given");
    let server = server_with_jobs(
        SCHEMA,
        &format!(
            "jobs.define('d', async ({{ job }}) => {{
    await db.create('notes/results', {{ id: '{given}', name: 'v' + job.attempt }})
    if (job.attempt === 1) throw new Error('fail after the write')
}}, {{ attempts: 2 }})
"
        ),
    );
    server.enqueue("d", "{}");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
    assert_eq!(server.rows_with_ids(), [(given, "v2".to_string(), None)]);
    assert_eq!(server.events.named("job_create_as_update").len(), 1, "{:?}", server.events.all());
}

/// Review 4, item 1: after a divergence, a create of an id of the run whose row this job did NOT make (bob wrote a row
/// with the id that the run gives its second create) stays a create: it fails with the error that the id exists, and
/// bob's row stays. Only an id that a stored answer of this job holds becomes an update (the first create, A2, updates
/// the row A1 of the first run). Mutation: the check reads only that the row exists (the code before this fix) → bob's
/// row is overwritten with `C`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rerun_create_of_an_id_of_the_run_whose_row_another_writer_made_stays_a_create() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('x', async ({ job }) => {
    if (job.attempt === 1) { await db.create('notes/results', { name: 'A1' }); throw new Error('f') }
    await Promise.all([db.create('notes/results', { name: 'A2' }), db.create('notes/results', { name: 'C' })])
}, { attempts: 2 })
",
    );
    let job = server.enqueue("x", "{}");
    server.idle().await;
    let foreign = ferrobase_data::job_ulid(&job, "w:1:0").unwrap();
    let bob = ferrobase_data::test_user(test_id("bob"), "member");
    let op = ferrobase_data::Op::Insert {
        collection: results(),
        row: [("id".to_string(), Value::Text(foreign.clone())), ("name".to_string(), Value::Text("bob-row".to_string()))].into(),
    };
    server.db.write(&bob, vec![op]).unwrap();
    server.advance(ms(10_000));
    server.idle().await;
    let rows = server.rows_with_ids();
    assert!(rows.iter().any(|row| row.0 == foreign && row.1 == "bob-row"), "bob's row was overwritten: {rows:?}");
    let first = ferrobase_data::job_ulid(&job, "w:0:0").unwrap();
    assert!(rows.iter().any(|row| row.0 == first && row.1 == "A2"), "the row of the first run is updated: {rows:?}");
    let row = server.job_row("x");
    assert_eq!(row.state, "failed", "{row:?}");
    assert!(row.error.as_deref().is_some_and(|error| error.contains("exists already")), "{row:?}");
    assert_eq!(server.events.named("job_create_as_update").len(), 1, "{:?}", server.events.named("job_create_as_update"));
}

/// Q8 (review of the job fixes): the rerun changes at its second write. The writes before it replay (A keeps its id);
/// C and D were sent before the answer that reports the divergence, so they keep the ids of the run, and the rows of
/// the first run with those ids (B and B2) are updated (create-as-update); E comes after that answer and gets a random
/// id. One divergence event, two create-as-update events.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn q8_the_ids_of_the_run_after_the_first_differing_write() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('x', async ({ job }) => {
    await db.create('notes/results', { name: 'A', text: job.id })
    if (job.attempt === 1) { await db.create('notes/results', { name: 'B', text: job.id }); await db.create('notes/results', { name: 'B2', text: job.id }); throw new Error('f') }
    await Promise.all([db.create('notes/results', { name: 'C', text: job.id }), db.create('notes/results', { name: 'D', text: job.id })])
    await db.create('notes/results', { name: 'E', text: job.id })
})
",
    );
    let job = server.enqueue("x", "{}");
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
    let rows = server.rows_with_ids();
    let id = |label: &str| ferrobase_data::job_ulid(&job, label).unwrap();
    let of = |name: &str| rows.iter().filter(|row| row.1 == name).map(|row| row.0.clone()).collect::<Vec<_>>();
    assert_eq!(of("A"), [id("w:0:0")], "{rows:?}");
    assert!(of("B").is_empty() && of("B2").is_empty(), "{rows:?}");
    let mut sent_before = [of("C"), of("D")].concat();
    sent_before.sort();
    let mut fixed = vec![id("w:1:0"), id("w:2:0")];
    fixed.sort();
    assert_eq!(sent_before, fixed, "{rows:?}");
    let e = of("E");
    assert_eq!(e.len(), 1);
    assert!(e[0] != id("w:3:0") && e[0][..10] != job[..10], "E kept a fixed id: {rows:?}");
    let diverged = server.events.named("job_replay_diverged");
    assert_eq!(diverged.len(), 1);
    // The event of a primitive of the run is in the span of the run (the blocking work carries its context).
    assert_eq!(diverged[0].spans.last().map(|(name, _)| name.as_str()), Some("ferrobase.job"), "{diverged:?}");
    assert_eq!(server.events.named("job_create_as_update").len(), 2);
}

/// The rows of `notes/other` as (id, name).
fn other_rows(server: &Server) -> Vec<(String, String)> {
    let other = CollectionName::parse("notes/other").unwrap();
    server
        .db
        .find_records(&Authority::Full, &other, None, &[], None)
        .unwrap()
        .into_iter()
        .map(|row| {
            let text = |name: &str| match row.get(name) {
                Some(Value::Text(text)) => text.clone(),
                _ => String::new(),
            };
            (text("id"), text("name"))
        })
        .collect()
}

/// Bob writes a row `bob-row` with the id `id` in `collection`.
fn bob_insert(server: &Server, collection: &str, id: &str) {
    let bob = ferrobase_data::test_user(test_id("bob"), "member");
    let op = ferrobase_data::Op::Insert {
        collection: CollectionName::parse(collection).unwrap(),
        row: [("id".to_string(), Value::Text(id.to_string())), ("name".to_string(), Value::Text("bob-row".to_string()))].into(),
    };
    server.db.write(&bob, vec![op]).unwrap();
}

/// Review 5 of 3a, item 3: the run made the row I0 in `results`, and bob made a row with the same id in `other`. The
/// rerun diverges with a create in `other` at that id: the stored create was in another collection, so the create stays
/// a create and bob's row stays. Mutation: `job_answers_hold` matches the id in any collection (the code before the
/// fix) → bob's row in `other` is overwritten with `O2`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rerun_create_in_another_collection_than_the_stored_create_stays_a_create() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('x', async ({ job }) => {
    if (job.attempt === 1) { await db.create('notes/results', { name: 'A1' }); throw new Error('f') }
    await db.create('notes/other', { name: 'O2' })
}, { attempts: 2 })
",
    );
    let job = server.enqueue("x", "{}");
    server.idle().await;
    let i0 = ferrobase_data::job_ulid(&job, "w:0:0").unwrap();
    bob_insert(&server, "notes/other", &i0);
    server.advance(ms(10_000));
    server.idle().await;
    let other = other_rows(&server);
    assert!(other.iter().any(|row| row.0 == i0 && row.1 == "bob-row"), "bob's row in other was overwritten: {other:?}");
    assert!(server.events.named("job_create_as_update").is_empty(), "{:?}", server.events.named("job_create_as_update"));
    // The twin: the row of the first run in `results` is there, so the id was the run's.
    assert!(server.rows_with_ids().iter().any(|row| row.0 == i0 && row.1 == "A1"), "{:?}", server.rows_with_ids());
}

/// Review 5 of 3a, item 4: a `db.transaction` of the first run returns rows that it read (bob's row, whose id is an id
/// of the run). Only the answer of a create counts: the rerun's create with that id stays a create. Mutation: count each
/// stored answer that holds the id (the code before the fix) → bob's row is overwritten with `A2`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transaction_result_that_holds_an_id_of_the_run_does_not_make_a_create_an_update() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('x', async ({ job }) => {
    if (job.attempt === 1) { const rows = await db.find('notes/results'); await db.transaction(async (tx) => rows); throw new Error('f') }
    await db.create('notes/results', { name: 'A2' })
}, { attempts: 2 })
",
    );
    let job = server.enqueue_after("x", "{}", 5_000);
    let i0 = ferrobase_data::job_ulid(&job, "w:0:0").unwrap();
    bob_insert(&server, "notes/results", &i0);
    server.advance(ms(5_000));
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    let rows = server.rows_with_ids();
    assert!(rows.iter().any(|row| row.0 == i0 && row.1 == "bob-row"), "bob's row was overwritten: {rows:?}");
    let row = server.job_row("x");
    assert!(row.error.as_deref().is_some_and(|error| error.contains("exists already")), "{row:?}");
}

/// Review 5 of 3a, item 4: an update of the first run stores the record of bob's row, whose id is the id that the rerun
/// gives its create. Only the answer of a create counts: the create stays a create. Mutation: as above → bob's row is
/// overwritten with `C`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_answer_that_holds_an_id_of_the_run_does_not_make_a_create_an_update() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('x', async ({ job }) => {
    const [bob] = await db.find('notes/results')
    if (job.attempt === 1) { await db.update('notes/results', bob.id, { text: 'first' }); throw new Error('f') }
    await Promise.all([db.update('notes/results', bob.id, { text: 'second' }), db.create('notes/results', { name: 'C' })])
}, { attempts: 2 })
",
    );
    let job = server.enqueue_after("x", "{}", 5_000);
    let i1 = ferrobase_data::job_ulid(&job, "w:1:0").unwrap();
    bob_insert(&server, "notes/results", &i1);
    server.advance(ms(5_000));
    server.idle().await;
    server.advance(ms(10_000));
    server.idle().await;
    let rows = server.rows_with_ids();
    assert!(rows.iter().any(|row| row.0 == i1 && row.1 == "bob-row"), "bob's row was overwritten: {rows:?}");
    assert!(server.events.named("job_create_as_update").is_empty(), "{:?}", server.events.named("job_create_as_update"));
}

/// Fix round 1, item 1: in a serial pool the runner can pass its check for `after` runs before a commit queues one, and
/// get the place after. It must give the place back, so the queued `after` run starts first (ruling 32). The hold stops the
/// runner with its place, the commit queues the run, and the release lets the runner go on: no timing decides the order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_serial_runner_that_got_the_place_gives_it_to_a_queued_after_run() {
    let server = server_with(SCHEMA, AFTER_AND_JOB, PoolSettings { serial: true, ..settings() }, |job_settings| JobSettings {
        wait_for_after: true,
        ..job_settings
    });
    enqueue_with_the_runner_held(&server, "first").await;
    if tokio::time::timeout(HANG_GUARD, server.jobs.held_places_for_tests(1)).await.is_err() {
        panic!("the runner did not get the place in {HANG_GUARD:?}");
    }
    // The runner holds the one place: the run that this commit queues cannot start yet.
    bob_insert(&server, "notes/other", &test_id("o1"));
    server.jobs.release_places_for_tests();
    seen(&server.pool, "wait:a");
    assert!(
        !server.pool.requests_for_tests().iter().any(|request| request == "mark:job_started"),
        "the job started before the queued after run: {:?}",
        server.pool.requests_for_tests()
    );
    server.pool.open_for_tests("a");
    server.idle().await;
    seen(&server.pool, "mark:job_started");
}

/// Enqueues the job `name` of a serial pool and stops the runner at its next place (`hold_places_for_tests`), before it
/// claims the job. The runner starts with the server, so its first turn can get the place and pass the hold before the
/// hold is on. The test takes the one place first: the runner has then given back the place of its first turn (after a
/// claim before the job was in) or waits for a place, so the place that it gets after the job is in stops at the hold.
async fn enqueue_with_the_runner_held(server: &Server, name: &str) {
    let Ok(Some(place)) = tokio::time::timeout(HANG_GUARD, server.pool.place(Class::Job)).await else {
        panic!("the test did not get the place in {HANG_GUARD:?}");
    };
    server.jobs.hold_places_for_tests();
    server.enqueue(name, "{}");
    drop(place);
}

/// `enqueue_with_the_runner_held` in the order that failed in CI (1 run of about 6, when the test turned the hold on and
/// enqueued, with no place step): the runner's first turn gets the place and passes the hold before the hold is on,
/// and its claim waits for a blocking thread. A current-thread runtime with one blocking thread, which the test keeps
/// until its first wait, forces that order. Red with no place step: the claim of the first turn gets the job, and the
/// job starts before the hold. The runner does not wait for the `after` runs (`wait_for_after` false): that wait reads
/// the `after` rows of the database (g88) on a blocking thread before the place, so with the one blocking thread kept the
/// first turn would never get the place, and the order under test would not come.
#[test]
fn the_runner_is_held_before_the_job_also_when_its_first_turn_passed_the_hold() {
    let runtime = tokio::runtime::Builder::new_current_thread().max_blocking_threads(1).enable_all().build().unwrap();
    runtime.block_on(async {
        let (free, busy) = std::sync::mpsc::channel::<()>();
        let keeper = ferrobase_log::spawn_blocking(move || {
            let _ = busy.recv();
        });
        let server = server_with(SCHEMA, AFTER_AND_JOB, PoolSettings { serial: true, ..settings() }, |job_settings| job_settings);
        // The grant is in the runner's task: when the test sees it, that poll has passed the hold and waits for its claim.
        let placed = async {
            while !server.pool.requests_for_tests().iter().any(|request| request == "place:Job") {
                tokio::task::yield_now().await;
            }
        };
        if tokio::time::timeout(HANG_GUARD, placed).await.is_err() {
            panic!("the runner did not get the place in {HANG_GUARD:?}");
        }
        // The task frees the blocking thread at the first wait of the test.
        let freer = ferrobase_log::spawn(async move { free.send(()) });
        enqueue_with_the_runner_held(&server, "first").await;
        if tokio::time::timeout(HANG_GUARD, server.jobs.held_places_for_tests(1)).await.is_err() {
            panic!("the runner did not stop at the hold in {HANG_GUARD:?}");
        }
        assert!(matches!(freer.await, Ok(Ok(()))));
        assert!(keeper.await.is_ok());
        assert!(
            !server.pool.requests_for_tests().iter().any(|request| request == "mark:job_started"),
            "the job started before the hold: {:?}",
            server.pool.requests_for_tests()
        );
    });
}

/// Review minor 7 of Task 3: the order that failed in CI, with `wait_for_after` (the default of a server), forced by the
/// holds of the runner and no thread race. The runner task runs only at the first wait of the test on a current-thread
/// runtime, so the hold before the claim is on before its first turn: that turn stops with its place, past the hold of
/// the places (which is off) and past the check for `after` runs. The test releases it and enqueues with the place
/// step: the first turn claims before the job is in and gives the place back, and the next turn stops at the hold of
/// the places. Red with no place step: the first turn claims the job, and the job starts before the hold.
#[test]
fn the_runner_that_waits_for_after_runs_is_held_before_the_job_when_its_first_turn_passed_the_hold() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let server = server_with(SCHEMA, AFTER_AND_JOB, PoolSettings { serial: true, ..settings() }, |job_settings| JobSettings {
            wait_for_after: true,
            ..job_settings
        });
        server.jobs.hold_before_claims_for_tests();
        if tokio::time::timeout(HANG_GUARD, server.jobs.held_before_claims_for_tests(1)).await.is_err() {
            panic!("the first turn did not stop before its claim in {HANG_GUARD:?}");
        }
        server.jobs.release_before_claims_for_tests();
        enqueue_with_the_runner_held(&server, "first").await;
        if tokio::time::timeout(HANG_GUARD, server.jobs.held_places_for_tests(1)).await.is_err() {
            panic!("the runner did not stop at the hold in {HANG_GUARD:?}");
        }
        assert!(
            !server.pool.requests_for_tests().iter().any(|request| request == "mark:job_started"),
            "the job started before the hold: {:?}",
            server.pool.requests_for_tests()
        );
    });
}

/// An `after` hook that waits on the gate `a`, and a job that marks its start.
const AFTER_AND_JOB: &str = "import { hooks } from 'ferrobase:server'
hooks.after('notes/other', 'create', async () => { await __test.wait('a') })
jobs.define('first', async () => { __test.mark('job_started') })
";

/// S8: with `wait_for_after` the runner takes no place and claims no job while an `after` run is open (plan 4d, ruling
/// 7); it logs one `debug` event for the wait. The twin: without it, the job starts while the hook waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_runner_waits_for_after() {
    let server = server_with(SCHEMA, AFTER_AND_JOB, settings(), |job_settings| JobSettings { wait_for_after: true, ..job_settings });
    bob_insert(&server, "notes/other", &test_id("o1"));
    seen(&server.pool, "wait:a");
    server.enqueue("first", "{}");
    if tokio::time::timeout(HANG_GUARD, server.jobs.waits_for_after_for_tests(1)).await.is_err() {
        panic!("the runner did not wait for the after run in {HANG_GUARD:?}");
    }
    assert_eq!(server.events.named("job_claim_waits_for_after").len(), 1, "{:?}", server.events.all());
    assert_eq!(server.job_row("first").state, "waiting");
    assert!(!server.pool.requests_for_tests().iter().any(|request| request == "mark:job_started"), "the job started before the hook ended");
    server.pool.open_for_tests("a");
    server.idle().await;
    seen(&server.pool, "mark:job_started");

    // The twin: the runner does not wait, so the job starts while the hook still waits on `a`.
    let server = server_with(SCHEMA, AFTER_AND_JOB, settings(), |job_settings| job_settings);
    bob_insert(&server, "notes/other", &test_id("o1"));
    seen(&server.pool, "wait:a");
    server.enqueue("first", "{}");
    seen(&server.pool, "mark:job_started");
    assert!(server.events.named("job_claim_waits_for_after").is_empty());
    server.pool.open_for_tests("a");
    server.idle().await;
}

/// The job `slow` waits at the gate of its payload, with a cap of one run; `other` has no cap.
const CAPPED: &str = "jobs.define('slow', async ({ payload }) => { await __test.wait(payload.gate); await db.create('notes/results', { name: payload.gate }) }, { concurrency: 1 })
jobs.define('other', async ({ payload }) => { await __test.wait(payload.gate); await db.create('notes/results', { name: payload.gate }) })
";

impl Server {
    /// The states of the rows with these ids, in the order of `ids`; `gone` for a deleted row.
    fn states(&self, ids: &[&String]) -> Vec<String> {
        let rows = self.job_rows();
        ids.iter().map(|id| rows.iter().find(|row| row.id == **id).map_or_else(|| "gone".to_string(), |row| row.state.clone())).collect()
    }
}

/// The cap is per name: each run of `slow` waits for the one before it, and `other`, due after all of them, runs beside
/// the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_name_runs_at_most_its_concurrency_at_once() {
    let server = server_with_jobs(SCHEMA, CAPPED);
    // Each job is due 1 ms after the one before it, so the order of the claims is fixed.
    let a = server.enqueue("slow", "{\"gate\":\"a\"}");
    let b = server.enqueue_after("slow", "{\"gate\":\"b\"}", 1);
    let c = server.enqueue_after("slow", "{\"gate\":\"c\"}", 2);
    let other = server.enqueue_after("other", "{\"gate\":\"o\"}", 3);
    server.advance(ms(3));
    let ids = [&a, &b, &c, &other];
    seen(&server.pool, "wait:a");
    seen(&server.pool, "wait:o");
    assert_eq!(server.states(&ids), ["running", "waiting", "waiting", "running"]);
    server.pool.open_for_tests("a");
    seen(&server.pool, "wait:b");
    assert_eq!(server.states(&ids), ["gone", "running", "waiting", "running"]);
    server.pool.open_for_tests("b");
    seen(&server.pool, "wait:c");
    assert_eq!(server.states(&ids), ["gone", "gone", "running", "running"]);
    server.pool.open_for_tests("c");
    server.pool.open_for_tests("o");
    server.idle().await;
    assert_eq!(server.runs(), 4);
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
}

/// A run that still runs on the old pool after a swap counts for the cap: the new pool takes no second run of its name.
/// Mutation: only the runs of the current pool count → the second run of `slow` starts on the new pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_on_an_old_pool_counts_for_the_concurrency() {
    let current: Arc<Mutex<Option<Arc<Pool>>>> = Arc::default();
    let source = current.clone();
    let server = server_on(
        SCHEMA,
        CAPPED,
        settings(),
        |job_settings| job_settings,
        |_| {},
        move |pool, database, job_settings| {
            *source.lock().unwrap() = Some(pool);
            let source: ferrobase_js::JobsPoolSource = Arc::new(move || source.lock().unwrap().clone().expect("a pool"));
            let after_settings = job_settings.for_after_of(source().settings());
            Jobs::start_pair(source, database, job_settings, after_settings).unwrap()
        },
    );
    let a = server.enqueue("slow", "{\"gate\":\"a\"}");
    seen(&server.pool, "wait:a");
    let code = bundle(&format!("{PRELUDE}{CAPPED}"));
    let new = Pool::start_with_timer(code, Arc::new(schema()), settings(), server.timer.clone()).unwrap();
    new.attach(server.db.clone());
    *current.lock().unwrap() = Some(new.clone());
    let b = server.enqueue("slow", "{\"gate\":\"b\"}");
    // `other` is due after `b`: the claim that takes it saw `b` and did not take it.
    let other = server.enqueue_after("other", "{\"gate\":\"o\"}", 1);
    server.advance(ms(1));
    seen(&new, "wait:o");
    assert_eq!(server.states(&[&a, &b, &other]), ["running", "waiting", "running"]);
    server.pool.open_for_tests("a");
    seen(&new, "wait:b");
    new.open_for_tests("b");
    new.open_for_tests("o");
    server.idle().await;
    assert_eq!(server.runs(), 3);
}

/// With the cap full and another row of the name due, the runner waits for the end of the run: it claims no more. The
/// rows are there before the runner starts, so no wake of an enqueue comes. Mutation: the wait takes the next run time
/// of each name (`next_job_at`) → the time is past, and the runner claims again and again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_name_does_not_make_the_runner_spin() {
    let enqueue_two = |db: &Database| {
        for gate in ["a", "b"] {
            let job = NewJob {
                package: "notes".to_string(),
                name: "slow".to_string(),
                payload: format!("{{\"gate\":\"{gate}\"}}"),
                key: None,
                delay_ms: 0,
            };
            db.enqueue_job(&Origin::new("jobs-test".to_string(), None), job, None).unwrap();
        }
    };
    let server = server_before(SCHEMA, CAPPED, settings(), |job_settings| job_settings, enqueue_two);
    tokio::time::timeout(HANG_GUARD, server.jobs.rests_for_tests(1)).await.expect("the runner did not wait");
    let claims = server.jobs.claims_for_tests();
    assert_eq!(claims, 2, "one claim got a job, and one found no free job");
    // A claim is a command of the writer. A runner that spins sends many while these commands pass the same queue.
    for _ in 0..500 {
        server.db.with_writer(|_| {}).unwrap();
        tokio::task::yield_now().await;
    }
    assert_eq!(server.jobs.claims_for_tests(), claims);
    assert_eq!(server.job_rows().iter().filter(|row| row.state == "waiting").count(), 1, "{:?}", server.job_rows());
    server.pool.open_for_tests("a");
    server.pool.open_for_tests("b");
    server.idle().await;
    assert_eq!(server.runs(), 2);
}

/// `concurrency` is a whole number from 1 to 1,000; each other value refuses the load.
#[test]
fn a_bad_concurrency_refuses_the_load() {
    let load = |value: &str| {
        let code = format!("{PRELUDE}jobs.define('slow', () => {{}}, {{ concurrency: {value} }})\n");
        Pool::start_with_timer(bundle(&code), Arc::new(schema()), settings(), TestTimer::held()).map(drop)
    };
    for value in ["0", "1.5", "1001", "'2'", "null"] {
        let error = match load(value) {
            Ok(()) => panic!("the load with concurrency {value} did not fail"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("jobs.define: the concurrency of the job `slow` must be a whole number from 1 to 1000"), "{value}: {error}");
    }
    for value in ["1", "1000", "undefined"] {
        if let Err(error) = load(value) {
            panic!("the load with concurrency {value} failed: {error}");
        }
    }
}

/// G115a: the text of the request of `jobs.enqueue` has no payload (it goes as bytes beside it), and the job gets the
/// same payload. A hook enqueues through its lease, which gets the same bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_payload_of_enqueue_is_not_in_the_request_json() {
    const CODE: &str = "import { hooks } from 'ferrobase:server'
const text = 'quote \" back \\\\ line \\u2028 é'
jobs.define('keep', async ({ payload }) => { await db.create('notes/results', { name: payload.from, text: payload.text }) })
jobs.define('add', async () => { await jobs.enqueue('keep', { from: 'job', text }) })
hooks.before('notes/other', 'create', async () => { await jobs.enqueue('keep', { from: 'hook', text }) })
";
    let server = server_with_jobs(SCHEMA, CODE);
    server.enqueue("add", "{}");
    server.idle().await;
    let other = CollectionName::parse("notes/other").unwrap();
    let row = [("id".to_string(), Value::Text(test_id("o1"))), ("name".to_string(), Value::Text("x".to_string()))].into();
    // A write with hooks takes the session of the pool.
    let ops = vec![ferrobase_data::Op::Insert { collection: other, row }];
    let session = ferrobase_data::ServerCode::session(server.pool.as_ref(), &ops).unwrap();
    server.db.write_keyed_with(&Authority::Full, Origin::new("jobs-test".to_string(), None), None, ops, session).unwrap();
    server.idle().await;
    let mut results: Vec<(String, Option<String>)> = server.results().into_iter().map(|(name, _, text)| (name, text)).collect();
    results.sort();
    let text = Some("quote \" back \\ line \u{2028} é".to_string());
    assert_eq!(results, [("hook".to_string(), text.clone()), ("job".to_string(), text)]);
    let requests: Vec<serde_json::Value> = server
        .pool
        .requests_for_tests()
        .iter()
        .filter_map(|seen| seen.strip_prefix("enqueue_request:"))
        .map(|request| serde_json::from_str(request).unwrap())
        .collect();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(requests[0].get("payload").is_none(), "{requests:?}");
}

/// The size limit of a payload holds when the payload goes as bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_payload_over_the_limit_is_still_invalid_row() {
    let server = server_with_jobs(
        SCHEMA,
        "jobs.define('keep', () => {})
jobs.define('add', async () => {
    let code = 'ok'
    try { await jobs.enqueue('keep', 'x'.repeat(256 * 1024)) } catch (error) { code = error.code }
    await db.create('notes/results', { name: code })
})
",
    );
    server.enqueue("add", "{}");
    server.idle().await;
    let names: Vec<String> = server.results().into_iter().map(|(name, ..)| name).collect();
    assert_eq!(names, ["invalid_row"]);
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
}

/// A test guard that covers the updates of `notes/results` and lets each pass: a `db.as(user)` update then records the
/// version of its row, and the writer checks it.
struct PassUpdates;

impl ferrobase_data::WriteGuard for PassUpdates {
    fn covers(&self, collection: &CollectionName, operation: ferrobase_data::Operation) -> bool {
        *collection == results() && operation == ferrobase_data::Operation::Update
    }

    fn check(&self, _op: &ferrobase_data::GuardedOp<'_>) -> Result<(), ferrobase_data::WriteError> {
        Ok(())
    }
}

/// A job that updates the result `payload.id` as the user `payload.user` with its attempt. A failed write throws again
/// with its code in the message, so the stored error of the run names the code.
const GUARDED_UPDATE: &str = "jobs.define('guarded', async ({ job, payload }) => {
    try {
        await db.as(payload.user).update('notes/results', payload.id, { text: 'mine', attempt: job.attempt })
    } catch (error) {
        throw new Error('code ' + error.code)
    }
})
";

/// Plan dav-4, Task 3e: the guarded row of a `db.as(user)` write of a job changes in each of the 3 attempts of the write
/// of run 1. The write throws `write_conflict`, so run 1 fails (a `job_attempt_failed` event and the stored error), and
/// the job runs again by its retry rule: run 2 (after the first delay, 10 s) commits, and the job row goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_whose_guarded_row_changes_in_each_attempt_fails_its_run_and_runs_again() {
    let server = server_with_jobs(SCHEMA, GUARDED_UPDATE);
    let id = test_id("r1");
    let row = [("id".to_string(), Value::Text(id.clone())), ("name".to_string(), Value::Text("guarded".to_string()))].into();
    server.db.write_as(&Authority::Full, vec![ferrobase_data::Op::Insert { collection: results(), row }]).unwrap();
    server.db.write_guards().add(&PackageName::parse("passes").unwrap(), Arc::new(PassUpdates));
    let hold = server.db.hold_after_guards_for_tests(3);
    server.enqueue("guarded", &format!(r#"{{"user":{{"id":"{}","role":"member"}},"id":"{id}"}}"#, test_id("alice")));
    let (db, changed) = (server.db.clone(), id.clone());
    let between = ferrobase_log::spawn_blocking(move || {
        for number in 0..3 {
            hold.reached.recv_timeout(HANG_GUARD).expect("the write reaches the hold after its guards");
            let set = [("text".to_string(), Value::Text(format!("between {number}")))].into();
            let op = ferrobase_data::Op::Update { collection: results(), id: ferrobase_data::RowId::from(changed.clone()), set };
            db.write_as(&Authority::Full, vec![op]).unwrap();
            hold.release.send(()).unwrap();
        }
    });
    assert!(between.await.is_ok(), "the writes between the attempts");
    server.idle().await;
    let row = server.job_row("guarded");
    assert_eq!((row.state.as_str(), row.attempts), ("waiting", 1), "{row:?}");
    assert!(row.error.as_deref().is_some_and(|error| error.starts_with("code write_conflict")), "{row:?}");
    assert_eq!(server.attempts_failed("guarded").len(), 1);
    assert_eq!(server.results(), [("guarded".to_string(), None, Some("between 2".to_string()))], "run 1 wrote nothing");

    server.advance(ms(10_000));
    server.idle().await;
    assert_eq!(server.results(), [("guarded".to_string(), Some(2), Some("mine".to_string()))], "run 2 committed");
    assert!(server.job_rows().is_empty(), "{:?}", server.job_rows());
}
