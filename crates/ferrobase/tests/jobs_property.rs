//! The property test of the jobs (docs/specs/2026-12-06-js-runtime-3-design.md, section 16.4, last row; plan 2, Task 10): a
//! random script of enqueues, failures, stops and clock moves against the real sync server and the job runner, with the
//! server code of `tests/fixtures/faults/packages/notes/server/index.ts`.
//!
//! The alphabet of a script (1 to 40 steps):
//! - `Enqueue { key, delay, rejected }`: a client write of a note whose `before` hook enqueues the job `counted` (with the
//!   key `k0` to `k2`, or none; delayed by 0 to 120 s) and keeps the id that the enqueue returned in the note. When
//!   `rejected` is set, a later hook rejects the write: the enqueue is rolled back with it.
//! - `FailNext(n)`: the next `n` runs of any job throw (a counter row, which the job reads and counts down).
//! - `Hold`: each run that starts from now waits at a gate until the next `Stop`.
//! - `Stop`: an orderly stop of the server and a start of the same data directory (`Built::restart`).
//! - `Advance(ms)`: moves the clock of the jobs.
//!
//! After the script: the gate opens, and the clock moves by 2 hours, 6 times, with `idle()` after each.
//!
//! Each run marks `run:<job id>:<attempt>` in its first line, before anything can replay or fail, so the runs are counted
//! from the marks of the pool (read before each stop and at the end). The properties:
//! 1. Each job that an enqueue of a committed write returned has ended: its row is gone and a run ended well (a `done` row
//!    of the job), or its row is `failed` (or `replaced` by its twin, which is a job of its own).
//! 2. No job of a rejected write has a run: each run is of a job that a stored note names.
//! 3. No job has more runs than its attempt limit (5).
//! 4. The attempts of a job grow with no repeat (a gap is allowed: a stop can cut a run before its first line, and its claim
//!    counted it).
//! 5. No `after` row (g88) stays `waiting` or `running` at the end: each after run of a note write ended done or `failed`.
//!
//! The test counts, over all cases, the jobs that ended done and the jobs that ended `failed`, and asserts that each count
//! is above 0.
//!
//! Mutations (each applied one time by hand, seen to fail, and reverted; the results are in the commit message): (a) the
//! recovery after a stop does not count the cut run (it takes the cut run's attempt back) → property 4 (a repeat of an
//! attempt; the generator makes a stop while a run waits at a gate by `Hold`); (b) an enqueue in a hook commits its row at
//! once (`COMMIT; BEGIN IMMEDIATE` after the insert in `tx.rs`), so a rolled-back write keeps its job → the run of the
//! rolled-back job breaks the writer of the same case, and the case ends at the hang guard of `idle()`; (c) the after
//! runner does not store the end of a run (it skips `end_job` for the kind `after`) → property 5 (`after rows that did not
//! end: [(…, "running")]`, minimal input: one `Enqueue` with no key, no delay, not rejected).
//!
//! The tally also counts the after rows that the stops failed (`failed` with `server_stopped…`: a stop cut each of their
//! attempts). It shows that the stops reach the after runner. It is printed, not asserted: the after hook of a note returns
//! at once, so a stop cuts an after run only when it meets one in flight, which the timing of the machine decides.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. The limits of the pool are held; the jobs have
//! a `TestClock`. The runner is awaited with `Jobs::idle()`. The generator runs from a fixed seed: the same 64 cases each time.
use crate::server_code;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;
use std::time::Duration;

use ferrobase_data::{Authority, CollectionName, Value};
use ferrobase_js::{Bundle, JobSettings, PoolSettings};
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
use serde_json::json;
use server_code::{Built, start_built_with};

/// The cases of the test.
const CASES: u32 = 64;

/// The attempt limit of a job (`JobSettings::attempts`).
const LIMIT: usize = 5;

fn jobs_limit() -> u32 {
    u32::try_from(LIMIT).unwrap()
}

/// The id of the counter row of `FailNext`, as `server/index.ts` has it.
const FAIL_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

static RUNTIME: LazyLock<tokio::runtime::Runtime> =
    LazyLock::new(|| tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap());

#[derive(Debug, Clone)]
enum Step {
    Enqueue { key: Option<u8>, delay_s: u32, rejected: bool },
    FailNext(u8),
    Hold,
    Stop,
    Advance(u32),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (proptest::option::of(0..3_u8), 0..120_u32, proptest::bool::weighted(0.2))
            .prop_map(|(key, delay_s, rejected)| Step::Enqueue { key, delay_s, rejected }),
        2 => prop_oneof![3 => 0..3_u8, 1 => 5..9_u8].prop_map(Step::FailNext),
        1 => Just(Step::Hold),
        2 => Just(Step::Stop),
        3 => (0..90_000_u32).prop_map(Step::Advance),
    ]
}

fn script() -> impl Strategy<Value = Vec<Step>> {
    proptest::collection::vec(step(), 1..=40)
}

fn settings() -> PoolSettings {
    PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() }
}

/// What a case observed, for the properties.
#[derive(Debug, Default)]
struct Observed {
    /// The `run:<job id>:<attempt>` marks, in the order of the runs, across the stops.
    runs: Vec<(String, u32)>,
    /// The job ids that the stored notes name.
    named: BTreeSet<String>,
    /// The job ids with a `done` row.
    done: BTreeSet<String>,
    /// The rows of `_jobs` of the kind `job` that are left: (id, state).
    rows: Vec<(String, String)>,
    /// The rows of `_jobs` of the kind `after` that are left `waiting` or `running`: (id, state).
    after_open: Vec<(String, String)>,
    /// The rows of `_jobs` of the kind `after` that the stops failed: `failed` with a `server_stopped` error.
    after_stopped: usize,
}

/// The runs that the pool marked so far.
fn runs_of(built: &Built) -> Vec<(String, u32)> {
    built
        .pool
        .requests_for_tests()
        .iter()
        .filter_map(|request| {
            let rest = request.strip_prefix("mark:run:")?;
            let (job, attempt) = rest.rsplit_once(':')?;
            Some((job.to_string(), attempt.parse().ok()?))
        })
        .collect()
}

fn rows_of(built: &Built, collection: &str) -> Vec<BTreeMap<String, Value>> {
    let collection = CollectionName::parse(collection).unwrap();
    built
        .server
        .database
        .find_records(&Authority::Full, &collection, None, &[], None)
        .unwrap()
        .into_iter()
        .map(|row| row.into_iter().collect())
        .collect()
}

fn text(row: &BTreeMap<String, Value>, field: &str) -> Option<String> {
    match row.get(field) {
        Some(Value::Text(text)) => Some(text.clone()),
        _ => None,
    }
}

async fn connect(built: &Built) -> Client {
    Client::connect(built.server.port, &test_id("alice")).await
}

/// One case: the script, then the end of the script, then what was seen.
async fn one_case(schema: &str, bundle: &Bundle, script: &[Step]) -> Observed {
    let pool = settings();
    let jobs = JobSettings::for_pool(&pool);
    assert_eq!(jobs.attempts as usize, LIMIT);
    let mut built = start_built_with(server_code::fixture_copy("faults"), schema, bundle.clone(), pool, jobs).await;
    let mut alice = Some(connect(&built).await);
    let mut seen = Observed::default();
    let (mut held, mut fail_row) = (false, false);
    for (index, step) in script.iter().enumerate() {
        match step {
            Step::Enqueue { key, delay_s, rejected } => {
                let title = format!(
                    "enqueue:{}:{delay_s}{}",
                    key.map_or("-".to_string(), |key| key.to_string()),
                    if *rejected { ":rejected" } else { "" }
                );
                let row = json!({ "id": test_id(&format!("p{index}")), "title": title });
                let ops = json!([{ "op": "insert", "collection": "notes/notes", "row": row }]);
                let client = alice.as_mut().expect("a client is connected");
                let answer = client.write(&format!("w{index}"), ops).await;
                assert_eq!(answer["ok"] == true, !rejected, "a rejected write is the one whose title says so: {answer}");
            }
            Step::FailNext(left) => {
                let op = if fail_row {
                    json!({ "op": "update", "collection": "notes/results", "id": FAIL_ID, "set": { "attempt": left } })
                } else {
                    json!({ "op": "insert", "collection": "notes/results", "row": { "id": FAIL_ID, "name": "fail-left", "attempt": left } })
                };
                built.server.write_full(json!([op])).unwrap();
                fail_row = true;
            }
            Step::Hold => {
                built.pool.set_flag_for_tests("hold", true);
                held = true;
            }
            Step::Stop => {
                seen.runs.extend(runs_of(&built));
                // The gate belongs to the pool that ends: its runs are cut at the stop.
                built.pool.set_flag_for_tests("hold", false);
                held = false;
                drop(alice.take());
                built = built.restart().await;
                alice = Some(connect(&built).await);
            }
            Step::Advance(ms) => built.clock.advance(Duration::from_millis(u64::from(*ms))),
        }
    }
    drop(alice);
    if held {
        built.pool.set_flag_for_tests("hold", false);
        built.pool.open_for_tests("hold");
    }
    for _ in 0..6 {
        built.clock.advance(Duration::from_secs(2 * 3600));
        tokio::time::timeout(HANG_GUARD, built.jobs.idle()).await.expect("the jobs did not become idle");
        tokio::time::timeout(HANG_GUARD, built.after.idle()).await.expect("the after runs did not become idle");
    }
    seen.runs.extend(runs_of(&built));
    seen.named = rows_of(&built, "notes/notes").iter().filter_map(|row| text(row, "job")).collect();
    seen.done = rows_of(&built, "notes/results")
        .iter()
        .filter(|row| text(row, "name").as_deref() == Some("done"))
        .filter_map(|row| text(row, "tag"))
        .collect();
    seen.rows = built
        .server
        .database
        .read_for_tests(|conn| {
            // Only the jobs: each note write also stores an `after` row (g88), and a stop can cut its run and count the
            // attempt, so a case with many stops can end an after row `failed`. The after runs are not the subject here.
            let mut statement = conn.prepare("SELECT id, state FROM _jobs WHERE kind = 'job' ORDER BY id")?;
            statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
        })
        .unwrap();
    seen.after_open = built
        .server
        .database
        .read_for_tests(|conn| {
            let mut statement =
                conn.prepare("SELECT id, state FROM _jobs WHERE kind = 'after' AND state IN ('waiting', 'running') ORDER BY id")?;
            statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
        })
        .unwrap();
    seen.after_stopped = built
        .server
        .database
        .read_for_tests(|conn| {
            conn.query_row(
                "SELECT count(*) FROM _jobs WHERE kind = 'after' AND state = 'failed' AND error LIKE 'server_stopped%'",
                [],
                |row| row.get(0),
            )
        })
        .unwrap();
    seen
}

/// The counts of jobs over all cases, and the after rows that the stops failed.
#[derive(Debug, Default)]
struct Tally {
    done: usize,
    failed: usize,
    after_stopped: usize,
}

fn check(seen: &Observed, tally: &mut Tally) -> Result<(), TestCaseError> {
    let states: BTreeMap<&str, &str> = seen.rows.iter().map(|(id, state)| (id.as_str(), state.as_str())).collect();
    // 1. Each job of a committed write has ended.
    for job in &seen.named {
        match states.get(job.as_str()) {
            None => {
                prop_assert!(seen.done.contains(job), "the job {job} has no row and no run that ended well: {seen:?}");
                tally.done += 1;
            }
            Some(&"failed") => tally.failed += 1,
            Some(&"replaced") => {}
            Some(state) => prop_assert!(false, "the job {job} has not ended: {state}: {seen:?}"),
        }
    }
    // 2. Each run is of a job that a stored note names: no job of a rejected write has a run, and no row stays.
    for (job, attempt) in &seen.runs {
        prop_assert!(seen.named.contains(job), "the job {job} (run {attempt}) is of no stored note: {seen:?}");
    }
    for job in seen.rows.iter().map(|(id, _)| id).chain(&seen.done) {
        prop_assert!(seen.named.contains(job), "the job {job} is of no stored note: {seen:?}");
    }
    // 3 and 4. The attempts of a job are 1, 2, 3, ... and there are at most 5.
    let mut attempts: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for (job, attempt) in &seen.runs {
        attempts.entry(job).or_default().push(*attempt);
    }
    for (job, runs) in &attempts {
        prop_assert!(runs.len() <= LIMIT, "the job {job} had {} runs: {runs:?}", runs.len());
        // A stop can cut a run before its first line: the claim counted it, and it left no mark. So a gap is allowed; a
        // repeat or a step back is not.
        prop_assert!(runs.windows(2).all(|pair| pair[0] < pair[1]), "the attempts of the job {job} do not grow: {runs:?}");
        prop_assert!(
            runs.iter().all(|attempt| (1..=jobs_limit()).contains(attempt)),
            "an attempt of the job {job} is out of 1..=5: {runs:?}"
        );
    }
    // 5. No `after` run is lost under the stops: after the end of the script each after row is done (gone) or `failed`.
    // The clock moves past each retry delay, and the after runner is idle, so no row stays `waiting` or `running`.
    prop_assert!(seen.after_open.is_empty(), "after rows that did not end: {:?}", seen.after_open);
    tally.after_stopped += seen.after_stopped;
    Ok(())
}

#[test]
fn jobs_of_random_scripts_end_once_each_and_never_beyond_their_limit() {
    let (schema, bundle) = RUNTIME.block_on(async {
        let app = server_code::fixture_copy("faults");
        (server_code::compiled_schema(app.path()).await, server_code::built_bundle(app.path()).await)
    });
    let config = Config { cases: CASES, failure_persistence: None, ..Config::default() };
    let mut runner = TestRunner::new_with_rng(config, TestRng::deterministic_rng(RngAlgorithm::ChaCha));
    let tally = std::sync::Mutex::new(Tally::default());
    let outcome = runner.run(&script(), |script| {
        let seen = RUNTIME.block_on(one_case(&schema, &bundle, &script));
        check(&seen, &mut tally.lock().unwrap())
    });
    if let Err(failure) = outcome {
        panic!("{failure}");
    }
    let tally = tally.into_inner().unwrap();
    println!("tally: {tally:?} over {CASES} cases");
    assert!(tally.done > 0 && tally.failed > 0, "the generator made no job of each end: {tally:?}");
}
