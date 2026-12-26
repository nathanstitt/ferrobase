//! The cron of server code (docs/plans/2026-12-12-js-runtime-3b.md, ruling 22; Task 9): the five-field parser and the
//! next run of each form (K1 to K3), and the scheduler with a pool, a database and the job runner (K4 to K8).
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. Each server has a
//! `TestClock` for the time of the jobs and the schedules, which only the test moves, and a held `TestTimer` for the
//! limits of the calls. A test waits on `Cron::idle()` and `Jobs::idle()`. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Authority, Clock, CollectionName, Database, Durability, NewJob, Options, Origin, PackageName, Schema, ShiftedClock, TestClock, Value,
};
use ferrobase_js::{Cron, CronRefusal, CronSpec, CronWaits, JobSettings, Jobs, LoadError, Pool, PoolError, PoolSettings};
use support::{CALL_MEMORY, HANG_GUARD, TestTimer, bundle};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "results": {
            "fields": {
                "name": { "type": "text", "required": true },
                "text": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs, cron, db } from 'ferrobase:server'\n";

/// The time of the clock at the start of each test: 2026-01-01T00:00:00Z, in ms.
const START_MS: i64 = 1_767_225_600_000;
const MINUTE: i64 = 60_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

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

/// A job that writes one row for each run, with its payload as text.
const TICK: &str = "jobs.define('tick', async ({ payload }) => {
    await db.create('notes/results', { name: 'tick', text: JSON.stringify(payload) })
})
";

/// The database of a test, which a stop of the server code does not end.
struct Disk {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    clock: TestClock,
}

/// The server code on a database: the pool, the job runner and the scheduler.
struct Stack {
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    cron: Arc<Cron>,
}

fn disk() -> Disk {
    let clock = TestClock::at(START_MS);
    let (dir, db) = database_on(Arc::new(clock.clone()));
    Disk { _dir: dir, db, clock }
}

/// A database of the schema whose clock is `clock`, in a private directory.
fn database_on(clock: Arc<dyn Clock>) -> (tempfile::TempDir, Arc<Database>) {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, clock, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    (dir, Arc::new(db))
}

/// The `text` of the rows of `notes/results`, sorted.
fn runs_of(db: &Database) -> Vec<String> {
    let collection = CollectionName::parse("notes/results").unwrap();
    let mut texts: Vec<String> = db
        .find_records(&Authority::Full, &collection, None, &[], None)
        .unwrap()
        .into_iter()
        .map(|row| match row.get("text") {
            Some(Value::Text(text)) => text.clone(),
            other => panic!("a result has no text: {other:?}"),
        })
        .collect();
    texts.sort();
    texts
}

fn pool_of(code: &str) -> Result<Arc<Pool>, PoolError> {
    Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings(), TestTimer::held())
}

impl Disk {
    /// Starts the server code on this database: the pool, then the job runner, then the scheduler.
    fn start(&self, code: &str) -> Stack {
        let pool = pool_of(code).unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        pool.attach(self.db.clone());
        let jobs = Jobs::start(pool.clone(), self.db.clone(), JobSettings::for_pool(&settings())).unwrap();
        let cron = Cron::start(pool.clone(), self.db.clone()).unwrap();
        Stack { pool, jobs, cron }
    }

    fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }

    /// The `text` of the rows of `notes/results`, sorted.
    fn runs(&self) -> Vec<String> {
        runs_of(&self.db)
    }

    /// The job keys in `_jobs`, sorted.
    fn job_keys(&self) -> Vec<String> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT key FROM _jobs WHERE key IS NOT NULL ORDER BY key")?;
                statement.query_map([], |row| row.get(0))?.collect()
            })
            .unwrap()
    }
}

impl Stack {
    /// Waits for the scheduler and then for the runner, with the hang guard as its failure path.
    async fn idle(&self) {
        if tokio::time::timeout(HANG_GUARD, self.cron.idle()).await.is_err() {
            panic!("the scheduler did not become idle in {HANG_GUARD:?}");
        }
        if tokio::time::timeout(HANG_GUARD, self.jobs.idle()).await.is_err() {
            panic!("the job runner did not become idle in {HANG_GUARD:?}");
        }
    }

    async fn planned(&self) -> Vec<(String, i64)> {
        let mut planned = self.cron.planned_for_tests().await;
        planned.sort();
        planned
    }
}

/// G146: a held scheduler fires a due schedule at a move of the clock and never because time passed. The clock is set
/// one millisecond before the due minute, so the time itself passes it; `run_now` of another schedule then makes a full
/// pass of the scheduler.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_scheduler_fires_only_at_a_move_of_the_clock() {
    let clock = ShiftedClock::new();
    clock.set(START_MS - 1);
    let (_dir, db) = database_on(Arc::new(clock.clone()));
    let code = format!(
        "{TICK}cron.schedule('minute', '* * * * *', 'tick', {{ payload: 'minute' }})
cron.schedule('yearly', '0 0 1 7 *', 'tick', {{ payload: 'yearly' }})
"
    );
    let pool = pool_of(&code).unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    pool.attach(db.clone());
    let jobs = Jobs::start(pool.clone(), db.clone(), JobSettings::for_pool(&settings())).unwrap();
    let source = pool.clone();
    let cron = Cron::start_with_source(Arc::new(move || source.clone()), db.clone(), CronWaits::Held(clock.clone())).unwrap();
    let stack = Stack { pool, jobs, cron };
    while clock.now_ms() <= START_MS {
        tokio::task::yield_now().await;
    }
    let run = tokio::time::timeout(HANG_GUARD, stack.cron.run_now("notes", "yearly")).await.expect("run_now ends");
    assert!(run.is_ok(), "{run:?}");
    stack.idle().await;
    assert_eq!(runs_of(&db), [r#""yearly""#], "the due minute did not fire by time");
    assert_eq!(stack.planned().await[0], ("minute".to_string(), START_MS), "it is still planned");
    clock.advance(1);
    stack.idle().await;
    assert_eq!(runs_of(&db), [r#""minute""#, r#""yearly""#], "the move fires it");
}

/// The retry of a failed fire is not a fire by time: a held scheduler tries again after its second with no move of the
/// clock, so `idle` ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_scheduler_tries_a_failed_fire_again_without_a_move() {
    let clock = ShiftedClock::new();
    clock.set(START_MS - 1);
    let (_dir, db) = database_on(Arc::new(clock.clone()));
    let code = format!("{TICK}cron.schedule('minute', '* * * * *', 'tick', {{ payload: 'minute' }})\n");
    let pool = pool_of(&code).unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    pool.attach(db.clone());
    let jobs = Jobs::start(pool.clone(), db.clone(), JobSettings::for_pool(&settings())).unwrap();
    let source = pool.clone();
    let cron = Cron::start_with_source(Arc::new(move || source.clone()), db.clone(), CronWaits::Held(clock.clone())).unwrap();
    let stack = Stack { pool, jobs, cron };
    stack.idle().await;
    db.with_writer(|conn| conn.execute_batch("ALTER TABLE _cron RENAME TO _cron_away")).unwrap().unwrap();
    clock.advance(1);
    tokio::time::timeout(HANG_GUARD, stack.cron.failed_for_tests(1)).await.expect("the first failure");
    db.with_writer(|conn| conn.execute_batch("ALTER TABLE _cron_away RENAME TO _cron")).unwrap().unwrap();
    stack.idle().await;
    assert_eq!(runs_of(&db), [r#""minute""#], "the retry enqueued the run");
}

/// `run_now` enqueues one run of the schedule and leaves its next run; a name that the package does not have is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_now_fires_one_schedule_and_keeps_its_next_run() {
    let disk = disk();
    let code = format!("{TICK}cron.schedule('five', '*/5 * * * *', 'tick', {{ payload: 1 }})\n");
    let stack = disk.start(&code);
    stack.idle().await;
    for runs in 1..=2 {
        disk.advance(Duration::from_millis(1));
        let run = tokio::time::timeout(HANG_GUARD, stack.cron.run_now("notes", "five")).await.expect("run_now ends");
        assert!(run.is_ok(), "{run:?}");
        stack.idle().await;
        assert_eq!(disk.runs().len(), runs);
    }
    assert_eq!(stack.planned().await, [("five".to_string(), START_MS + 5 * MINUTE)]);
    for (package, name) in [("notes", "six"), ("other", "five"), ("Not A Name", "five")] {
        let run = tokio::time::timeout(HANG_GUARD, stack.cron.run_now(package, name)).await.expect("run_now ends");
        assert!(matches!(run, Err(CronRefusal::UnknownSchedule)), "{package}/{name}: {run:?}");
    }
    assert_eq!(disk.runs().len(), 2);
    disk.advance(Duration::from_secs(5 * 60));
    stack.idle().await;
    assert_eq!(disk.runs().len(), 3, "the planned run fires as before");
}

/// A waiting job with the key of a run keeps the run from adding a job, and `run_now` says so. The twin: a run of the
/// next millisecond has another key and adds its job.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_now_refuses_a_run_that_adds_no_job() {
    let disk = disk();
    let code = format!("{TICK}cron.schedule('five', '*/5 * * * *', 'tick', {{ payload: 1 }})\n");
    let stack = disk.start(&code);
    stack.idle().await;
    let waiting = NewJob {
        package: "notes".into(),
        name: "tick".into(),
        payload: "1".into(),
        key: Some(format!("cron:five:{START_MS}")),
        delay_ms: 3_600_000,
    };
    disk.db.enqueue_job(&Origin::new("app".into(), None), waiting, None).unwrap();
    let run = tokio::time::timeout(HANG_GUARD, stack.cron.run_now("notes", "five")).await.expect("run_now ends");
    assert!(matches!(run, Err(CronRefusal::AlreadyQueued)), "{run:?}");
    disk.advance(Duration::from_millis(1));
    let run = tokio::time::timeout(HANG_GUARD, stack.cron.run_now("notes", "five")).await.expect("run_now ends");
    assert!(run.is_ok(), "{run:?}");
    stack.idle().await;
    assert_eq!(disk.runs().len(), 1);
}

/// Milliseconds since the epoch of a UTC time. Its own civil arithmetic, checked against one known constant.
fn at(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    ((days * 24 + hour) * 60 + minute) * 60_000
}

#[test]
fn the_test_clock_helper_matches_a_known_time() {
    assert_eq!(at(2026, 1, 1, 0, 0), 1_767_225_600_000);
    assert_eq!(at(1970, 1, 1, 0, 0), 0);
    assert_eq!(at(2028, 2, 29, 12, 30), 1_835_440_200_000);
}

#[test]
fn the_parser_takes_the_five_field_forms_and_refuses_each_bad_form() {
    let good = [
        "* * * * *",
        "0 0 * * *",
        "*/15 * * * *",
        "0 3 * * *",
        "0 0 1 * *",
        "0 9 * * 1-5",
        "59 23 31 12 7",
        "0 0 29 2 *",
        "0,15,30,45 * * * *",
        "0-30/10 * * * *",
        "*/5 */2 * * *",
        "0 0 * jan *",
        "0 0 * JAN-MAR *",
        "0 0 * * sun",
        "0 0 * * Mon-Fri",
        "0 0 1,15 * *",
        "5 4 * * sun",
        "0 0 * * 0",
        "0 0 * * 7",
        "0 0 * * 5-7",
        "0 12 1-7 * 1",
        "0 0 */2 * *",
        "1-5,10-15/2 * * * *",
        "  0   0 * * *  ",
        "0 0 1 1 *",
        "0 0 * 1-12 *",
        "0 0 * jan,mar,dec *",
        "30 4 1,15 * 5",
        "*/59 * * * *",
        "0 0 * * fri-sun",
    ];
    let bad = [
        "",
        "   ",
        "* * * *",
        "* * * * * *",
        "60 * * * *",
        "* 24 * * *",
        "* * 0 * *",
        "* * 32 * *",
        "* * * 0 *",
        "* * * 13 *",
        "* * * * 8",
        "*/0 * * * *",
        "5-1 * * * *",
        "a * * * *",
        "* * * foo *",
        "1-2-3 * * * *",
        "*/ * * * *",
        ", * * * *",
        "1,,2 * * * *",
        "-1 * * * *",
        "5/10 * * * *",
        "@daily",
        "*/-1 * * * *",
        "1- * * * *",
        "* * * * mon-",
        "0 0 * * sunday",
        "0 0 * jan2 *",
        "+5 * * * *",
        "*/+5 * * * *",
    ];
    assert_eq!(good.len(), 30);
    assert!(bad.len() >= 20, "{} bad forms", bad.len());
    let bad = bad.iter();
    for text in good {
        assert!(CronSpec::parse(text).is_ok(), "`{text}` must parse: {:?}", CronSpec::parse(text));
    }
    for text in bad {
        let error = CronSpec::parse(text).expect_err(text);
        assert!(!error.0.is_empty(), "`{text}` has a message");
    }
    // The message names the field and the text.
    let message = CronSpec::parse("0 25 * * *").unwrap_err().0;
    assert!(message.contains("hour") && message.contains("25"), "{message}");
    let message = CronSpec::parse("* * * *").unwrap_err().0;
    assert!(message.contains("5 fields") && message.contains('4'), "{message}");
}

#[test]
fn next_after_gives_the_next_minute_of_each_form() {
    // (spec, after, next)
    let table: Vec<(&str, i64, i64)> = vec![
        ("*/15 * * * *", at(2026, 1, 1, 0, 0), at(2026, 1, 1, 0, 15)),
        ("*/15 * * * *", at(2026, 1, 1, 0, 14) + 59_999, at(2026, 1, 1, 0, 15)),
        ("*/15 * * * *", at(2026, 1, 1, 0, 15), at(2026, 1, 1, 0, 30)),
        ("*/15 * * * *", at(2026, 1, 1, 0, 50), at(2026, 1, 1, 1, 0)),
        ("0 3 * * *", at(2026, 1, 1, 3, 0), at(2026, 1, 2, 3, 0)),
        ("0 3 * * *", at(2026, 1, 1, 2, 59), at(2026, 1, 1, 3, 0)),
        ("0 0 1 * *", at(2026, 1, 1, 0, 0), at(2026, 2, 1, 0, 0)),
        ("0 0 1 * *", at(2026, 12, 15, 8, 0), at(2027, 1, 1, 0, 0)),
        // 2026-01-01 is a Thursday; 2026-01-02 a Friday.
        ("0 9 * * 1-5", at(2026, 1, 2, 9, 0), at(2026, 1, 5, 9, 0)),
        ("0 9 * * 1-5", at(2026, 1, 2, 9, 1), at(2026, 1, 5, 9, 0)),
        ("0 0 29 2 *", at(2026, 1, 1, 0, 0), at(2028, 2, 29, 0, 0)),
        ("0 0 29 2 *", at(2028, 2, 29, 0, 0), at(2032, 2, 29, 0, 0)),
        // Both day fields are not `*`: a day matches either.
        ("0 0 15 * 5", at(2026, 1, 1, 0, 0), at(2026, 1, 2, 0, 0)),
        ("0 0 15 * 5", at(2026, 1, 9, 0, 0), at(2026, 1, 15, 0, 0)),
        ("0 0 15 * 5", at(2026, 1, 15, 0, 0), at(2026, 1, 16, 0, 0)),
        // A day field that starts with `*` makes the day fields both required.
        ("0 0 */2 * 1", at(2026, 1, 1, 0, 0), at(2026, 1, 5, 0, 0)),
        ("0 0 * * 1", at(2026, 1, 1, 0, 0), at(2026, 1, 5, 0, 0)),
        // The last minute of a year.
        ("* * * * *", at(2026, 12, 31, 23, 58), at(2026, 12, 31, 23, 59)),
        ("* * * * *", at(2026, 12, 31, 23, 59), at(2027, 1, 1, 0, 0)),
        ("59 23 31 12 *", at(2026, 12, 31, 23, 59), at(2027, 12, 31, 23, 59)),
        // 0 and 7 are Sunday; 2026-01-04 is a Sunday.
        ("0 0 * * 0", at(2026, 1, 1, 0, 0), at(2026, 1, 4, 0, 0)),
        ("0 0 * * 7", at(2026, 1, 1, 0, 0), at(2026, 1, 4, 0, 0)),
        ("0 0 * * sun", at(2026, 1, 1, 0, 0), at(2026, 1, 4, 0, 0)),
        ("0 0 * * fri-sun", at(2026, 1, 1, 0, 0), at(2026, 1, 2, 0, 0)),
        ("0 0 * * fri-sun", at(2026, 1, 4, 0, 0), at(2026, 1, 9, 0, 0)),
        // Names of months, lists and steps.
        ("30 4 * jun,jul *", at(2026, 1, 1, 0, 0), at(2026, 6, 1, 4, 30)),
        ("0-30/10 * * * *", at(2026, 1, 1, 0, 30), at(2026, 1, 1, 1, 0)),
        ("1,5 * * * *", at(2026, 1, 1, 0, 1), at(2026, 1, 1, 0, 5)),
        // The year 2100 is not a leap year.
        ("0 0 29 2 *", at(2096, 3, 1, 0, 0), at(2104, 2, 29, 0, 0)),
    ];
    assert!(table.len() >= 25);
    for (text, after, expected) in table {
        let spec = CronSpec::parse(text).unwrap_or_else(|error| panic!("`{text}`: {error}"));
        let got = spec.next_after(after);
        assert_eq!(got, Some(expected), "`{text}` after {after}");
    }
}

#[test]
fn a_leap_day_is_found_across_the_gap_of_a_skipped_leap_year() {
    // 2100 is not a leap year: the gap after 2096 is 8 years.
    let spec = CronSpec::parse("0 0 29 2 *").unwrap();
    for (year, month) in [(2096, 3), (2097, 6), (2100, 1), (2103, 12)] {
        assert_eq!(spec.next_after(at(year, month, 1, 0, 0)), Some(at(2104, 2, 29, 0, 0)), "after {year}-{month}");
    }
    // A leap day that is also a given day of the week: it is found too, and it falls on that day (2028-02-29 is a Tuesday).
    let spec = CronSpec::parse("0 0 29 2 */2").unwrap();
    assert_eq!(spec.next_after(at(2026, 1, 1, 0, 0)), Some(at(2028, 2, 29, 0, 0)));
}

#[test]
fn a_schedule_that_never_matches_gives_none() {
    for text in ["0 0 30 2 *", "0 0 31 4 *", "0 0 31 6,9,11 *", "* * 31 feb *"] {
        let spec = CronSpec::parse(text).unwrap_or_else(|error| panic!("`{text}`: {error}"));
        assert_eq!(spec.next_after(at(2026, 1, 1, 0, 0)), None, "`{text}`");
        assert_eq!(spec.next_after(at(2026, 7, 9, 3, 3)), None, "`{text}`");
    }
    // The twin: a schedule of the same form that can match does match.
    let spec = CronSpec::parse("0 0 28 2 *").unwrap();
    assert_eq!(spec.next_after(at(2026, 1, 1, 0, 0)), Some(at(2026, 2, 28, 0, 0)));
}

/// K4.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schedule_enqueues_its_job_at_each_due_minute() {
    let disk = disk();
    let code = format!("{TICK}cron.schedule('five', '*/5 * * * *', 'tick', {{ payload: {{ n: 7 }} }})\n");
    let stack = disk.start(&code);
    stack.idle().await;
    assert!(disk.runs().is_empty(), "nothing is due at the start");
    assert_eq!(stack.planned().await, [("five".to_string(), START_MS + 5 * MINUTE)]);
    disk.advance(Duration::from_secs(5 * 60));
    stack.idle().await;
    assert_eq!(disk.runs(), [r#"{"n":7}"#]);
    disk.advance(Duration::from_secs(5 * 60));
    stack.idle().await;
    assert_eq!(disk.runs(), [r#"{"n":7}"#, r#"{"n":7}"#]);
    assert_eq!(stack.planned().await, [("five".to_string(), START_MS + 15 * MINUTE)]);
    // The keys of the runs are the due times; the runner deleted the rows of the runs that ended.
    assert!(disk.job_keys().is_empty(), "{:?}", disk.job_keys());
}

/// K5.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_missed_during_a_stop_runs_once_at_the_start() {
    let disk = disk();
    let code = format!("{TICK}cron.schedule('five', '*/5 * * * *', 'tick')\n");
    let stack = disk.start(&code);
    disk.advance(Duration::from_secs(5 * 60));
    stack.idle().await;
    assert_eq!(disk.runs().len(), 1);
    // A stop of the server code: the pool, the runner and the scheduler end; the database stays.
    drop(stack);
    disk.advance(Duration::from_secs((3 * 60 - 5) * 60));
    let stack = disk.start(&code);
    stack.idle().await;
    assert_eq!(disk.runs().len(), 2, "one run for the 35 missed minutes, not one for each");
    assert_eq!(stack.planned().await, [("five".to_string(), START_MS + 185 * MINUTE)], "the next run is planned from now: 03:05");
    // The twin: a minute that passes after the start runs as before.
    disk.advance(Duration::from_secs(5 * 60));
    stack.idle().await;
    assert_eq!(disk.runs().len(), 3);
}

/// K6.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swap_that_changes_a_spec_plans_from_now_and_a_dropped_schedule_is_deleted() {
    let disk = disk();
    let before = format!(
        "{TICK}cron.schedule('five', '*/5 * * * *', 'tick')\ncron.schedule('gone', '0 * * * *', 'tick')\ncron.schedule('steady', '30 * * * *', 'tick')\n"
    );
    let stack = disk.start(&before);
    stack.idle().await;
    let five = START_MS + 5 * MINUTE;
    let hour = START_MS + 60 * MINUTE;
    let steady = START_MS + 30 * MINUTE;
    assert_eq!(stack.planned().await, [("five".to_string(), five), ("gone".to_string(), hour), ("steady".to_string(), steady)]);
    disk.advance(Duration::from_secs(2 * 60));
    stack.idle().await;
    assert!(disk.runs().is_empty());
    let after = format!(
        "{TICK}cron.schedule('five', '*/10 * * * *', 'tick')\ncron.schedule('steady', '30 * * * *', 'tick')\ncron.schedule('fresh', '* * * * *', 'tick')\n"
    );
    stack.pool.swap(bundle(&format!("{PRELUDE}{after}"))).unwrap();
    stack.idle().await;
    assert_eq!(
        stack.planned().await,
        [("five".to_string(), START_MS + 10 * MINUTE), ("fresh".to_string(), START_MS + 3 * MINUTE), ("steady".to_string(), steady),],
        "a changed spec is planned from now, a new name too, an unchanged schedule keeps its time, `gone` is deleted"
    );
    let rows: Vec<String> = disk.db.cron_rows("notes").unwrap().into_iter().map(|row| row.name).collect();
    assert_eq!(rows, ["five", "fresh", "steady"]);
    // The swapped schedule runs: the minute of `fresh` is due after one more minute.
    disk.advance(Duration::from_secs(60));
    stack.idle().await;
    assert_eq!(disk.runs().len(), 1);
}

/// The `LoadError::Registration` of a bundle that the pool refuses: its message and its position.
fn refused(code: &str) -> (String, String) {
    match pool_of(code) {
        Err(PoolError::Load(LoadError::Registration { message, position, .. })) => (message, position),
        Err(other) => panic!("expected a registration error, got {other}"),
        Ok(_) => panic!("the pool started with a bundle that must be refused"),
    }
}

/// K7.
#[test]
fn a_bundle_with_a_bad_spec_an_unknown_job_or_a_name_twice_is_refused_with_the_position() {
    let (message, position) = refused("jobs.define('tick', () => {})\ncron.schedule('a', '61 * * * *', 'tick')\n");
    assert!(message.contains("minute") && message.contains("61") && message.contains("`a`"), "{message}");
    assert!(position.starts_with("server/notes.js:3:"), "{position}");

    let (message, position) = refused("jobs.define('tick', () => {})\ncron.schedule('a', '* * * *', 'tick')\n");
    assert!(message.contains("5 fields"), "{message}");
    assert!(position.starts_with("server/notes.js:3:"), "{position}");

    let (message, position) = refused("jobs.define('tick', () => {})\ncron.schedule('a', '* * * * *', 'nope')\n");
    assert!(message.contains("`nope`") && message.contains("jobs.define"), "{message}");
    assert!(position.starts_with("server/notes.js:3:"), "{position}");

    let (message, position) =
        refused("jobs.define('tick', () => {})\ncron.schedule('a', '* * * * *', 'tick')\ncron.schedule('a', '0 * * * *', 'tick')\n");
    assert!(message.contains("`a`") && message.contains("twice"), "{message}");
    assert!(position.starts_with("server/notes.js:4:"), "{position}");

    let (message, _) = refused("jobs.define('tick', () => {})\ncron.schedule('Bad Name', '* * * * *', 'tick')\n");
    assert!(message.contains("not valid") && message.contains("Bad Name"), "{message}");

    let (message, position) = refused(&format!(
        "jobs.define('tick', () => {{}})\ncron.schedule('a', '* * * * *', 'tick', {{ payload: '{}' }})\n",
        "x".repeat(300_000)
    ));
    assert!(message.contains("payload") && message.contains("262144"), "{message}");
    assert!(position.starts_with("server/notes.js:3:"), "{position}");

    // A payload that is not JSON stops the load where the call is.
    match pool_of("jobs.define('tick', () => {})\ncron.schedule('a', '* * * * *', 'tick', { payload: 1n })\n") {
        Err(PoolError::Load(error)) => assert!(error.to_string().contains("JSON"), "{error}"),
        Err(other) => panic!("expected a load error, got {other}"),
        Ok(_) => panic!("the pool started with a payload that is not JSON"),
    }
    let cycle =
        "const loop = {}\nloop.self = loop\njobs.define('tick', () => {})\ncron.schedule('a', '* * * * *', 'tick', { payload: loop })\n";
    assert!(matches!(pool_of(cycle), Err(PoolError::Load(_))));

    // The twin: a schedule before its job's definition, and a payload at the limit, load.
    let pool = pool_of("cron.schedule('a', '* * * * *', 'tick', { payload: { t: 'x' } })\njobs.define('tick', () => {})\n").unwrap();
    let registrations = pool.registrations();
    assert_eq!(registrations.cron.len(), 1);
    let entry = registrations.cron_of(&PackageName::parse("notes").unwrap(), "a").unwrap();
    assert_eq!((entry.job.as_str(), entry.spec_text.as_str(), entry.payload.as_str()), ("tick", "* * * * *", r#"{"t":"x"}"#));
    assert!(pool_of("jobs.define('tick', () => {})\ncron.schedule('a', '* * * * *', 'tick')\n").is_ok());
    let at_limit =
        format!("jobs.define('tick', () => {{}})\ncron.schedule('a', '* * * * *', 'tick', {{ payload: '{}' }})\n", "x".repeat(262_144 - 2));
    assert!(pool_of(&at_limit).is_ok());
}

/// G115: `cron.schedule` reads its payload in one pass, so a getter runs once. A cycle with two paths back to itself stops
/// the load at once, with the message of a payload that is not JSON.
#[test]
fn a_schedule_reads_its_payload_once() {
    let code = "let reads = 0\njobs.define('tick', () => {})\ncron.schedule('a', '* * * * *', 'tick', { payload: { get a() { reads += 1; return reads } } })\n";
    let pool = match pool_of(code) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let registrations = pool.registrations();
    let entry = registrations.cron_of(&PackageName::parse("notes").unwrap(), "a").unwrap();
    assert_eq!(entry.payload.as_str(), r#"{"a":1}"#);
    let wide = "const wide = {}\nwide.x = wide\nwide.y = wide\njobs.define('tick', () => {})\ncron.schedule('a', '* * * * *', 'tick', { payload: wide })\n";
    match pool_of(wide) {
        Err(PoolError::Load(error)) => assert!(error.to_string().contains("cron.schedule: the payload must be JSON"), "{error}"),
        Err(other) => panic!("expected a load error, got {other}"),
        Ok(_) => panic!("the pool started with a cyclic payload"),
    }
}

/// K7b.
#[test]
fn two_loads_with_another_schedule_name_differ() {
    let code = format!("{PRELUDE}jobs.define('tick', () => {{}})\ncron.schedule('n' + crypto.randomUUID(), '* * * * *', 'tick')\n");
    match Pool::start(bundle(&code), Arc::new(schema()), support::pool_settings(2)) {
        Err(PoolError::Load(LoadError::RegistrationDiffers)) => {}
        Err(other) => panic!("expected registration_differs, got {other}"),
        Ok(_) => panic!("the pool started with two different tables"),
    }
    // The spec and the payload are compared too.
    for call in [
        "cron.schedule('a', String(crypto.getRandomValues(new Uint8Array(1))[0] % 60) + ' * * * *', 'tick')",
        "cron.schedule('a', '* * * * *', 'tick', { payload: crypto.randomUUID() })",
    ] {
        let code = format!("{PRELUDE}jobs.define('tick', () => {{}})\n{call}\n");
        let result = Pool::start(bundle(&code), Arc::new(schema()), support::pool_settings(8));
        assert!(matches!(result, Err(PoolError::Load(LoadError::RegistrationDiffers))), "{call}");
    }
}

/// K8.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_schedule_after_the_load_throws_unavailable_here() {
    let disk = disk();
    let stack = disk.start(
        "jobs.define('late', () => {
    try { cron.schedule('x', '* * * * *', 'late'); return 'worked' } catch (error) { return error.code }
})\n",
    );
    let result = tokio::time::timeout(HANG_GUARD, stack.pool.run_for_tests("late", "{}")).await.unwrap().unwrap();
    assert_eq!(result, "\"unavailable_here\"");
    stack.idle().await;
    assert!(disk.db.cron_rows("notes").unwrap().is_empty());
}

/// The arguments of `cron.schedule` reach Rust as the app wrote them, whatever `toJSON` the app set.
#[test]
fn a_tojson_of_the_app_cannot_change_a_schedule() {
    let code = "const poison = () => 'poison'
Object.prototype.toJSON = poison
Array.prototype.toJSON = poison
String.prototype.toJSON = poison
Number.prototype.toJSON = poison
Boolean.prototype.toJSON = poison
jobs.define('tick', () => {})
cron.schedule('nightly', '0 3 * * 1-5', 'tick', { payload: { a: [1, 2, { b: true }], s: 'text', n: null } })
";
    let pool = pool_of(code).unwrap();
    let registrations = pool.registrations();
    let entry = registrations.cron_of(&PackageName::parse("notes").unwrap(), "nightly").unwrap();
    assert_eq!(entry.name, "nightly");
    assert_eq!(entry.spec_text, "0 3 * * 1-5");
    assert_eq!(entry.job, "tick");
    assert_eq!(entry.payload, r#"{"a":[1,2,{"b":true}],"s":"text","n":null}"#);
    // A value that is not plain JSON (a `Date`) is refused, as `jobs.enqueue` refuses it: no `toJSON` of the app decides.
    let dated = "jobs.define('tick', () => {})\ncron.schedule('d', '* * * * *', 'tick', { payload: new Date(0) })\n";
    assert!(matches!(pool_of(dated), Err(PoolError::Load(_))));
}

/// A property that the app put on `Object.prototype` is not an option of `cron.schedule`; an accessor is refused.
#[test]
fn an_inherited_or_accessor_payload_is_not_a_schedule_option() {
    let code = "Object.prototype.payload = { inherited: true }
jobs.define('tick', () => {})
cron.schedule('plain', '* * * * *', 'tick')
cron.schedule('empty', '* * * * *', 'tick', {})
cron.schedule('own', '* * * * *', 'tick', { payload: { own: 1 } })
";
    let registrations = pool_of(code).unwrap().registrations();
    let notes = PackageName::parse("notes").unwrap();
    assert_eq!(registrations.cron_of(&notes, "plain").unwrap().payload, "null");
    assert_eq!(registrations.cron_of(&notes, "empty").unwrap().payload, "null");
    assert_eq!(registrations.cron_of(&notes, "own").unwrap().payload, r#"{"own":1}"#);
    let getter = "jobs.define('tick', () => {})\ncron.schedule('g', '* * * * *', 'tick', { get payload() { return 1 } })\n";
    assert!(matches!(pool_of(getter), Err(PoolError::Load(_))));
}

/// A row that the table holds as "no next run" is planned again at each start, so a restart picks it up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schedule_held_with_no_next_run_is_planned_again_at_the_next_start() {
    let disk = disk();
    let code = format!("{TICK}cron.schedule('leap', '0 0 29 2 *', 'tick')\n");
    let stack = disk.start(&code);
    assert_eq!(stack.planned().await, [("leap".to_string(), at(2028, 2, 29, 0, 0))]);
    drop(stack);
    // What a start with a shorter search window left in the table: the same schedule, held as never.
    disk.db.with_writer(|conn| conn.execute("UPDATE _cron SET next_at = ?1 WHERE name = 'leap'", [i64::MAX])).unwrap().unwrap();
    let stack = disk.start(&code);
    assert_eq!(stack.planned().await, [("leap".to_string(), at(2028, 2, 29, 0, 0))]);
}

/// A failed write is tried again after one second of the database clock, and not before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_fire_is_tried_again_after_a_second_on_the_clock() {
    let disk = disk();
    let code = format!("{TICK}cron.schedule('five', '*/5 * * * *', 'tick')\n");
    let stack = disk.start(&code);
    stack.idle().await;
    let due = START_MS + 5 * MINUTE;
    // The writer cannot write the table: the fire fails.
    disk.db.with_writer(|conn| conn.execute_batch("ALTER TABLE _cron RENAME TO _cron_away")).unwrap().unwrap();
    disk.advance(Duration::from_secs(5 * 60));
    tokio::time::timeout(HANG_GUARD, stack.cron.failed_for_tests(1)).await.expect("the first failure");
    assert_eq!(disk.runs().len(), 0);
    // The table is back with the row as it was; nothing but the clock can make the scheduler try again.
    disk.db.with_writer(|conn| conn.execute_batch("ALTER TABLE _cron_away RENAME TO _cron")).unwrap().unwrap();
    assert_eq!(disk.db.cron_rows("notes").unwrap()[0].next_at, due);
    assert_eq!(disk.runs().len(), 0, "no retry before the second has passed");
    disk.advance(Duration::from_secs(1));
    stack.idle().await;
    assert_eq!(disk.runs().len(), 1, "the retry enqueued the run");
    assert_eq!(stack.cron.failures_for_tests(), 1);
}

/// Plan 9-1, Task 2 (ruling 14): in read-only mode the scheduler fires nothing: a schedule that comes due waits, with no
/// failure and no job row, and fires once after the leave. Mutation: no wait of the scheduler in the mode → it never
/// waits (the hang guard), and its refused fire counts no failure but plans no fire either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_schedule_due_in_read_only_mode_fires_after_the_leave() {
    let disk = disk();
    let code = format!("{TICK}cron.schedule('five', '*/5 * * * *', 'tick')\n");
    let stack = disk.start(&code);
    stack.idle().await;
    tokio::time::timeout(HANG_GUARD, disk.db.enter_read_only()).await.expect("the enter ends").unwrap();
    disk.advance(Duration::from_secs(5 * 60));
    tokio::time::timeout(HANG_GUARD, stack.cron.read_only_waits_for_tests(1)).await.expect("the scheduler waits for the mode");
    let jobs: i64 = disk.db.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _jobs", [], |row| row.get(0))).unwrap();
    assert_eq!(jobs, 0, "no fire in the mode");
    assert_eq!(stack.planned().await, [("five".to_string(), START_MS + 5 * MINUTE)], "the due run is still planned");
    assert_eq!(stack.cron.failures_for_tests(), 0, "the mode is no failure");
    disk.db.leave_read_only();
    stack.idle().await;
    assert_eq!(disk.runs().len(), 1, "the due run fires after the leave");
}
