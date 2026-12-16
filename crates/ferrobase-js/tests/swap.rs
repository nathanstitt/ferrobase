//! The swap of the server code (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.6 and 11.5; plan 2, Task 7):
//! a new generation of write runtimes and shared threads, beside the old one until the calls of the old one end.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on a gate
//! that it opens, on a request that the pool recorded, on `Pool::wait_for_counts` or on `Jobs::idle()`. The pools run on
//! a held timer, and the jobs on a `TestClock`. `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookReply, NewJob, Options, Origin, PackageName, Schema, TestClock, Value,
};
use ferrobase_js::{Bundle, JobSettings, Jobs, Lease, Pool, PoolSettings};
use support::{
    CALL_MEMORY, MemoryTx, POOL_PRELUDE, TestTimer, before_create, call_on_thread, far, job_result, note, on_thread, pool_schema,
    pool_settings, seen, shared_settings, spawn_job, tokio_runtime, wait_for, within_guard,
};

/// A bundle of `POOL_PRELUDE` + `body` with the build id `build_id`.
fn generation(body: &str, build_id: &str) -> Bundle {
    Bundle::single(ferrobase_data::PackageName::parse("notes").unwrap(), format!("{POOL_PRELUDE}{body}"), None, build_id)
}

/// A pool of `body` with the build id `b1`, on a held timer.
fn start(body: &str, settings: PoolSettings) -> Arc<Pool> {
    match Pool::start_with_timer(generation(body, "b1"), Arc::new(pool_schema()), settings, TestTimer::held()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    }
}

/// The hook of bundle 1 in S1 and S3: it waits at the gate `held` (a request of the transaction server), then sets the
/// title `one`.
const HELD_ONE: &str = "hooks.before('notes/notes', 'create', async ({ record }) => { await __test.wait('held'); record.title = 'one' })
jobs.define('job', async () => { await __test.wait('job'); return 'one' })
";

/// Bundle 1 with no gate.
const ONE: &str = "hooks.before('notes/notes', 'create', ({ record }) => { record.title = 'one' })
jobs.define('job', () => 'one')
";

/// Bundle 2.
const TWO: &str = "hooks.before('notes/notes', 'create', ({ record }) => { record.title = 'two' })
jobs.define('job', () => 'two')
jobs.define('wait-two', async () => { await __test.wait('two'); return 'two' })
";

/// The title that a `before` hook of `lease` gives to a new note.
fn title_of(result: Result<HookReply, ferrobase_data::HookError>) -> Option<Value> {
    match result {
        Ok(HookReply::Record(record)) => record.get("title").cloned(),
        other => panic!("the hook gave {other:?}"),
    }
}

fn title(lease: &mut Lease) -> Option<Value> {
    title_of(ferrobase_data::HookSession::call(lease, before_create(note("n", "x")), &mut MemoryTx::default(), far()))
}

fn text(value: &str) -> Option<Value> {
    Some(Value::Text(value.to_string()))
}

/// S1.
#[test]
fn a_held_call_ends_on_the_old_generation_while_a_new_call_runs_the_new_code() {
    // Two write runtimes: the bundles have jobs, which need a server session (review 8 of 3a, item 3).
    let pool = start(HELD_ONE, pool_settings(2));
    assert_eq!(pool.generation(), (0, "b1".to_string()));
    let (seen_sender, seen_requests) = channel();
    let (tx, gate) = MemoryTx::with_gate("held");
    let held = call_on_thread(pool.lease().unwrap(), before_create(note("n1", "x")), tx.and_seen(seen_sender), far());
    assert_eq!(within_guard(&seen_requests, "the request of the held hook"), "wait:held");
    pool.swap(generation(TWO, "b2")).unwrap();
    assert_eq!(pool.generation(), (1, "b2".to_string()));
    let mut lease = pool.lease().unwrap();
    assert_eq!(title(&mut lease), text("two"), "a new call ran the old code");
    drop(lease);
    gate.send(()).unwrap();
    let (result, old, _) = within_guard(&held, "the end of the held hook");
    assert_eq!(title_of(result), text("one"), "the held call did not end on its generation");
    drop(old);
    wait_for(&pool, |counts| counts.old_write == 0);
}

/// S2: a throw at load, and a registration for a collection that the schema does not have. Mutation: `swap` makes the
/// new generation current before it checks the table → `generation()` is `(1, "b3")`.
#[test]
fn a_refused_bundle_changes_nothing() {
    let pool = start(ONE, pool_settings(2));
    let thrown = pool.swap(generation("throw new Error('the load fails')\n", "b2"));
    assert!(thrown.is_err(), "a bundle that throws at load was taken");
    let unknown = pool.swap(generation("hooks.before('notes/nothing', 'create', () => {})\n", "b3"));
    assert_eq!(unknown.as_ref().map_err(ferrobase_js::PoolError::code).err(), Some("registration"), "{unknown:?}");
    assert_eq!(pool.generation(), (0, "b1".to_string()));
    assert_eq!(title(&mut pool.lease().unwrap()), text("one"));
    let counts = pool.counts();
    assert_eq!((counts.old_write, counts.old_shared, counts.free_write), (0, 0, 2), "{counts:?}");
    // The twin: a good bundle is taken.
    pool.swap(generation(TWO, "b4")).unwrap();
    assert_eq!(pool.generation(), (1, "b4".to_string()));
    assert_eq!(title(&mut pool.lease().unwrap()), text("two"));
}

/// S3: a client session that waits for a write runtime, and a job that waits for a place, start on the generation that
/// is current when they start. Mutation: the waiting session takes a slot of the old generation → `one`.
#[test]
fn a_queued_call_starts_on_the_current_generation() {
    let runtime = tokio_runtime();
    let pool = start(HELD_ONE, shared_settings(1, 1));
    let (seen_sender, seen_requests) = channel();
    let (tx, gate) = MemoryTx::with_gate("held");
    let held = call_on_thread(pool.lease().unwrap(), before_create(note("n1", "x")), tx.and_seen(seen_sender), far());
    assert_eq!(within_guard(&seen_requests, "the request of the held hook"), "wait:held");
    // The second write runtime of generation 0 is held too: the next session waits in the queue.
    let other = pool.lease().unwrap();
    let waiter = pool.clone();
    let queued = on_thread(move || {
        let mut lease = waiter.lease().unwrap();
        title(&mut lease)
    });
    let held_job = spawn_job(&runtime, &pool, "job", Duration::from_secs(3600));
    seen(&pool, "wait:job");
    let queued_job = spawn_job(&runtime, &pool, "job", Duration::from_secs(3600));
    wait_for(&pool, |counts| counts.waiting_sessions == 1 && counts.waiting_calls == 1);
    pool.swap(generation(TWO, "b2")).unwrap();
    assert_eq!(within_guard(&queued, "the queued session"), text("two"));
    assert_eq!(job_result(&queued_job, "the queued job"), Ok("\"two\"".to_string()));
    gate.send(()).unwrap();
    assert_eq!(title_of(within_guard(&held, "the held hook").0), text("one"));
    drop(other);
    pool.open_for_tests("job");
    assert_eq!(job_result(&held_job, "the held job"), Ok("\"one\"".to_string()));
}

/// S4. Mutations: an old shared thread with a call is dropped at the swap → `old_shared` is 0 after the swap; a new
/// call can take a place of an old thread (`Threads::choose` does not skip it) → the new job `job` runs the old code,
/// which waits, and the test fails at the hang guard.
#[test]
fn an_old_thread_of_each_kind_ends_when_its_calls_end() {
    let runtime = tokio_runtime();
    let pool = start(HELD_ONE, shared_settings(1, 2));
    let (seen_sender, seen_requests) = channel();
    let (tx, gate) = MemoryTx::with_gate("held");
    let held = call_on_thread(pool.lease().unwrap(), before_create(note("n1", "x")), tx.and_seen(seen_sender), far());
    assert_eq!(within_guard(&seen_requests, "the request of the held hook"), "wait:held");
    let job = spawn_job(&runtime, &pool, "job", Duration::from_secs(3600));
    seen(&pool, "wait:job");
    pool.swap(generation(TWO, "b2")).unwrap();
    let counts = pool.counts();
    // The old write runtime with no lease ended at the swap; the new generation has two free.
    assert_eq!((counts.old_write, counts.old_shared, counts.free_write), (1, 1, 2), "{counts:?}");
    // The old thread has a free place and as few calls as the new one: a new call still takes the new thread.
    let waiting = spawn_job(&runtime, &pool, "wait-two", Duration::from_secs(3600));
    seen(&pool, "wait:two");
    let fresh = spawn_job(&runtime, &pool, "job", Duration::from_secs(3600));
    assert_eq!(job_result(&fresh, "a new job"), Ok("\"two\"".to_string()), "a new call took a place of the old thread");
    pool.open_for_tests("two");
    assert_eq!(job_result(&waiting, "the job that waits on the new thread"), Ok("\"two\"".to_string()));
    gate.send(()).unwrap();
    let (result, old, _) = within_guard(&held, "the held hook");
    assert_eq!(title_of(result), text("one"));
    drop(old);
    wait_for(&pool, |counts| counts.old_write == 0);
    assert_eq!(pool.counts().old_shared, 1, "the old shared thread ended before its last call");
    pool.open_for_tests("job");
    assert_eq!(job_result(&job, "the held job"), Ok("\"one\"".to_string()));
    wait_for(&pool, |counts| counts.old_shared == 0);
    let counts = pool.counts();
    assert_eq!((counts.free_write, counts.write_recreations, counts.shared_recreations), (2, 0, 0), "{counts:?}");
}

/// An old shared thread that ends before its last call (a panic in a primitive) ends its started call as a current
/// thread does, and is not started again. Mutation (run after review 6 of 3a): `thread_ended` and `load_slot` do not
/// read `old` → the slot gets a new thread: `the old thread was started again`, `shared_recreations` 1, not 0.
#[test]
fn an_old_thread_that_ends_early_is_not_started_again() {
    let runtime = tokio_runtime();
    let pool = start("jobs.define('boom', async () => { await __test.wait('boom'); __test.panic() })\n", shared_settings(1, 2));
    let boom = spawn_job(&runtime, &pool, "boom", Duration::from_secs(3600));
    seen(&pool, "wait:boom");
    pool.swap(generation(TWO, "b2")).unwrap();
    pool.open_for_tests("boom");
    assert_eq!(job_result(&boom, "the job of the old thread"), Err(ferrobase_js::CallError::Recreated("panic")));
    wait_for(&pool, |counts| counts.old_shared == 0);
    let fresh = spawn_job(&runtime, &pool, "job", Duration::from_secs(3600));
    assert_eq!(job_result(&fresh, "a new job"), Ok("\"two\"".to_string()));
    assert_eq!(pool.counts().shared_recreations, 0, "the old thread was started again");
}

/// Bundle 1 of the tests of a job whose old thread ends before it starts: `panic` blocks the one shared thread at the
/// gate `g` and then panics; `a` is the job at index 1 of this table.
const PANIC_ONE: &str = "jobs.define('panic', () => { __test.block('g'); __test.panic() })
jobs.define('a', () => 'one-a')
";

/// Makes the job `a` a call that its thread of generation 0 ends before it starts, holds it after the drop of its
/// place, swaps to `next`, and lets it go on: the result of `a`.
fn a_job_put_back_across_a_swap(next: &str) -> Result<String, ferrobase_js::CallError> {
    let runtime = tokio_runtime();
    let pool = start(PANIC_ONE, shared_settings(1, 2));
    pool.hold_requeue_for_tests(true);
    let gate = pool.shared_gate_for_tests(0, "g");
    let x = spawn_job(&runtime, &pool, "panic", Duration::from_secs(3600));
    seen(&pool, "block:g");
    let a = spawn_job(&runtime, &pool, "a", Duration::from_secs(3600));
    wait_for(&pool, |counts| counts.shared_calls == 2);
    gate.send(()).unwrap();
    assert_eq!(job_result(&x, "X"), Err(ferrobase_js::CallError::Recreated("panic")));
    support::wait_for_shared(&pool, |counts| counts.held_requeues == 1);
    wait_for(&pool, |counts| counts.shared_recreations == 1);
    pool.swap(generation(next, "b2")).unwrap();
    pool.hold_requeue_for_tests(false);
    job_result(&a, "A")
}

/// Task 8 follow-up (a latent defect): a job whose thread of an old generation ended before it started runs on the
/// current generation by its name, never by the index of the old table. In bundle 2 index 1 is `x`. Red before the fix:
/// `two-x`. Mutation: the attempt takes the index of the first place's table → `two-x`.
#[test]
fn a_job_put_back_after_a_swap_runs_its_own_function_on_the_new_generation() {
    let next = "jobs.define('b', () => 'two-b')
jobs.define('x', () => 'two-x')
jobs.define('a', () => 'two-a')
";
    assert_eq!(a_job_put_back_across_a_swap(next), Ok("\"two-a\"".to_string()));
}

/// The twin: a new generation with no job `a` fails the job with `UnknownJob`, which names it; it never runs another
/// function. Red before the fix: `two-x`.
#[test]
fn a_job_put_back_after_a_swap_whose_name_the_new_generation_lacks_fails() {
    let next = "jobs.define('b', () => 'two-b')
jobs.define('x', () => 'two-x')
";
    assert_eq!(a_job_put_back_across_a_swap(next), Err(ferrobase_js::CallError::UnknownJob("a".to_string())));
}

/// Review 7 of 3a, item 1: a swap leaves no slot and no generation behind. After 100 swaps, each with its old
/// runtimes ended, the pool keeps the slots of one generation and at most 2 generations (a hold of the last one can
/// still end). Red before the fix: `101 generations are kept`. Mutation: an old shared slot whose thread ended stays in
/// its map (`Slots::forget_done` keeps each slot) → `101 generations are kept`.
#[test]
fn a_hundred_swaps_keep_no_old_slot_and_no_old_generation() {
    let pool = start(ONE, shared_settings(1, 2));
    for number in 1..=100 {
        pool.swap(generation(TWO, &format!("b{number}"))).unwrap();
        wait_for(&pool, |counts| counts.old_write == 0 && counts.old_shared == 0);
    }
    let (generations, write, shared) = pool.kept_for_tests();
    assert!(generations <= 2, "{generations} generations are kept");
    assert_eq!((write, shared), (2, 1), "the slots of old generations are kept");
    assert_eq!(title(&mut pool.lease().unwrap()), text("two"));
}

/// Review 7 of 3a, item 3: when the lease of an old write runtime ends, its runtime thread is dropped on a helper
/// thread, as `Place::drop` does: never on the thread that ends the lease (the writer, for a client batch). Red before
/// the fix: the drop ran on `the-writer`. Mutation: `Lease::drop` drops the thread in place → `the-writer`.
#[test]
fn the_runtime_of_an_old_lease_is_dropped_on_a_helper_thread() {
    let pool = start(ONE, pool_settings(2));
    let witness = pool.write_drop_witness_for_tests(0);
    let (go, wait) = channel::<()>();
    let (held, leased) = channel::<()>();
    let lease = pool.lease().unwrap();
    let writer = std::thread::Builder::new()
        .name("the-writer".to_string())
        .spawn(move || {
            held.send(()).unwrap();
            wait.recv().unwrap();
            drop(lease);
        })
        .unwrap();
    within_guard(&leased, "the lease on the writer thread");
    pool.swap(generation(TWO, "b2")).unwrap();
    go.send(()).unwrap();
    writer.join().unwrap();
    assert_eq!(within_guard(&witness, "the drop of the old write runtime"), "ferrobase-js-drop");
    wait_for(&pool, |counts| counts.old_write == 0);
}

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "results": {
            "fields": {
                "name": { "type": "text", "required": true },
                "attempt": { "type": "int", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { hooks, jobs, db } from 'ferrobase:server'\n";

/// The time of the job clock at the start of each test: 2026-01-01, in ms.
const START_MS: i64 = 1_767_225_600_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// A database, a pool of `code` (build id `b1`) attached to it, and the job runner with one job at a time.
struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    clock: TestClock,
}

impl Server {
    fn start(code: &str) -> Server {
        Server::with_places(code, 8)
    }

    /// A server whose one shared thread has `places` places.
    fn with_places(code: &str, places: usize) -> Server {
        let timer = TestTimer::held();
        let settings = PoolSettings {
            write_runtimes: 2,
            server_sessions: 1,
            shared_threads: 1,
            shared_call_memory_bytes: CALL_MEMORY,
            shared_thread_memory_bytes: places * CALL_MEMORY,
            ..PoolSettings::default()
        };
        let bundle = Bundle::single(ferrobase_data::PackageName::parse("notes").unwrap(), format!("{PRELUDE}{code}"), None, "b1");
        let pool = Pool::start_with_timer(bundle, Arc::new(schema()), settings.clone(), timer.clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let clock = TestClock::at(START_MS);
        let job_settings = JobSettings { concurrency: 1, ..JobSettings::for_pool(&settings) };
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
        let db = Arc::new(db);
        pool.attach(db.clone());
        let jobs = Jobs::start(pool.clone(), db.clone(), job_settings).unwrap();
        Server { _dir: dir, db, pool, jobs, clock }
    }

    fn swap(&self, code: &str, build_id: &str) {
        let bundle = Bundle::single(ferrobase_data::PackageName::parse("notes").unwrap(), format!("{PRELUDE}{code}"), None, build_id);
        self.pool.swap(bundle).unwrap();
    }

    fn enqueue(&self, name: &str) {
        let origin = Origin { request_id: "swap-test".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
        let job = NewJob { package: "notes".to_string(), name: name.to_string(), payload: "{}".to_string(), key: None, delay_ms: 0 };
        self.db.enqueue_job(&origin, job, None).unwrap();
    }

    /// A write of a note with no session (the bundles of these tests have no `before` hook when they write).
    fn insert_note(&self, title: &str) {
        let row = [
            ("id".to_string(), Value::Text(ferrobase_data::test_id(title))),
            ("title".to_string(), Value::Text(title.to_string())),
            ("owner".to_string(), Value::Text("x".to_string())),
        ]
        .into();
        let op = ferrobase_data::Op::Insert { collection: CollectionName::parse("notes/notes").unwrap(), row };
        let origin = Origin { request_id: "swap-write".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
        self.db.write_keyed_with(&Authority::Full, origin, None, vec![op], None).unwrap();
    }

    async fn settled(&self) {
        if tokio::time::timeout(support::HANG_GUARD, self.pool.settled()).await.is_err() {
            panic!("the after runs did not settle in {:?}; counts {:?}", support::HANG_GUARD, self.pool.counts());
        }
    }

    async fn idle(&self) {
        if tokio::time::timeout(support::HANG_GUARD, self.jobs.idle()).await.is_err() {
            panic!("the jobs did not become idle in {:?}", support::HANG_GUARD);
        }
    }

    /// The text field `field` of each row of `collection`, sorted.
    fn texts(&self, collection: &str, field: &str) -> Vec<String> {
        let collection = CollectionName::parse(collection).unwrap();
        let mut texts: Vec<String> = self
            .db
            .find_records(&Authority::Full, &collection, None, &[], None)
            .unwrap()
            .into_iter()
            .filter_map(|row| match row.get(field) {
                Some(Value::Text(text)) => Some(text.clone()),
                _ => None,
            })
            .collect();
        texts.sort();
        texts
    }
}

/// S6 (spec 11.5): a running job ends on its old generation; the job that waits in the table and the retry of the job
/// run on the current one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_job_runs_on_the_new_generation_and_a_retry_too() {
    let server = Server::start(
        "jobs.define('a', async ({ job }) => {
    await __test.wait('held')
    await db.create('notes/results', { name: 'a-one', attempt: job.attempt }, { key: `a-one-of-attempt-${job.attempt}` })
    throw new Error('again')
})
jobs.define('b', async ({ job }) => { await db.create('notes/results', { name: 'b-one', attempt: job.attempt }) })
",
    );
    server.enqueue("a");
    seen(&server.pool, "wait:held");
    server.enqueue("b");
    server.swap(
        "jobs.define('a', async ({ job }) => { await db.create('notes/results', { name: 'a-two', attempt: job.attempt }) })
jobs.define('b', async ({ job }) => { await db.create('notes/results', { name: 'b-two', attempt: job.attempt }) })
",
        "b2",
    );
    server.pool.open_for_tests("held");
    server.idle().await;
    assert_eq!(server.texts("notes/results", "name"), ["a-one", "b-two"]);
    server.clock.advance(Duration::from_secs(10));
    server.idle().await;
    assert_eq!(server.texts("notes/results", "name"), ["a-one", "a-two", "b-two"]);
    server.pool.wait_for_counts(|counts| counts.old_shared == 0);
}

/// Review 7 of 3a, item 2: a job takes its generation after its claim, from the generation that is current then. The
/// runner holds after the claim; the test swaps, then lets it go on: the job runs the new code. Red before the fix (the
/// runner took its place, and so its generation, before the claim): `a-one`. Mutation: the runner keeps the place of a
/// generation that is no longer current → `a-one`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_starts_after_the_swap_runs_the_new_code() {
    let server = Server::start("jobs.define('a', async () => { await db.create('notes/results', { name: 'a-one' }) })\n");
    server.jobs.hold_claims_for_tests();
    server.enqueue("a");
    server.jobs.held_claims_for_tests(1).await;
    server.swap("jobs.define('a', async () => { await db.create('notes/results', { name: 'a-two' }) })\n", "b2");
    server.jobs.release_claims_for_tests();
    server.idle().await;
    assert_eq!(server.texts("notes/results", "name"), ["a-two"]);
    server.pool.wait_for_counts(|counts| counts.old_shared == 0);
}

/// S7 (spec 7.6; spec 18.1, Q25): a write of a job of the old code runs the hooks of the current code. Mutation (run
/// after review 6 of 3a): `Pool::server_session` reads the table of generation 0, not the current one → the old table
/// has no hook on `notes/notes`, so the write takes no session: the title is `job`, not `two`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_of_the_old_generation_runs_the_hooks_of_the_current_generation() {
    let server = Server::start(
        "jobs.define('make', async () => {
    await __test.wait('held')
    await db.create('notes/notes', { title: 'job', owner: 'x' })
})
",
    );
    server.enqueue("make");
    seen(&server.pool, "wait:held");
    server.swap(
        "hooks.before('notes/notes', 'create', ({ record }) => { record.title = 'two' })
jobs.define('make', () => {})
",
        "b2",
    );
    server.pool.open_for_tests("held");
    server.idle().await;
    assert_eq!(server.texts("notes/notes", "title"), ["two"]);
}

/// Bundle 2 of the `after` tests: two other `after` hooks.
const AFTER_TWO: &str = "hooks.after('notes/notes', 'create', async () => { await db.create('notes/results', { name: 'after-two-a' }) })
jobs.define('hold', () => {})
jobs.define('boom', () => {})
hooks.after('notes/notes', 'create', async () => { await db.create('notes/results', { name: 'after-two-b' }) })
";

/// S8 (the ruling after review 6 of 3a: an `after` run keeps the generation of its commit to its end): the runs that
/// wait in the backlog at the swap run the `after` hooks of the old generation, on its old thread, which lives until
/// they end. Red before the ruling (the runs were named again by the table of the new generation): `after-two-a`,
/// `after-two-b`. Mutation: an old thread ends with its last call although runs of its generation wait (`Place::drop`
/// and `retire_and_add` do not read the holds) → no row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_runs_that_wait_at_the_swap_run_the_after_hooks_of_their_commit() {
    let server = Server::with_places(
        "jobs.define('hold', async () => { await __test.wait('held') })
hooks.after('notes/notes', 'create', async () => { await db.create('notes/results', { name: 'after-one-a' }) })
hooks.after('notes/notes', 'create', async () => { await db.create('notes/results', { name: 'after-one-b' }) })
",
        1,
    );
    server.enqueue("hold");
    seen(&server.pool, "wait:held");
    server.insert_note("n1");
    server.pool.wait_for_counts(|counts| counts.after_queued == 2);
    server.swap(AFTER_TWO, "b2");
    server.pool.open_for_tests("held");
    server.settled().await;
    server.idle().await;
    assert_eq!(server.texts("notes/results", "name"), ["after-one-a", "after-one-b"]);
    server.pool.wait_for_counts(|counts| counts.old_shared == 0);
}

/// S8b: a change with two `after` hooks, the first held in its run at the swap and the second in the backlog: the two
/// runs of the change run the old hooks, never one old and one new. Red before the ruling: `after-one-a`,
/// `after-two-b`. Mutation: as S8 → only `after-one-a`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_after_runs_of_one_change_never_mix_two_generations() {
    let server = Server::with_places(
        "jobs.define('hold', () => {})
hooks.after('notes/notes', 'create', async () => { await __test.wait('first'); await db.create('notes/results', { name: 'after-one-a' }) })
hooks.after('notes/notes', 'create', async () => { await db.create('notes/results', { name: 'after-one-b' }) })
",
        1,
    );
    server.insert_note("n1");
    seen(&server.pool, "wait:first");
    server.pool.wait_for_counts(|counts| counts.after_running == 1 && counts.after_queued == 1);
    server.swap(AFTER_TWO, "b2");
    server.pool.open_for_tests("first");
    server.settled().await;
    assert_eq!(server.texts("notes/results", "name"), ["after-one-a", "after-one-b"]);
    server.pool.wait_for_counts(|counts| counts.old_shared == 0);
}

/// S8c: a write whose `before` hook runs on a write runtime of the old generation and that commits after the swap fires
/// the `after` hooks of the old generation (the generation of the commit's session), and the old shared thread waits
/// for that run. Mutation: the listener takes the current generation, not `Commit::generation` → `after-two-a`,
/// `after-two-b`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_of_an_old_session_after_the_swap_runs_the_old_after_hooks() {
    let server = Server::with_places(
        "jobs.define('make', async () => { await db.create('notes/notes', { title: 'job', owner: 'x' }) })
hooks.before('notes/notes', 'create', async () => { await __test.wait('write') })
hooks.after('notes/notes', 'create', async () => { await db.create('notes/results', { name: 'after-one' }) })
",
        2,
    );
    server.pool.gate_hooks_for_tests("write");
    server.enqueue("make");
    seen(&server.pool, "wait:write");
    server.swap(AFTER_TWO, "b2");
    server.pool.open_for_tests("write");
    server.idle().await;
    server.settled().await;
    assert_eq!(server.texts("notes/results", "name"), ["after-one"]);
    server.pool.wait_for_counts(|counts| counts.old_shared == 0 && counts.old_write == 0);
}

/// S8d: an old thread that ends before the runs of its generation that wait (a panic in a primitive): those runs are
/// lost, as runs whose thread ended, and never run the new hooks; the pool settles, and a new commit runs the new
/// hooks. Red before the ruling (the run went to a current thread with the new hooks): `after-two-a`, `after-two-b`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_waiting_after_runs_of_an_old_thread_that_ended_are_lost() {
    let server = Server::with_places(
        "jobs.define('boom', async () => { await __test.wait('boom'); __test.panic() })
hooks.after('notes/notes', 'create', async () => { await db.create('notes/results', { name: 'after-one' }) })
",
        1,
    );
    server.enqueue("boom");
    seen(&server.pool, "wait:boom");
    server.insert_note("n1");
    server.pool.wait_for_counts(|counts| counts.after_queued == 1);
    server.swap(AFTER_TWO, "b2");
    server.pool.open_for_tests("boom");
    server.settled().await;
    server.pool.wait_for_counts(|counts| counts.old_shared == 0);
    assert_eq!(server.texts("notes/results", "name"), Vec::<String>::new());
    // The twin: a commit after the swap runs the new hooks.
    server.insert_note("n2");
    server.settled().await;
    assert_eq!(server.texts("notes/results", "name"), ["after-two-a", "after-two-b"]);
}

/// Review 8 of 3a, item 5: the runs of the current generation never wait behind a run of an old generation that has no
/// free place. The old thread's one place is held by a job; its `after` run waits; after the swap a new commit's runs
/// end on the new thread while the old run still waits, which then ends on its own thread when the job ends. Red before
/// the fix (one queue for all generations): the new runs stay queued behind it (`wait_for_counts` fails, queued 3).
/// Mutation: the dispatcher serves the generations one after the other, in the order of their first run → queued 3.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn current_after_runs_never_wait_behind_an_old_run_with_no_place() {
    let server = Server::with_places(
        "jobs.define('hold', async () => { await __test.wait('held') })
hooks.after('notes/notes', 'create', async () => { await db.create('notes/results', { name: 'after-one' }) })
",
        1,
    );
    server.enqueue("hold");
    seen(&server.pool, "wait:held");
    server.insert_note("n1");
    server.pool.wait_for_counts(|counts| counts.after_queued == 1);
    server.swap(AFTER_TWO, "b2");
    server.insert_note("n2");
    server.pool.wait_for_counts(|counts| counts.after_queued == 1 && counts.after_running == 0);
    assert_eq!(server.texts("notes/results", "name"), ["after-two-a", "after-two-b"]);
    server.pool.open_for_tests("held");
    server.settled().await;
    server.idle().await;
    assert_eq!(server.texts("notes/results", "name"), ["after-one", "after-two-a", "after-two-b"]);
    server.pool.wait_for_counts(|counts| counts.old_shared == 0);
}
