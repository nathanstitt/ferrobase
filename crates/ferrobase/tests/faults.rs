//! The fault tests of the JS runtime (docs/specs/2026-12-06-js-runtime-3-design.md, section 16.4; plan 2, Task 10): a
//! hook that never ends, a hook that fills its memory, a reject in the middle of a batch, a stop at each step of a
//! write, jobs that fail, loop or fill their memory, a pool swap with calls in flight, a native loop, and the end of a
//! thread while a job has a transaction open. The server code is `tests/fixtures/faults/packages/notes/server/index.ts`; each test
//! goes through the sync server with real client frames.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. The limits of the pool and of the hooks are
//! held by `LimitTimer`, which only the test moves; the jobs have a `TestClock`. A test ends on an event: a frame, a
//! gate, `Jobs::idle()` of the job runner or of the after runner, or a count of the pool. `HANG_GUARD` is a failure path only: a test whose
//! mutation (named in its comment) hangs ends there.
//!
//! The `__test` gates of server code: a gate of a hook on a write runtime is shut by `Pool::gate_hooks_for_tests`, and a
//! gate of a call on a shared thread (a job, an `after` run) is shut from the start, until `Pool::open_for_tests`.
use crate::server_code;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Authority, CollectionName, Value};
use ferrobase_js::{JobSettings, Pool, PoolCounts, PoolSettings};
use ferrobase_sync::test_support::{Client, HANG_GUARD, fresh_key, test_id};
use ferrobase_testlog::{Capturing, Event};
use serde_json::json;
use server_code::{Built, start_built};

use crate::native_rows;

const MIB: usize = 1024 * 1024;

/// The message of a write that a hook refused by a throw or by the limits (spec 14.2): fixed, with no detail.
const SERVER_ERROR: &str = "the server could not do this write";

/// The pool of a test: two write runtimes (one of them a server session, for the `after` hooks and the jobs), one shared
/// thread.
fn settings() -> PoolSettings {
    PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..PoolSettings::default() }
}

/// Runs `test` on a tokio runtime whose threads send their events to the capture that the test gets.
///
/// `run` keeps its own handle of the capture until the runtime is dropped: the capture holds the default of the test
/// thread (the `block_on` thread), so a test that drops its handle (`run(|_| …)`) would put that thread back on the
/// global default while the threads of the runtime keep the capture. A span made under one default and closed under
/// the other is released through a registry that does not know it ("no such span exists", fix I). The runtime is
/// dropped first, as in `text_log.rs`; its pending tasks are dropped on its own threads, which keep the capture.
fn run<Fut: Future<Output = ()>>(test: impl FnOnce(Arc<Capturing>) -> Fut) {
    let events = Arc::new(Capturing::start());
    let dispatch = events.dispatch().clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // The guard lives as long as the thread: each thread of the runtime keeps this dispatcher.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
        .unwrap();
    runtime.block_on(test(Arc::clone(&events)));
    drop(runtime);
    drop(events);
}

async fn start(pool: PoolSettings) -> Built {
    let jobs = JobSettings::for_pool(&pool);
    start_built("faults", pool, jobs).await
}

async fn connect(built: &Built, user: &str) -> Client {
    Client::connect(built.server.port, &test_id(user)).await
}

fn insert(id: &str, title: &str) -> serde_json::Value {
    json!({ "op": "insert", "collection": "notes/notes", "row": { "id": test_id(id), "title": title } })
}

fn one(id: &str, title: &str) -> serde_json::Value {
    json!([insert(id, title)])
}

/// The stored rows of `collection`, by id (full authority).
fn stored(built: &Built, collection: &str) -> BTreeMap<String, BTreeMap<String, Value>> {
    let collection = CollectionName::parse(collection).unwrap();
    built
        .server
        .database
        .find_records(&Authority::Full, &collection, None, &[], None)
        .unwrap()
        .into_iter()
        .map(|row| {
            let id = match row.get("id") {
                Some(Value::Text(id)) => id.clone(),
                other => panic!("a row with the id {other:?}"),
            };
            (id, row.into_iter().collect())
        })
        .collect()
}

fn text_of(row: &BTreeMap<String, Value>, field: &str) -> String {
    match row.get(field) {
        Some(Value::Text(text)) => text.clone(),
        other => panic!("{field} is {other:?}"),
    }
}

fn int_of(row: &BTreeMap<String, Value>, field: &str) -> Option<i64> {
    match row.get(field) {
        Some(Value::Int(value)) => Some(*value),
        _ => None,
    }
}

/// The ids of the stored notes.
fn note_ids(built: &Built) -> Vec<String> {
    stored(built, "notes/notes").into_keys().collect()
}

/// The attempts of the result rows named `name`, sorted.
fn attempts_of(built: &Built, name: &str) -> Vec<i64> {
    let mut attempts: Vec<i64> = stored(built, "notes/results")
        .values()
        .filter(|row| text_of(row, "name") == name)
        .filter_map(|row| int_of(row, "attempt"))
        .collect();
    attempts.sort_unstable();
    attempts
}

/// The number of result rows named `name`.
fn runs_of(built: &Built, name: &str) -> usize {
    stored(built, "notes/results").values().filter(|row| text_of(row, "name") == name).count()
}

/// The (name, state, attempts) of the rows of `_jobs`, for the message of a failed wait.
fn job_states(built: &Built) -> Vec<(String, String, i64)> {
    built
        .server
        .database
        .read_for_tests(|conn| {
            let mut statement = conn.prepare("SELECT name, state, attempts FROM _jobs ORDER BY created_at, id")?;
            statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect()
        })
        .unwrap()
}

/// The job rows of `_jobs` (the kind `job`: the `after` rows of the commits are not jobs).
fn job_rows(built: &Built) -> i64 {
    built
        .server
        .database
        .read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _jobs WHERE kind = 'job'", [], |row| row.get(0)))
        .unwrap()
}

/// The wait of a helper of this module that runs now, for the line of the watchdog of the F11 child: without it, the
/// line does not say which wait hung. A static, as in `crates/ferrobase-js/tests/support/mod.rs`: the child runs one
/// test (`--test-threads 1`), so the label is the wait of that test. In the parent nothing reads it.
static WAITING: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The record of a wait in [`WAITING`]; its drop puts back the wait around it.
#[must_use]
struct Waiting {
    around: Option<String>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        *WAITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = self.around.take();
    }
}

/// Records the wait `what` until the drop of the value.
fn waiting(what: String) -> Waiting {
    Waiting { around: WAITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(what) }
}

/// Blocks on the blocking pool until `done` is true for the counts of `pool`.
async fn counts(pool: &Arc<Pool>, done: impl Fn(&PoolCounts) -> bool + Send + 'static) {
    let _waiting = waiting("counts (the counts of the pool)".to_string());
    let pool = pool.clone();
    ferrobase_log::spawn_blocking(move || pool.wait_for_counts(done)).await.unwrap();
}

/// Blocks on the blocking pool until a call made the request `text` `count` times in all.
async fn requested(pool: &Arc<Pool>, text: &'static str, count: usize) {
    let _waiting = waiting(format!("requested ({text} {count} times)"));
    let pool = pool.clone();
    ferrobase_log::spawn_blocking(move || pool.wait_for_requests_for_tests(text, count)).await.unwrap();
}

/// The number of requests `text` that the calls made so far.
fn marks(pool: &Arc<Pool>, text: &str) -> usize {
    pool.requests_for_tests().iter().filter(|seen| *seen == text).count()
}

/// `Jobs::idle()`, with the hang guard as its failure path.
async fn idle(built: &Built) {
    let _waiting = waiting("idle (the jobs)".to_string());
    tokio::time::timeout(HANG_GUARD, built.jobs.idle()).await.expect("the jobs did not become idle");
}

/// `Jobs::idle()` of the after runner (`server.hooks.settled()`), with the hang guard as its failure path.
async fn settled(built: &Built) {
    tokio::time::timeout(HANG_GUARD, built.after.idle()).await.expect("the after hooks did not settle");
}

/// The events named `name`: the message starts with it, or the field `event` is it.
fn events(log: &Capturing, name: &str) -> Vec<Event> {
    log.all().into_iter().filter(|event| event.is(name) || event.field("event") == Some(name)).collect()
}

/// The `warn` and `error` events, for the message of a failed assertion (the rest of the log is long).
fn loud(log: &Capturing) -> Vec<Event> {
    log.all().into_iter().filter(|event| matches!(event.level, tracing::Level::WARN | tracing::Level::ERROR)).collect()
}

/// Sends a write whose hook marks `mark` and then never ends, moves the clock of the limits past the record limit when
/// the `count`th mark is there, and gives the answer.
async fn write_that_loops(
    built: &Built,
    client: &mut Client,
    id: &str,
    key: &str,
    ops: serde_json::Value,
    mark: &'static str,
    count: usize,
) -> serde_json::Value {
    let write = client.write_keyed(id, key, ops);
    let end_the_loop = async {
        requested(&built.pool, mark, count).await;
        // Past the record limit (100 ms) and below the grace of a thread (2 s): the interrupt ends the call.
        built.timer.advance(Duration::from_millis(200));
    };
    let (answer, ()) = tokio::join!(write, end_the_loop);
    answer
}

/// Fix I: a test that drops its capture (`run(|_| …)`) still runs its own thread in the capture, so the test thread and
/// the threads of the runtime share one default.
#[test]
fn the_test_thread_logs_to_the_capture_of_its_run() {
    let seen = Arc::new(std::sync::Mutex::new(None));
    let kept = Arc::clone(&seen);
    run(|log| {
        let weak = Arc::downgrade(&log);
        drop(log);
        async move {
            tracing::warn!("probe of the test thread");
            *kept.lock().unwrap() = weak.upgrade().map(|log| log.named("probe of the test thread").len());
        }
    });
    assert_eq!(*seen.lock().unwrap(), Some(1), "the capture of the run lives, and it has the line of the test thread");
}

/// F1 (spec 16.4): a hook that never ends. The client gets `hook_timeout`; the transaction is rolled back; the writer
/// serves the next write; the write runtime is made again, and no shared thread is; a refusal by a limit is not stored,
/// so the same key runs the hook again.
/// Ends by: the `writeResult` frames.
/// Mutation: the interrupt handler of the engine never ends a call (`interrupt` returns false at once) → the loop never
/// ends, no `writeResult` comes, and the hang guard ends the test.
#[test]
fn f1_a_hook_that_never_ends() {
    run(|_| async {
        let built = start(settings()).await;
        let mut alice = connect(&built, "alice").await;
        let looped = write_that_loops(&built, &mut alice, "w1", "k1k1k1k1k1k1k1k1", one("n1", "loop"), "mark:loop", 1).await;
        assert_eq!(
            looped["error"],
            json!({"code": "hook_timeout", "message": "the server could not do this write in time", "reason": "record"}),
            "{looped}"
        );
        let next = alice.write("w2", one("n2", "fine")).await;
        assert_eq!(next["ok"], true, "the writer serves the next write: {next}");
        assert_eq!(note_ids(&built), [test_id("n2")], "the transaction of the first write was rolled back");
        let counts = built.pool.counts();
        assert_eq!((counts.write_recreations, counts.shared_recreations), (1, 0));
        // A refusal by a limit is not stored: the same key runs the hook again.
        let again = write_that_loops(&built, &mut alice, "w3", "k1k1k1k1k1k1k1k1", one("n1", "loop"), "mark:loop", 2).await;
        assert_eq!(again["error"]["code"], "hook_timeout", "{again}");
        assert_eq!(marks(&built.pool, "mark:loop"), 2, "the repeat ran the hook again");
        assert_eq!(built.pool.counts().write_recreations, 2);
    });
}

/// F2 (spec 16.4): a hook that uses all memory of its runtime. The client gets `server_error` with the fixed message;
/// the transaction is rolled back; the next write commits; one write runtime is made again; the log has the `error`
/// event of the hook with the out-of-memory detail.
/// Ends by: the `writeResult` frames.
/// Mutation: `set_memory_limit` is not called for a write runtime → the fill runs to the hook limit, and the answer is
/// `hook_timeout`, not `server_error`.
#[test]
fn f2_a_hook_that_uses_all_memory() {
    run(|log| async move {
        let pool = PoolSettings {
            runtime: ferrobase_js::RuntimeSettings { memory_bytes: 16 * MIB, ..ferrobase_js::RuntimeSettings::default() },
            ..settings()
        };
        let built = start(pool).await;
        let mut alice = connect(&built, "alice").await;
        let filled = alice.write("w1", one("n1", "fill")).await;
        assert_eq!(filled["error"], json!({"code": "server_error", "message": SERVER_ERROR}), "{filled}");
        let next = alice.write("w2", one("n2", "fine")).await;
        assert_eq!(next["ok"], true, "{next}");
        assert_eq!(note_ids(&built), [test_id("n2")]);
        assert_eq!(built.pool.counts().write_recreations, 1);
        let failed = events(&log, "hook_failed");
        assert_eq!(failed.len(), 1, "{:?}", loud(&log));
        assert!(failed[0].fields.values().any(|value| value.contains("out of memory")), "{:?}", failed[0]);
    });
}

/// The frames of `client` up to and including the `commit` frame of the sequence number `seq`.
async fn frames_until_commit(client: &mut Client, seq: u64) -> Vec<serde_json::Value> {
    tokio::time::timeout(HANG_GUARD, async {
        let mut frames = Vec::new();
        loop {
            let message = client.next().await;
            let done = message["t"] == "commit" && message["seq"].as_u64() == Some(seq);
            frames.push(message);
            if done {
                return frames;
            }
        }
    })
    .await
    .expect("no commit frame")
}

/// Subscribes `client` to the notes with no filter and reads its snapshot.
async fn subscribe_to_notes(client: &mut Client) {
    client.send(json!({ "t": "sub", "id": "s1", "collection": "notes/notes", "where": null })).await;
    loop {
        let message = client.next().await;
        if message["t"] == "snapshot" {
            return;
        }
    }
}

/// F3 (spec 16.4): a reject in the middle of a batch. Five inserts in one frame; the hook rejects the fourth. No row;
/// a second client with a `sub` gets no `commit` frame before the one of its own later write; the same key again gives the
/// same `rejected` with its `reason` and `field`, and the hook did not run again.
/// Ends by: the frames.
/// Mutation: `WriteError::is_decided` is false for `Rejected` (the refusal is not stored with the key) → the repeat of the
/// key runs the hook again (`mark:reject-hook` is 2).
#[test]
fn f3_a_reject_in_the_middle_of_a_batch() {
    run(|_| async {
        let built = start(settings()).await;
        let mut alice = connect(&built, "alice").await;
        let mut bob = connect(&built, "bob").await;
        subscribe_to_notes(&mut bob).await;
        let batch = json!([insert("a1", "one"), insert("a2", "two"), insert("a3", "three"), insert("a4", "reject"), insert("a5", "five")]);
        let key = fresh_key();
        let refused = alice.write_keyed("w1", &key, batch.clone()).await;
        let error = &refused["error"];
        assert_eq!(
            (&error["code"], &error["reason"], &error["field"]),
            (&json!("rejected"), &json!("bad_title"), &json!("title")),
            "{refused}"
        );
        assert!(note_ids(&built).is_empty(), "the five ops were rolled back together");
        assert_eq!(marks(&built.pool, "mark:reject-hook"), 1);
        // The change feed: the next commit that bob sees is the one of his own write.
        let later = bob.write("w2", one("b1", "later")).await;
        assert_eq!(later["ok"], true, "{later}");
        let frames = frames_until_commit(&mut bob, later["seq"].as_u64().unwrap()).await;
        let seen = serde_json::to_string(&frames).unwrap();
        assert_eq!(frames.iter().filter(|frame| frame["t"] == "commit").count(), 1, "{seen}");
        assert!(seen.contains(&test_id("b1")) && !seen.contains(&test_id("a1")), "{seen}");
        // The refusal is stored: the same key gives the same answer, and the hook does not run again.
        let again = alice.write_keyed("w3", &key, batch).await;
        assert_eq!(again["error"], refused["error"], "{again}");
        assert_eq!(marks(&built.pool, "mark:reject-hook"), 1, "the repeat ran the hook again");
    });
}

fn origin() -> ferrobase_data::Origin {
    ferrobase_data::Origin::new("faults".to_string(), None)
}

/// Enqueues the job `work` of the fixture with the payload `spec`, outside any write.
fn enqueue_work(built: &Built, spec: serde_json::Value) -> String {
    let job = ferrobase_data::NewJob {
        package: "notes".to_string(),
        name: "work".to_string(),
        payload: spec.to_string(),
        key: None,
        delay_ms: 0,
    };
    built.server.database.enqueue_job(&origin(), job, None).unwrap()
}

/// F4 (spec 16.4, with ruling 8 of g88): a stop between the commit and an `after` hook. The `after` hook waits at a gate
/// and would write a `ran` row; a `before` hook of the same write enqueues a job that writes a `job-ran` row. After the
/// commit, the server stops with the gate still closed and starts again: the note is there, the `after` row of the commit
/// runs again after the start (the test opens the gate of the new pool), its `ran` row comes one time, and the job ran
/// exactly one time. The twin has no stop and opens the gate: it has the `ran` row, and a write that a later hook
/// rejected left no job.
/// Ends by: `settled()` and `idle()`.
/// Mutation: the `before` hook's enqueue is made outside the transaction of the write (a separate small write) → the
/// rejected write of the twin leaves a second `job-ran` row. Mutation: no recovery of the `after` rows at the start → the
/// run waits at no gate, and `requested` fails at its hang guard.
#[test]
fn f4_a_stop_between_the_commit_and_an_after_hook() {
    run(|_| async {
        let built = start(settings()).await;
        let mut alice = connect(&built, "alice").await;
        let committed = alice.write("w1", one("n1", "f4")).await;
        assert_eq!(committed["ok"], true, "{committed}");
        requested(&built.pool, "wait:f4-after", 1).await;
        drop(alice);
        let database_id = built.server.database.database_id().unwrap();
        let built = built.restart().await;
        assert_eq!(built.server.database.database_id().unwrap(), database_id, "an orderly stop keeps the id of the database");
        requested(&built.pool, "wait:f4-after", 1).await;
        built.pool.open_for_tests("f4-after");
        idle(&built).await;
        settled(&built).await;
        assert_eq!(note_ids(&built), [test_id("n1")], "the commit is there");
        assert_eq!(runs_of(&built, "ran"), 1, "the after run ran again after the start, one time");
        assert_eq!(runs_of(&built, "job-ran"), 1, "the job of the same transaction ran one time");
        assert_eq!(job_rows(&built), 0);
        drop(built);

        // The twin: no stop, and the gate opens. The write that a later hook rejects enqueued a job in its transaction.
        let built = start(settings()).await;
        let mut alice = connect(&built, "alice").await;
        let refused = alice.write("w1", one("n2", "f4-reject")).await;
        assert_eq!(refused["error"]["code"], "rejected", "{refused}");
        let committed = alice.write("w2", one("n3", "f4")).await;
        assert_eq!(committed["ok"], true, "{committed}");
        requested(&built.pool, "wait:f4-after", 1).await;
        built.pool.open_for_tests("f4-after");
        settled(&built).await;
        idle(&built).await;
        assert_eq!(runs_of(&built, "ran"), 1, "the after run made its row");
        assert_eq!(runs_of(&built, "job-ran"), 1, "one job: the rejected write left none");
    });
}

/// F5 (spec 16.4): a stop while a job runs. The job waits at a gate (a request of its call that the test has not
/// answered) and would write its attempt after it. After the stop and the start, the job runs again with the attempt 2
/// and the job row is gone. The gate is the `__test.wait` request of the job's call, not a hold inside `Database`: the
/// server stops with the request of the call in flight (see the report: no `Database::hold_for_tests` was added).
/// Ends by: `idle()`.
/// Mutation: `recover_jobs` is not called at the start → `idle()` ends with no run, and the result rows are empty.
#[test]
fn f5_a_stop_while_a_job_runs() {
    run(|_| async {
        let built = start(settings()).await;
        enqueue_work(&built, json!({ "name": "f5", "gate": "f5" }));
        requested(&built.pool, "wait:f5", 1).await;
        let built = built.restart().await;
        idle(&built).await;
        assert_eq!(attempts_of(&built, "f5"), [2], "the run that the stop cut counts as attempt 1");
        assert_eq!(job_rows(&built), 0);
    });
}

/// F6 (spec 16.4): a job that fails 5 times runs at the stated delays and then fails: the `job_failed` event, and no
/// sixth run.
/// Ends by: `idle()` after each move of the clock.
/// Mutation: the attempt limit is compared with `<=` (`attempt <= limit` in `failed_attempt`) → a sixth run.
#[test]
fn f6_a_job_that_fails_five_times() {
    run(|log| async move {
        let built = start(settings()).await;
        let origin = origin();
        let job = ferrobase_data::NewJob {
            package: "notes".to_string(),
            name: "always-fails".to_string(),
            payload: "{}".to_string(),
            key: None,
            delay_ms: 0,
        };
        built.server.database.enqueue_job(&origin, job, None).unwrap();
        idle(&built).await;
        assert_eq!(attempts_of(&built, "always-fails"), [1]);
        for (attempt, delay_ms) in [(2, 10_000_u64), (3, 20_000), (4, 40_000), (5, 80_000)] {
            built.clock.advance(Duration::from_millis(delay_ms - 1));
            idle(&built).await;
            assert_eq!(attempts_of(&built, "always-fails").len(), attempt - 1, "a run before the delay of attempt {attempt}");
            built.clock.advance(Duration::from_millis(1));
            idle(&built).await;
            assert_eq!(attempts_of(&built, "always-fails").len(), attempt);
        }
        built.clock.advance(Duration::from_secs(3600));
        idle(&built).await;
        assert_eq!(attempts_of(&built, "always-fails"), [1, 2, 3, 4, 5], "no sixth run");
        let state: (String, i64) = built
            .server
            .database
            .read_for_tests(|conn| conn.query_row("SELECT state, attempts FROM _jobs", [], |row| Ok((row.get(0)?, row.get(1)?))))
            .unwrap();
        assert_eq!(state, ("failed".to_string(), 5));
        let failed = events(&log, "job_failed");
        assert_eq!((failed.len(), failed[0].level), (1, tracing::Level::ERROR), "{:?}", loud(&log));
    });
}

/// F7 (spec 16.4): two enqueues with one key. A hook enqueues with one key in two writes: one row while the first
/// waits. The job then waits at a gate (it runs), and a third write enqueues: a second row. After the gate, the job ran
/// two times.
/// Ends by: `idle()` and the gate.
/// Mutation: the unique index of `_jobs` has no `state = 'waiting'` → the third enqueue returns the id of the first
/// and the job runs one time.
#[test]
fn f7_two_enqueues_with_one_key() {
    run(|_| async {
        let built = start(settings()).await;
        let mut alice = connect(&built, "alice").await;
        for (id, note) in [("w1", "a1"), ("w2", "a2")] {
            assert_eq!(alice.write(id, one(note, "f7-later")).await["ok"], true);
        }
        assert_eq!(job_rows(&built), 1, "the second enqueue of the key found the first row");
        built.clock.advance(Duration::from_secs(60));
        requested(&built.pool, "wait:f7", 1).await;
        assert_eq!(alice.write("w3", one("a3", "f7")).await["ok"], true);
        assert_eq!(job_rows(&built), 2, "a run does not stop the next enqueue of its key");
        requested(&built.pool, "wait:f7", 2).await;
        built.pool.open_for_tests("f7");
        idle(&built).await;
        assert_eq!(runs_of(&built, "keyed"), 2);
        assert_eq!(job_rows(&built), 0);
    });
}

/// Reads until the `writeResult` of `id`.
async fn result_of(client: &mut Client, id: &str) -> serde_json::Value {
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let message = client.next().await;
            if message["t"] == "writeResult" && message["id"] == id {
                return message;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no write result for {id}"))
}

/// F8 (spec 16.4): a pool swap with calls in flight. A `before` hook of bundle 1 holds a client write at a gate; the pool
/// swaps to bundle 2; a second client's write runs the hook of bundle 2. The gate opens, and the two writes commit: the
/// first row has the title of bundle 1, the second the title of bundle 2.
/// The `after` run of the first write is stored at its commit, after the swap, and it runs on the current generation
/// (ruling 3 of g88): the hook of bundle 2 with the same fingerprint (`VERSION` is outside the function, so the source text
/// of the hook is the same in the two bundles). So the two runs write `after-v2`.
/// Ends by: the frames and `settled()`.
/// Mutation: a run keeps the generation of its commit's session (the old rule) → the run of the first write writes
/// `after-v1`.
#[test]
fn f8_a_pool_swap_with_calls_in_flight() {
    run(|_| async {
        let built = start(settings()).await;
        let source = built.app.path().join("packages/notes/server/index.ts");
        let text = std::fs::read_to_string(&source).unwrap();
        std::fs::write(&source, text.replace("const VERSION = 1", "const VERSION = 2")).unwrap();
        let second = server_code::built_bundle(built.app.path()).await;
        built.pool.gate_hooks_for_tests("f8");
        let mut alice = connect(&built, "alice").await;
        let mut bob = connect(&built, "bob").await;
        alice.send(json!({"t": "write", "id": "wa", "key": fresh_key(), "ops": one("a1", "f8-hold")})).await;
        requested(&built.pool, "wait:f8", 1).await;
        built.pool.swap(second).unwrap_or_else(|error| panic!("{error}"));
        counts(&built.pool, |counts| counts.old_write == 1).await;
        bob.send(json!({"t": "write", "id": "wb", "key": fresh_key(), "ops": one("b1", "f8")})).await;
        built.pool.open_for_tests("f8");
        let (first, second) = (result_of(&mut alice, "wa").await, result_of(&mut bob, "wb").await);
        assert_eq!((&first["ok"], &second["ok"]), (&json!(true), &json!(true)), "{first} {second}");
        let notes = stored(&built, "notes/notes");
        assert_eq!(text_of(&notes[&test_id("a1")], "title"), "f8-hold-v1");
        assert_eq!(text_of(&notes[&test_id("b1")], "title"), "f8-v2");
        settled(&built).await;
        let after: BTreeMap<String, String> =
            stored(&built, "notes/results").values().map(|row| (text_of(row, "tag"), text_of(row, "name"))).collect();
        let expected: BTreeMap<String, String> =
            [("f8-hold-v1".to_string(), "after-v2".to_string()), ("f8-v2".to_string(), "after-v2".to_string())].into();
        assert_eq!(after, expected, "each after run ran the hook of the current generation");
    });
}

/// `start` with the settings of the job runner given.
async fn start_with_jobs(pool: PoolSettings, jobs: JobSettings) -> Built {
    start_built("faults", pool, jobs).await
}

/// F9 (spec 16.4): a loop in a job. `turn_limit` 30 ms, one shared thread, two jobs at one time. Job A waits at a gate; job
/// B waits at its gate and then loops. A client write with a `before` hook commits while the loop runs. B has one
/// `job_attempt_failed` with the outcome `timeout` and the reason `turn`; A, which waited on the same thread, ends well with
/// the attempt 1; no shared thread was made again.
/// Ends by: the `writeResult` frame and `idle()`.
/// Mutation: the interrupt handler does not read the end of the turn → B never ends, and the hang guard ends the test.
#[test]
fn f9_a_loop_in_a_job() {
    run(|log| async move {
        let pool = PoolSettings { turn_limit: Duration::from_millis(30), ..settings() };
        let jobs = JobSettings { concurrency: 2, ..JobSettings::for_pool(&pool) };
        let built = start_with_jobs(pool, jobs).await;
        enqueue_work(&built, json!({ "name": "a", "gate": "a" }));
        let b = enqueue_work(&built, json!({ "name": "b", "gate": "b", "then": "loop" }));
        requested(&built.pool, "wait:a", 1).await;
        requested(&built.pool, "wait:b", 1).await;
        built.pool.open_for_tests("b");
        requested(&built.pool, "mark:loop:b", 1).await;
        let mut alice = connect(&built, "alice").await;
        let committed = alice.write("w1", one("n1", "fine")).await;
        assert_eq!(committed["ok"], true, "a client write commits while the loop runs: {committed}");
        // Past the turn limit, and below the grace of the thread (2 s): the interrupt ends the call.
        built.timer.advance(Duration::from_millis(200));
        tokio::time::timeout(HANG_GUARD, built.jobs.ended_for_tests(1)).await.expect("the loop did not end");
        let failed: Vec<Event> = events(&log, "job_attempt_failed");
        assert_eq!(failed.len(), 1, "{:?}", loud(&log));
        assert_eq!(
            (failed[0].field("job_id"), failed[0].field("outcome"), failed[0].field("reason")),
            (Some(b.as_str()), Some("timeout"), Some("turn"))
        );
        built.pool.open_for_tests("a");
        built.clock.advance(Duration::from_secs(10));
        idle(&built).await;
        assert_eq!(attempts_of(&built, "a"), [1]);
        assert_eq!(attempts_of(&built, "b"), [2]);
        assert_eq!(built.pool.counts().shared_recreations, 0);
    });
}

/// What F10 and F10b share: one shared thread of three places; the jobs A and B and an `after` run hold the places at
/// gates; the job C waits for a place; a client write is held at the gate of its hook. B then fails (`then`).
struct ThreePlaces {
    built: Built,
    log: Arc<Capturing>,
    alice: Client,
    /// The ids of the jobs A and B, by their labels.
    ids: BTreeMap<&'static str, String>,
}

async fn three_places(log: Arc<Capturing>, then: &str) -> ThreePlaces {
    // Three places of 16 MiB, each with its growth cap and a loaded size of at most 3 MiB (G125).
    let pool = PoolSettings { shared_call_memory_bytes: 16 * MIB, shared_thread_memory_bytes: 70 * MIB, ..settings() };
    let jobs = JobSettings { concurrency: 3, ..JobSettings::for_pool(&pool) };
    let built = start_with_jobs(pool, jobs).await;
    let ids = BTreeMap::from([
        ("a", enqueue_work(&built, json!({ "name": "a", "gate": "a" }))),
        ("b", enqueue_work(&built, json!({ "name": "b", "gate": "b", "then": then }))),
    ]);
    requested(&built.pool, "wait:a", 1).await;
    requested(&built.pool, "wait:b", 1).await;
    let mut alice = connect(&built, "alice").await;
    assert_eq!(alice.write("w1", one("n1", "f10")).await["ok"], true);
    requested(&built.pool, "wait:f10-after", 1).await;
    enqueue_work(&built, json!({ "name": "c" }));
    counts(&built.pool, |counts| counts.waiting_calls == 1).await;
    built.pool.gate_hooks_for_tests("f10-write");
    alice.send(json!({"t": "write", "id": "w2", "key": fresh_key(), "ops": one("n2", "hold:f10-write")})).await;
    requested(&built.pool, "wait:f10-write", 1).await;
    ThreePlaces { built, log, alice, ids }
}

/// F10 (spec 16.4): a job that uses all memory of its runtime. B fills its 16 MiB: one `job_attempt_failed` with the
/// outcome `out_of_memory`; C takes the place of B and runs one time. The held client write commits. The other calls of
/// the thread end as they would alone: the `after` run and A finish with no failed attempt and with the attempt 1.
/// After 10 s of the clock, B runs again with the attempt 2. No shared thread was made again.
/// Ends by: `idle()`, `settled()`, the count of ended runs and the frame.
/// Mutation: the memory limit ends each started call of the thread (the rule of the first plan) → A has the attempt 2 and
/// the log has `after_hook_attempt_failed`. Mutation: the after runner takes a place with no due row → its turn holds the
/// place of B while its claim waits for the writer, and C never gets a place.
#[test]
fn f10_a_job_that_uses_all_memory_of_its_runtime() {
    run(|log| async move {
        let ThreePlaces { built, log, mut alice, ids } = three_places(log, "fill").await;
        let b = ids["b"].clone();
        built.pool.open_for_tests("b");
        // C has the place of B. The hook of the client write holds the writer, so the claim of C waits for it.
        counts(&built.pool, |counts| counts.waiting_calls == 0).await;
        built.pool.open_for_tests("f10-write");
        let held = result_of(&mut alice, "w2").await;
        assert_eq!(held["ok"], true, "the held client write commits: {held}");
        tokio::time::timeout(HANG_GUARD, built.jobs.ended_for_tests(2))
            .await
            .unwrap_or_else(|_| panic!("B and C did not end: {:?} {:?}", loud(&log), job_states(&built)));
        let failed = events(&log, "job_attempt_failed");
        assert_eq!(failed.len(), 1, "{:?}", loud(&log));
        assert_eq!((failed[0].field("job_id"), failed[0].field("outcome")), (Some(b.as_str()), Some("out_of_memory")));
        assert_eq!(attempts_of(&built, "c"), [1], "C took the place of B");
        built.pool.open_for_tests("a");
        built.pool.open_for_tests("f10-after");
        settled(&built).await;
        // `settled()` waits for the `after` runs only: A writes its row on its own, so the test waits for its end too.
        tokio::time::timeout(HANG_GUARD, built.jobs.ended_for_tests(3))
            .await
            .unwrap_or_else(|_| panic!("A did not end: {:?} {:?}", loud(&log), job_states(&built)));
        assert!(events(&log, "after_hook_attempt_failed").is_empty(), "{:?}", loud(&log));
        assert_eq!(attempts_of(&built, "a"), [1]);
        assert_eq!(attempts_of(&built, "after-f10"), [1]);
        built.clock.advance(Duration::from_secs(10));
        idle(&built).await;
        assert_eq!(attempts_of(&built, "b"), [2]);
        assert_eq!(built.pool.counts().shared_recreations, 0);
    });
}

/// F10b (spec 16.4): a panic in a primitive of a job. The set-up of F10, and B panics in the place of the fill. The thread
/// ends with each call that started on it: B and A have one `job_attempt_failed` each, with the outcome `recreated` and the
/// reason `panic`, and the `after` run has one `after_hook_attempt_failed` event with the reason `panic` (g88: a durable
/// run is not lost). C, which waited for a place and had not started, runs one time on the new thread with the attempt 1.
/// The client write commits. After 10 s of the clock, A, B and the `after` run run again. One shared thread was made
/// again.
/// Ends by: `idle()`, `settled()` and the frame.
/// Mutation: the end of a thread fails each call that has a place or waits for one → C has the attempt 2.
#[test]
fn f10b_a_panic_in_a_primitive_of_a_job() {
    run(|log| async move {
        let ThreePlaces { built, log, mut alice, ids } = three_places(log, "panic").await;
        let (a, b) = (ids["a"].clone(), ids["b"].clone());
        built.pool.open_for_tests("b");
        // The thread ended, and C has a place on the new one. The hook of the client write holds the writer.
        counts(&built.pool, |counts| counts.waiting_calls == 0).await;
        built.pool.open_for_tests("f10-write");
        let held = result_of(&mut alice, "w2").await;
        assert_eq!(held["ok"], true, "the held client write commits: {held}");
        tokio::time::timeout(HANG_GUARD, built.jobs.ended_for_tests(3))
            .await
            .unwrap_or_else(|_| panic!("A, B and C did not end: {:?} {:?}", loud(&log), job_states(&built)));
        let failed = events(&log, "job_attempt_failed");
        let mut by_job: Vec<(&str, &str, &str)> = failed
            .iter()
            .map(|event| (event.field("job_id").unwrap_or(""), event.field("outcome").unwrap_or(""), event.field("reason").unwrap_or("")))
            .collect();
        by_job.sort_unstable();
        let mut expected = [(a.as_str(), "recreated", "panic"), (b.as_str(), "recreated", "panic")];
        expected.sort_unstable();
        assert_eq!(by_job, expected, "{:?}", loud(&log));
        assert_eq!(attempts_of(&built, "c"), [1], "C did not start on the thread that ended");
        settled(&built).await;
        let again = events(&log, "after_hook_attempt_failed");
        assert_eq!((again.len(), again[0].field("reason")), (1, Some("panic")), "{:?}", loud(&log));
        assert!(attempts_of(&built, "after-f10").is_empty(), "the run did not end before the panic");
        built.pool.open_for_tests("f10-after");
        built.clock.advance(Duration::from_secs(10));
        idle(&built).await;
        settled(&built).await;
        assert_eq!((attempts_of(&built, "a"), attempts_of(&built, "b")), (vec![2], vec![2]));
        assert_eq!(attempts_of(&built, "after-f10"), [1], "the after run ran again at its retry, one time");
        assert_eq!(built.pool.counts().shared_recreations, 1);
    });
}

/// F12 (spec 16.4): the end of a thread while a job has a transaction open. Job A opens `db.transaction`, creates the note
/// `n1` and waits at a gate; job B panics. A client write of the note `n2` waited for the writer that A's transaction
/// held: it commits when the thread ends, `n1` is absent, and the log has no `hook_timeout` event for the limit of
/// `db.transaction`. A then runs again, and `n1` is stored.
/// Ends by: the frame and `idle()`.
/// Mutation: the `TxHandle` outlives its call → the client write waits for the limit of `db.transaction`, which a held
/// clock never ends: the hang guard ends the test (with a real clock the `hook_timeout` event would be there).
#[test]
fn f12_the_end_of_a_thread_while_a_job_has_a_transaction_open() {
    run(|log| async move {
        let built = start(settings()).await;
        enqueue_work(&built, json!({ "name": "a", "then": "tx", "note": test_id("n1"), "before": "a-begin", "gate": "a" }));
        enqueue_work(&built, json!({ "name": "b", "gate": "b", "then": "panic" }));
        // B must be in its run before A has its transaction: the claim of B needs the writer, and a transaction holds
        // the starts of its thread back (G107) for a bound that the held clock never ends.
        requested(&built.pool, "wait:a-begin", 1).await;
        requested(&built.pool, "wait:b", 1).await;
        built.pool.open_for_tests("a-begin");
        requested(&built.pool, "wait:a", 1).await;
        let mut alice = connect(&built, "alice").await;
        alice.send(json!({"t": "write", "id": "w1", "key": fresh_key(), "ops": one("n2", "fine")})).await;
        built.pool.open_for_tests("b");
        let written = result_of(&mut alice, "w1").await;
        assert_eq!(written["ok"], true, "{written}");
        assert_eq!(note_ids(&built), [test_id("n2")], "the transaction of A was rolled back");
        let timeouts: Vec<Event> = events(&log, "hook_timeout")
            .into_iter()
            .filter(|event| matches!(event.field("limit"), Some("db_transaction" | "db_transaction_wall")))
            .collect();
        assert!(timeouts.is_empty(), "{timeouts:?}");
        // The two runs that the thread took with it must have ended, so that each retry waits on the clock: a clock that
        // moves before a retry is waiting does not wake it, and `idle()` then reads the rows before A ran again.
        tokio::time::timeout(HANG_GUARD, built.jobs.ended_for_tests(2))
            .await
            .unwrap_or_else(|_| panic!("A and B did not end: {:?} {:?}", loud(&log), job_states(&built)));
        built.pool.open_for_tests("a");
        built.clock.advance(Duration::from_secs(10));
        idle(&built).await;
        assert_eq!(note_ids(&built), [test_id("n1"), test_id("n2")], "A ran again and stored n1");
        assert_eq!((attempts_of(&built, "a"), attempts_of(&built, "b")), (vec![2], vec![2]));
    });
}

/// The name of the test that the child process runs (its path in the test binary), and the variable that tells the
/// child so.
const F11: &str = "faults::f11_a_native_loop_in_a_job";
const CHILD: &str = "FERROBASE_FAULT_CHILD";

/// The time after which a child gives up: a failure path only. A passing child ends long before it.
const WATCHDOG: Duration = Duration::from_secs(60);

/// F11 (spec 16.4): a native loop in a job, in a child process (an abandoned thread keeps one core busy until its process
/// ends; as `crates/ferrobase-js/tests/native_loops.rs`). The job runs a row of that table whose class is `abandoned`, with
/// `attempts: 1`. The child prints one line for each of five facts, and the parent asserts the lines: one `error` event
/// `runtime_thread_abandoned`; the job row is `failed` with the attempts 1 and the error `runtime_thread_abandoned`; a
/// client write commits; a second job runs on the new thread and ends well; a third job that waited at a gate on the same
/// thread has one `job_attempt_failed` with the outcome `recreated` and the reason `thread_abandoned`.
/// Ends by: the lines of the child.
/// Mutation: the watchdog does not abandon the thread (no `abandon` at the end of the turn limit and the grace) → the child
/// never prints, and its own watchdog ends it with the status 3.
#[test]
fn f11_a_native_loop_in_a_job() {
    let row = native_rows::NOT_QUICK.iter().find(|(_, class)| *class == "abandoned").map(|(row, _)| *row);
    let Some(row) = row else { panic!("the table of native loops has no abandoned row") };
    if std::env::var(CHILD).ok().as_deref() == Some(F11) {
        // The sender is never dropped, so the watchdog wakes only at its limit.
        let (keep, never) = std::sync::mpsc::channel::<()>();
        std::mem::forget(keep);
        ferrobase_log::spawn_thread(move || {
            if never.recv_timeout(WATCHDOG).is_err() {
                let wait = WAITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                let wait = wait.unwrap_or_else(|| "no wait of this module".to_string());
                println!("WATCHDOG: a step of the child did not return; the wait in progress: {wait}");
                std::process::exit(3);
            }
        });
        let Some(code) = native_rows::code_of(row) else { panic!("no code for the row {row}") };
        run(|log| native_loop_child(log, code));
        return;
    }
    println!("the row: {row}");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", F11, "--nocapture", "--test-threads", "1"])
        .env(CHILD, F11)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let report = format!("status {:?}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{report}");
    // The harness writes the name of the test with no line end before the first line of the child.
    let lines: Vec<&str> = stdout.lines().collect();
    for line in [
        "one runtime_thread_abandoned",
        "the job is failed with runtime_thread_abandoned",
        "a client write committed",
        "the second job ended well on the new thread",
        "the third job has recreated thread_abandoned",
    ] {
        assert!(lines.iter().any(|printed| printed.ends_with(line)), "no line {line:?}: {report}");
    }
}

/// The body of the child of F11: each line that it prints is a fact that the parent asserts.
async fn native_loop_child(log: Arc<Capturing>, code: String) {
    let pool = PoolSettings { turn_limit: Duration::from_millis(30), ..settings() };
    let jobs = JobSettings { concurrency: 3, ..JobSettings::for_pool(&pool) };
    let app = server_code::fixture_copy("faults");
    let index = app.path().join("packages/notes/server/index.ts");
    let source = std::fs::read_to_string(&index).unwrap();
    let job = format!("\njobs.define('native-loop', async () => {{\n    __test.mark('native-loop')\n{code}\n}}, {{ attempts: 1 }})\n");
    std::fs::write(&index, source + &job).unwrap();
    let bundle = server_code::built_bundle(app.path()).await;
    let schema = server_code::compiled_schema(app.path()).await;
    let built = server_code::start_built_with(app, &schema, bundle, pool, jobs).await;
    let third = enqueue_work(&built, json!({ "name": "third", "gate": "third" }));
    requested(&built.pool, "wait:third", 1).await;
    let looped = built
        .server
        .database
        .enqueue_job(
            &origin(),
            ferrobase_data::NewJob {
                package: "notes".to_string(),
                name: "native-loop".to_string(),
                payload: "{}".to_string(),
                key: None,
                delay_ms: 0,
            },
            None,
        )
        .unwrap();
    requested(&built.pool, "mark:native-loop", 1).await;
    // The turn of the loop began before its mark: the timer moves past the end of that turn (its wall backstop of three
    // turn limits, ruling 17 of g88) and the grace of the watchdog, which then abandons the thread.
    built.timer.advance(Duration::from_millis(30) * 3 + ferrobase_js::THREAD_GRACE);
    built.pool.wake_limits_for_tests();
    counts(&built.pool, |counts| counts.abandoned == 1).await;
    let mut alice = connect(&built, "alice").await;
    if alice.write("w1", one("n1", "fine")).await["ok"] == true {
        println!("a client write committed");
    }
    enqueue_work(&built, json!({ "name": "second" }));
    idle(&built).await;
    if attempts_of(&built, "second") == [1] {
        println!("the second job ended well on the new thread");
    }
    let row: (String, i64, String) = built
        .server
        .database
        .read_for_tests(move |conn| {
            conn.query_row("SELECT state, attempts, error FROM _jobs WHERE id = ?1", [&looped], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
        })
        .unwrap();
    if row.0 == "failed" && row.1 == 1 && row.2.contains("runtime_thread_abandoned") {
        println!("the job is failed with runtime_thread_abandoned");
    }
    // The event of the watchdog comes with the end of the calls of the thread, which `idle` waited for.
    let abandoned = events(&log, "runtime_thread_abandoned");
    if abandoned.len() == 1 && abandoned[0].level == tracing::Level::ERROR {
        println!("one runtime_thread_abandoned");
    } else {
        println!("the events of the abandoned thread: {abandoned:?}");
    }
    let failed = events(&log, "job_attempt_failed");
    let of_third: Vec<&Event> = failed.iter().filter(|event| event.field("job_id") == Some(third.as_str())).collect();
    if of_third.len() == 1 && of_third[0].field("outcome") == Some("recreated") && of_third[0].field("reason") == Some("thread_abandoned") {
        println!("the third job has recreated thread_abandoned");
    }
}
