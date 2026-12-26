//! The tests of the pool model (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.8 and 16.1; plan 2, Task 10),
//! against the real `Pool`. They are the tests of the harness `examples/pool_model/` (plan 1, Task 1) written again for
//! the real API, and the harness is removed. Subject 4 (a cut call ends no other call) and subject 5 (a cut call runs no
//! JS, makes no request, and frees the writer after one statement at most) for the hybrid: write runtimes for the hooks of
//! client writes, and shared threads with a runtime for each call for `after` runs and jobs.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The limits of the calls
//! and of the hooks are held by a `TestTimer` that only the test moves; the jobs have a `TestClock`. A test waits on a
//! request that the pool recorded, on a count of the pool, on `Jobs::idle()` (of the job runner or of the after
//! runner) or `Jobs::ended_for_tests`. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookLimits, NewJob, Op, Options, Origin, PackageName, Schema, ServerCode, TestClock,
    User, Value, WriteError, Written, test_id,
};
use ferrobase_js::{JobSettings, Jobs, Pool, PoolCounts, PoolSettings};
use ferrobase_testlog::{Capturing, Event};
use serde_json::json;
use support::{CALL_MEMORY, HANG_GUARD, TestTimer, bundle, on_thread};

// The helpers of the support module block the thread that calls them. A test that waits on the job runner must not block a
// worker of its tokio runtime, so each wait gives its worker up first.
fn seen(pool: &Arc<Pool>, text: &str) {
    tokio::task::block_in_place(|| support::seen(pool, text));
}

fn wait_for(pool: &Arc<Pool>, done: impl Fn(&PoolCounts) -> bool + Send + 'static) {
    tokio::task::block_in_place(|| support::wait_for(pool, done));
}

fn within_guard<T>(receiver: &Receiver<T>, what: &str) -> T {
    tokio::task::block_in_place(|| support::within_guard(receiver, what))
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

/// The server code of the tests. A hook acts on the title of a note, a job on its payload.
const CODE: &str = "import { hooks, jobs, log } from 'ferrobase:server'
const fill = () => { const a = []; for (let i = 0; i < 2000000; i++) a.push({ i }); throw new Error('the memory limit did not end the call') }
hooks.before('notes/notes', 'create', async ({ record, db }) => {
    const title = record.title
    if (title.startsWith('gate:')) await __test.wait(title.slice(5))
    if (title === 'loop') { __test.mark('hook-loop'); for (;;) {} }
    if (title === 'fill') { __test.mark('hook-fill'); await __test.wait('hook-cut'); fill() }
    if (title === 'never') { __test.mark('hook-never'); await __test.wait('hook-cut'); await new Promise(() => {}) }
    if (title === 'panic') { __test.mark('hook-panic'); await __test.wait('hook-cut'); __test.panic() }
    if (title === 'left') { __test.wait('left').then(() => { __test.mark('left-behind'); log.info('left', 'left-behind') }) }
    if (title === 'writer-scope') { for (let i = 0; ; i++) { __test.mark(`ws:${i}`); await db.create('notes/results', { name: `ws${i}` }) } }
})
hooks.after('notes/notes', 'create', async ({ record, db }) => {
    if (record.title.startsWith('after:')) {
        await __test.wait(record.title.slice(6))
        await db.create('notes/results', { name: record.title })
    }
})
jobs.define('work', async ({ payload, job, db }) => {
    const spec = payload
    const first = job.attempt === 1
    __test.mark(`ran:${spec.name}`)
    if (first && spec.gate) await __test.wait(spec.gate)
    if (first && spec.then === 'loop') { __test.mark(`loop:${spec.name}`); for (;;) {} }
    if (first && spec.then === 'fill') fill()
    if (first && spec.then === 'never') await new Promise(() => {})
    if (first && spec.then === 'panic') __test.panic()
    if (first && spec.then === 'txloop') {
        await db.transaction(async (tx) => {
            for (let i = 0; ; i++) {
                __test.mark(`tx:${i}`)
                if (i === 3) { __test.block('tx-turn'); await __test.wait('tx-cut') }
                await tx.create('notes/results', { name: `tx${i}` })
            }
        })
    }
    if (spec.then === 'tx') {
        await db.transaction(async (tx) => { await tx.create('notes/notes', { id: spec.note, title: spec.name, owner: spec.owner }) })
    }
    await db.create('notes/results', { name: spec.name, attempt: job.attempt })
})
jobs.define('cutter', async () => {
    __test.mark('cutter')
    __test.block('cutter-turn')
    __test.wait('cut').then(() => { __test.mark('pending-after-cut'); log.info('cut', 'pending-after-cut') })
    ;(async () => { for (;;) { await __test.wait('cut'); __test.mark('loop-after-cut'); log.info('cut', 'loop-after-cut') } })()
    await new Promise(() => {})
})
jobs.define('left-behind', async ({ db }) => {
    __test.wait('left').then(async () => { __test.mark('left-behind'); await db.create('notes/results', { name: 'left-behind' }) })
})
";

/// The time of the job clock at the start of each test: 2026-01-01, in ms.
const START_MS: i64 = 1_767_225_600_000;

/// The limit of the hooks of a client write in the tests that cut a hook.
const HOOK_LIMIT: Duration = Duration::from_secs(1);

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn results() -> CollectionName {
    CollectionName::parse("notes/results").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn insert_note(id: &str, title: &str) -> Op {
    Op::Insert {
        collection: notes(),
        row: [("id".to_string(), text(&test_id(id))), ("title".to_string(), text(title)), ("owner".to_string(), text(&test_id("alice")))]
            .into(),
    }
}

/// The pool of the tests: eight write runtimes (two for server sessions), one shared thread of eight places, a turn limit
/// of 30 ms and the limit of a call that is the default (10 s).
fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 8,
        server_sessions: 2,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: support::thread_memory(8),
        turn_limit: Duration::from_millis(30),
        after_calls: 8,
        ..PoolSettings::default()
    }
}

/// A server of a test: the database, the pool and the job runner (concurrency 9), on one held timer.
struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    jobs: Arc<Jobs>,
    after: Arc<Jobs>,
    clock: TestClock,
    timer: Arc<TestTimer>,
    logs: Capturing,
}

fn server() -> Server {
    server_with(settings(), HookLimits { record: Duration::from_secs(3600), ..HookLimits::default() })
}

fn server_with(pool_settings: PoolSettings, hook_limits: HookLimits) -> Server {
    let logs = Capturing::start();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(CODE), Arc::new(schema()), pool_settings.clone(), timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        hook_limits: HookLimits {
            commit: Duration::from_secs(3600),
            transaction: Duration::from_secs(3600),
            db_transaction: Duration::from_secs(3600),
            guard: Duration::from_secs(3600),
            // The moves of the clock end calls of jobs (10 s and more) while client hooks wait: no hook limit ends them.
            wall: Duration::from_secs(3600),
            ..hook_limits
        },
        clock: Arc::new(clock.clone()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    pool.hold_limits_for_tests();
    let job_settings = JobSettings { concurrency: 9, ..JobSettings::for_pool(&pool_settings) };
    let jobs = Jobs::start(pool.clone(), db.clone(), job_settings).unwrap();
    let after = support::after_runner(&pool, &db);
    Server { _dir: dir, db, pool, jobs, after, clock, timer, logs }
}

type Sent = Receiver<Result<Written, WriteError>>;

/// A client write of alice with the request id `request_id`, as the sync server makes it: the session, the guards, then the
/// write.
fn write(pool: &Arc<Pool>, db: &Database, request_id: &str, ops: Vec<Op>) -> Result<Written, WriteError> {
    let user = alice();
    let mut session = pool.session(&ops).map_err(|_| WriteError::Busy)?;
    let origin = Origin::client(request_id.to_string(), user.clone());
    if let Some(session) = session.as_mut() {
        let old = vec![None; ops.len()];
        pool.guard(session.as_mut(), &user, &origin, &ops, &old)?;
    }
    db.write_keyed_with(&Authority::User(user), origin, None, ops, session)
}

impl Server {
    /// `write` on a new thread, which sends its events to the capture.
    fn send_write(&self, id: &str, title: &str) -> Sent {
        let (pool, db, id, title) = (self.pool.clone(), self.db.clone(), id.to_string(), title.to_string());
        let dispatch = self.logs.dispatch().clone();
        on_thread(move || tracing::dispatcher::with_default(&dispatch, || write(&pool, &db, &id, vec![insert_note(&id, &title)])))
    }

    fn enqueue(&self, name: &str, spec: serde_json::Value) -> String {
        let origin = Origin::new("pool-model".to_string(), None);
        let job = NewJob { package: "notes".to_string(), name: name.to_string(), payload: spec.to_string(), key: None, delay_ms: 0 };
        self.db.enqueue_job(&origin, job, None).unwrap()
    }

    fn work(&self, spec: serde_json::Value) -> String {
        self.enqueue("work", spec)
    }

    async fn settle(&self) {
        if tokio::time::timeout(HANG_GUARD, self.after.idle()).await.is_err() {
            panic!("the after runs did not settle in {HANG_GUARD:?}; counts {:?}", self.pool.counts());
        }
    }

    async fn idle(&self) {
        if tokio::time::timeout(HANG_GUARD, self.jobs.idle()).await.is_err() {
            panic!("the jobs did not become idle in {HANG_GUARD:?}");
        }
    }

    async fn jobs_ended(&self, count: u64) {
        if tokio::time::timeout(HANG_GUARD, self.jobs.ended_for_tests(count)).await.is_err() {
            panic!("{count} runs did not end in {HANG_GUARD:?}; counts {:?}", self.pool.counts());
        }
    }

    fn marks(&self, text: &str) -> usize {
        self.pool.requests_for_tests().iter().filter(|seen| *seen == text).count()
    }

    fn events(&self, name: &str) -> Vec<Event> {
        self.logs.all().into_iter().filter(|event| event.is(name) || event.field("event") == Some(name)).collect()
    }

    /// The names of the result rows, sorted.
    fn result_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .db
            .find_records(&Authority::Full, &results(), None, &[], None)
            .unwrap()
            .into_iter()
            .filter_map(|row| match row.get("name") {
                Some(Value::Text(name)) => Some(name.clone()),
                _ => None,
            })
            .collect();
        names.sort_unstable();
        names
    }

    /// The attempts that the result rows named `name` recorded.
    fn attempts_of(&self, name: &str) -> Vec<i64> {
        self.db
            .find_records(&Authority::Full, &results(), None, &[], None)
            .unwrap()
            .into_iter()
            .filter(|row| row.get("name") == Some(&text(name)))
            .filter_map(|row| match row.get("attempt") {
                Some(Value::Int(attempt)) => Some(*attempt),
                _ => None,
            })
            .collect()
    }

    fn note_count(&self) -> usize {
        self.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap().len()
    }
}

fn committed(sent: &Sent, what: &str) -> Written {
    match within_guard(sent, what) {
        Ok(written) => written,
        Err(error) => panic!("{what} did not commit: {error:?}"),
    }
}

/// Each place of the shared thread is taken, and a write session still gets its runtime at once and commits.
///
/// Mutation: a client write takes a place of the shared thread (or waits for the queue of the places) → the write does not
/// commit while the places are full: the hang guard ends the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_session_gets_its_runtime_while_the_shared_runtimes_are_full() {
    let server = server();
    for index in 0..8 {
        server.work(json!({ "name": format!("full{index}"), "gate": format!("full{index}") }));
    }
    for index in 0..8 {
        seen(&server.pool, &format!("wait:full{index}"));
    }
    server.work(json!({ "name": "ninth" }));
    wait_for(&server.pool, |counts| counts.shared_calls == 8 && counts.waiting_calls == 1);
    let sent = server.send_write("w1", "plain");
    committed(&sent, "the client write while each place is taken");
    assert_eq!(server.note_count(), 1);
    for index in 0..8 {
        server.pool.open_for_tests(&format!("full{index}"));
    }
    server.idle().await;
    assert_eq!(server.attempts_of("ninth"), [1], "the call that waited for a place ran when one was free");
}

/// A loop on a shared thread holds the one thread: the other call of the thread does not run until the turn limit ends the
/// loop. A write session commits while the loop runs, and nothing rolls back.
///
/// Mutation: the interrupt handler reads no end of the turn → the loop never ends: the hang guard ends the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_loop_on_a_shared_thread_holds_the_calls_of_that_thread_and_no_write_session() {
    let server = server();
    server.work(json!({ "name": "looper", "gate": "looper", "then": "loop" }));
    seen(&server.pool, "wait:looper");
    server.pool.open_for_tests("looper");
    seen(&server.pool, "mark:loop:looper");
    server.work(json!({ "name": "other" }));
    let sent = server.send_write("w1", "plain");
    committed(&sent, "the client write while the loop runs");
    assert_eq!(server.marks("mark:ran:other"), 0, "the other call of the thread did not run while the loop held it");
    // Past the turn limit (30 ms), and below the grace of the thread (2 s): the interrupt ends the loop.
    server.timer.advance(Duration::from_millis(100));
    server.jobs_ended(2).await;
    server.clock.advance(Duration::from_secs(10));
    server.idle().await;
    assert_eq!(server.attempts_of("other"), [1], "the other call ran after the loop ended");
    let failed = server.events("job_attempt_failed");
    assert_eq!((failed.len(), failed[0].field("outcome"), failed[0].field("reason")), (1, Some("timeout"), Some("turn")));
    let counts = server.pool.counts();
    assert_eq!((counts.write_recreations, counts.shared_recreations), (0, 0));
}

/// The memory limit of a call ends only that call. Another job of the thread and a client write that waits at the gate of
/// its hook go on and end well.
///
/// Mutation: the memory limit ends each started call of the thread → the job X has `attempt` 2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_memory_limit_of_a_call_ends_only_that_call_and_no_write_session() {
    let server = server();
    // A claim needs the writer, which the held hook holds: the jobs start before the client write.
    server.work(json!({ "name": "x", "gate": "x" }));
    seen(&server.pool, "wait:x");
    server.work(json!({ "name": "filler", "gate": "filler", "then": "fill" }));
    seen(&server.pool, "wait:filler");
    server.pool.gate_hooks_for_tests("held");
    let held = server.send_write("held", "gate:held");
    seen(&server.pool, "wait:held");
    server.pool.open_for_tests("filler");
    // The end of the job needs the writer too: wait for the free place of the cut call.
    wait_for(&server.pool, |counts| counts.shared_calls == 1);
    server.pool.open_for_tests("x");
    server.pool.open_for_tests("held");
    committed(&held, "the held client write");
    server.jobs_ended(2).await;
    let failed = server.events("job_attempt_failed");
    assert_eq!((failed.len(), failed[0].field("outcome")), (1, Some("out_of_memory")), "{failed:?}");
    server.clock.advance(Duration::from_secs(10));
    server.idle().await;
    assert_eq!((server.attempts_of("x"), server.attempts_of("filler")), (vec![1], vec![2]));
    let counts = server.pool.counts();
    assert_eq!((counts.write_recreations, counts.shared_recreations), (0, 0));
}

/// Subject 5, criterion 1: a call that waits past its limit is cut, and its runtime is dropped. The call has a pending job
/// (a promise reaction on a request) and an async loop. When the gate opens after the cut, no request and no log event of
/// the call comes, not in the next call of the thread either.
///
/// Mutation: the cut call keeps its runtime (the runtime is not dropped at the end of the call) → the gate wakes the
/// loop, and `loop-after-cut` is a request of the log. The test moves the timer while the first turn runs (after
/// `mark:cutter`, before `wait:cut`) → the watchdog abandons the thread: `abandoned` is 1, and the next call can end
/// `recreated`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn criterion_1_a_cut_call_runs_no_js() {
    let server = server();
    // The first turn of the cutter waits at this gate after its mark: a slow thread, in each run. A mark goes out during
    // the turn, but the requests of a turn go out after its end: the test moves the timer only after `wait:cut`. Moved
    // past the grace of a thread (2 s) while the turn runs, the timer makes the turn stuck, and the watchdog abandons
    // the thread with each call on it.
    let first_turn = server.pool.shared_gate_for_tests(0, "cutter-turn");
    server.enqueue("cutter", json!({}));
    seen(&server.pool, "mark:cutter");
    first_turn.send(()).unwrap();
    seen(&server.pool, "wait:cut");
    server.pool.wake_limits_for_tests();
    // Past the wall backstop of the limit of a call (30 s): the call waits off the CPU (ruling 14 of g88).
    server.timer.advance(Duration::from_secs(31));
    server.pool.wake_limits_for_tests();
    server.jobs_ended(1).await;
    assert_eq!(server.events("job_attempt_failed")[0].field("outcome"), Some("timeout"));
    server.pool.open_for_tests("cut");
    server.work(json!({ "name": "next" }));
    // The retry of the cutter is not due: `idle` ends when the next call ended.
    server.idle().await;
    assert_eq!(server.pool.counts().abandoned, 0, "the cut of a call that waits abandons no thread");
    assert_eq!(server.attempts_of("next"), [1]);
    let after_cut = server.pool.requests_for_tests().into_iter().filter(|seen| seen.ends_with("after-cut")).collect::<Vec<_>>();
    assert!(after_cut.is_empty(), "the cut call made requests after the cut: {after_cut:?}");
    let logged: Vec<Event> = server.logs.all().into_iter().filter(|event| event.message.ends_with("after-cut")).collect();
    assert!(logged.is_empty(), "the cut call logged after the cut: {logged:?}");
}

/// Subject 5, state 5: a call that ends and leaves work behind (a reaction that its gate wakes later). The work makes no
/// database request after the end of its call.
///
/// Mutation: the runtime of an ended call is kept → the gate runs the work, and the row `left-behind` is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn criterion_1_work_left_behind_on_a_shared_runtime() {
    let server = server();
    server.enqueue("left-behind", json!({}));
    server.idle().await;
    server.pool.open_for_tests("left");
    server.work(json!({ "name": "next" }));
    server.idle().await;
    assert_eq!(server.attempts_of("next"), [1]);
    assert_eq!(server.marks("mark:left-behind"), 0, "the work left behind ran after the end of its call");
    assert!(!server.result_names().contains(&"left-behind".to_string()), "{:?}", server.result_names());
}

/// What a cut of subject 4 is.
#[derive(Debug, Clone, Copy)]
enum Cut {
    /// JS that loops.
    Loop,
    /// A wait beyond the limit of the call.
    Wait,
    /// The memory limit of the call.
    Memory,
    /// A call that can never end: it waits for a promise that nothing settles.
    Never,
    /// A panic in a primitive (the thread ends).
    Panic,
}

impl Cut {
    fn label(self) -> &'static str {
        match self {
            Cut::Loop => "loop",
            Cut::Wait => "wait",
            Cut::Memory => "fill",
            Cut::Never => "never",
            Cut::Panic => "panic",
        }
    }
}

/// The 8 calls of subject 4 that must not be touched by a cut: 4 client writes with a hook at a gate on write runtimes, and
/// on one shared thread 2 jobs and 2 `after` runs at gates.
struct Others {
    writes: Vec<Sent>,
    jobs: Vec<String>,
}

impl Server {
    /// The 2 `after` runs and the 2 jobs, at their gates.
    async fn start_jobs_and_after_runs(&self) -> Vec<String> {
        for name in ["a1", "a2"] {
            committed(&self.send_write(name, &format!("after:{name}")), "the write of an after run");
        }
        let jobs: Vec<String> = ["j1", "j2"].iter().map(|name| self.work(json!({ "name": name, "gate": name }))).collect();
        for name in ["a1", "a2", "j1", "j2"] {
            seen(&self.pool, &format!("wait:{name}"));
        }
        jobs
    }

    /// The 4 client writes with a hook at a gate: one holds the writer in its hook, the others wait for it with a write
    /// runtime each. `taken` is the number of write runtimes that other writes hold already.
    fn start_gated_writes(&self, taken: usize) -> Vec<Sent> {
        let free = self.pool.counts().free_write;
        let writes: Vec<Sent> = (1..=4)
            .map(|index| {
                self.pool.gate_hooks_for_tests(&format!("w{index}"));
                self.send_write(&format!("w{index}"), &format!("gate:w{index}"))
            })
            .collect();
        let _ = taken;
        wait_for(&self.pool, move |counts| counts.free_write + 4 <= free);
        writes
    }

    /// Opens each gate of the 8 calls and checks that each ends well.
    async fn finish_others(&self, others: Others) {
        for name in ["j1", "j2", "a1", "a2"] {
            self.pool.open_for_tests(name);
        }
        for index in 1..=4 {
            self.pool.open_for_tests(&format!("w{index}"));
        }
        for (index, sent) in others.writes.iter().enumerate() {
            committed(sent, &format!("the client write w{}", index + 1));
        }
        self.settle().await;
        self.idle().await;
        assert_eq!((self.attempts_of("j1"), self.attempts_of("j2")), (vec![1], vec![1]), "each job ended well at its first attempt");
        let names = self.result_names();
        assert!(
            names.contains(&"after:a1".to_string()) && names.contains(&"after:a2".to_string()),
            "each after run wrote its row: {names:?}"
        );
        assert!(
            self.events("after_hook_attempt_failed").is_empty() && self.events("after_hook_failed").is_empty(),
            "{:?}",
            self.logs.all().iter().filter(|event| matches!(event.level, tracing::Level::WARN | tracing::Level::ERROR)).collect::<Vec<_>>()
        );
        let failed: Vec<String> =
            self.events("job_attempt_failed").iter().filter_map(|event| event.field("job_id").map(str::to_string)).collect();
        assert!(others.jobs.iter().all(|job| !failed.contains(job)), "a job of the 8 failed an attempt: {failed:?}");
    }
}

/// The cut job of subject 4: a job on the shared thread of the 8 others.
fn cut_spec(cut: Cut) -> serde_json::Value {
    match cut {
        Cut::Wait => json!({ "name": "cut", "gate": "cut-wait" }),
        other => json!({ "name": "cut", "gate": "cut", "then": other.label() }),
    }
}

/// One cut of subject 4 on a shared thread, with 8 other calls in flight: the cut fails as `outcome`, and each of the 8
/// ends well after its gate opens (the memory limit of a call ends only that call).
async fn cut_a_job_with_eight_others_in_flight(cut: Cut, outcome: &str) {
    let server = server();
    // A claim needs the writer, which the held hook of a client write holds: the cut job starts before the client writes.
    // A wait is off the CPU, so it is cut by the wall backstop of the limit of its call (30 s, ruling 14 of g88). The
    // calls that start later have their backstop 30 s after the time that they start, so the clock moves 26 s before the
    // others start.
    let cut_job = server.work(cut_spec(cut));
    seen(&server.pool, if matches!(cut, Cut::Wait) { "wait:cut-wait" } else { "wait:cut" });
    if matches!(cut, Cut::Wait) {
        server.timer.advance(Duration::from_secs(26));
    }
    let jobs = server.start_jobs_and_after_runs().await;
    let writes = server.start_gated_writes(0);
    let others = Others { writes, jobs };
    match cut {
        Cut::Wait => {
            server.timer.advance(Duration::from_secs(5));
            server.pool.wake_limits_for_tests();
        }
        Cut::Loop => {
            server.pool.open_for_tests("cut");
            seen(&server.pool, "mark:loop:cut");
            server.timer.advance(Duration::from_millis(100));
        }
        Cut::Memory | Cut::Never => server.pool.open_for_tests("cut"),
        Cut::Panic => unreachable!("the panic has its own test"),
    }
    // The end of the job needs the writer too: wait for the free place of the cut call.
    wait_for(&server.pool, |counts| counts.shared_calls == 4);
    server.finish_others(others).await;
    let failed: Vec<Event> =
        server.events("job_attempt_failed").into_iter().filter(|event| event.field("job_id") == Some(cut_job.as_str())).collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].field("outcome"), Some(outcome), "{failed:?}");
    let counts = server.pool.counts();
    assert_eq!((counts.write_recreations, counts.shared_recreations), (0, 0), "{cut:?}");
}

/// Subject 4: a job that loops, with 8 other calls in flight (the turn limit ends only the loop).
/// Mutation: the end of the turn also ends the other calls of the thread → a job of the 8 has a failed attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_loops_ends_no_other_call() {
    cut_a_job_with_eight_others_in_flight(Cut::Loop, "timeout").await;
}

/// Subject 4: a job that waits beyond its limit, with 8 other calls in flight.
/// Mutation: the end of a call that waits recreates the thread → a job of the 8 has a failed attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_waits_beyond_its_limit_ends_no_other_call() {
    cut_a_job_with_eight_others_in_flight(Cut::Wait, "timeout").await;
}

/// Subject 4: a job that reaches the memory limit, with 8 other calls in flight.
/// Mutation: the memory limit ends each started call of the thread → a job of the 8 has a failed attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_reaches_the_memory_limit_ends_no_other_call() {
    cut_a_job_with_eight_others_in_flight(Cut::Memory, "out_of_memory").await;
}

/// Subject 4: a job that can never end, with 8 other calls in flight.
/// Mutation: a call that can never end recreates the thread → a job of the 8 has a failed attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_can_never_end_ends_no_other_call() {
    cut_a_job_with_eight_others_in_flight(Cut::Never, "error").await;
}

/// Subject 4, the fifth cut: a job that calls `__test.panic()`. The thread ends with each call on it: the 4 client writes
/// commit, the 2 jobs have one failed attempt (`recreated`, `panic`), and the 2 `after` runs have one failed attempt each
/// (`after_hook_attempt_failed`; their rows wait for a retry, ruling 9 of g88).
/// Mutation: a panic in a primitive ends only its own call → the 2 jobs go on, and no `after_hook_attempt_failed` event
/// comes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_in_a_job_ends_each_call_of_its_thread_and_no_write_session() {
    let server = server();
    let cut_job = server.work(cut_spec(Cut::Panic));
    seen(&server.pool, "wait:cut");
    let jobs = server.start_jobs_and_after_runs().await;
    let writes = server.start_gated_writes(0);
    server.pool.open_for_tests("cut");
    // The ends of the jobs need the writer, which a held hook holds: wait for the end of the thread.
    wait_for(&server.pool, |counts| counts.shared_calls == 0);
    for name in ["w1", "w2", "w3", "w4"] {
        server.pool.open_for_tests(name);
    }
    for (index, sent) in writes.iter().enumerate() {
        committed(sent, &format!("the client write w{}", index + 1));
    }
    server.settle().await;
    server.jobs_ended(3).await;
    let failed: Vec<Event> = server.events("job_attempt_failed");
    let mut ended: Vec<(&str, &str, &str)> = failed
        .iter()
        .map(|event| (event.field("job_id").unwrap_or(""), event.field("outcome").unwrap_or(""), event.field("reason").unwrap_or("")))
        .collect();
    ended.sort_unstable();
    let mut wanted: Vec<(&str, &str, &str)> = jobs.iter().chain([&cut_job]).map(|job| (job.as_str(), "recreated", "panic")).collect();
    wanted.sort_unstable();
    assert_eq!(ended, wanted, "each job of the thread has one failed attempt");
    let again = server.events("after_hook_attempt_failed");
    assert_eq!(again.len(), 2, "each after run has one failed attempt: {again:?}");
    assert!(again.iter().all(|event| event.field("reason") == Some("panic")), "{again:?}");
    assert!(server.events("after_hook_failed").is_empty(), "no after run is failed at its first attempt");
    assert_eq!(server.pool.counts().write_recreations, 0);
}

/// One cut of subject 4 in a hook on a write runtime, with the 8 other calls in flight: the cut write fails, and each of
/// the 8 ends well after its gate opens. The cut write holds the writer, so the 4 gated writes wait behind it, each with a
/// write runtime.
async fn cut_a_hook_with_eight_others_in_flight(cut: Cut, expected: fn(&Result<Written, WriteError>) -> bool, recreations: u64) {
    let server = server_with(settings(), HookLimits { record: HOOK_LIMIT, ..HookLimits::default() });
    let jobs = server.start_jobs_and_after_runs().await;
    // A cut that ends by itself (a fill, a promise that nothing settles, a panic) waits at the gate `hook-cut` in its
    // hook, so that it holds its write runtime and the writer until the 4 gated writes are in flight. With no gate it
    // could end while they start, and their count of free write runtimes would never come.
    server.pool.gate_hooks_for_tests("hook-cut");
    let cutting = server.send_write("cut", cut.label());
    seen(&server.pool, &format!("mark:hook-{}", cut.label()));
    let writes = server.start_gated_writes(1);
    let others = Others { writes, jobs };
    match cut {
        Cut::Loop => {
            // Past the limit of the hooks of the write (1 s), and below the grace of a thread (2 s).
            server.timer.advance(Duration::from_millis(1200));
            server.pool.wake_limits_for_tests();
        }
        Cut::Memory | Cut::Never | Cut::Panic => server.pool.open_for_tests("hook-cut"),
        Cut::Wait => unreachable!("a hook gate is in Rust and has no timed wait"),
    }
    let result = within_guard(&cutting, "the cut write");
    assert!(expected(&result), "{cut:?}: {result:?}");
    server.finish_others(others).await;
    let counts = server.pool.counts();
    assert_eq!((counts.write_recreations, counts.shared_recreations), (recreations, 0), "{cut:?}");
}

fn timed_out(result: &Result<Written, WriteError>) -> bool {
    matches!(result, Err(WriteError::HookTimeout { .. }))
}

fn server_error(result: &Result<Written, WriteError>) -> bool {
    matches!(result, Err(WriteError::ServerError(_)))
}

/// The four cuts in a hook on a write runtime: each of the 8 other calls ends well.
/// Mutation: a cut hook recreates each runtime (the shared thread too) → a job or an after run of the 8 fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_that_loops_ends_no_other_call() {
    cut_a_hook_with_eight_others_in_flight(Cut::Loop, timed_out, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_in_a_hook_ends_no_other_call() {
    cut_a_hook_with_eight_others_in_flight(Cut::Panic, server_error, 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_that_reaches_the_memory_limit_ends_no_other_call() {
    cut_a_hook_with_eight_others_in_flight(Cut::Memory, server_error, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_that_can_never_end_ends_no_other_call() {
    cut_a_hook_with_eight_others_in_flight(Cut::Never, server_error, 1).await;
}

/// Subject 5, states 3 and 5 for a write runtime: a hook that ended and left work behind makes no request and no log event
/// after its end, and a hook that was cut makes no request after the cut.
///
/// Mutation: the write runtime of an ended hook is kept → the gate runs the work, and `left-behind` is a request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_that_left_work_behind_makes_no_request_after_its_end() {
    let server = server();
    server.pool.gate_hooks_for_tests("left");
    committed(&server.send_write("w1", "left"), "the write whose hook left work behind");
    server.pool.open_for_tests("left");
    committed(&server.send_write("w2", "plain"), "the next write");
    server.settle().await;
    assert_eq!(server.marks("mark:left-behind"), 0, "the work left behind ran after the end of its hook");
    let logged: Vec<Event> = server.logs.all().into_iter().filter(|event| event.message.ends_with("left-behind")).collect();
    assert!(logged.is_empty(), "{logged:?}");
}

/// Subject 5, state 4: a hook in the writer scope that is cut frees the writer after one statement at most, and makes no
/// request after the cut. The hook creates a row in a loop, a request for each; the hook limit cuts it; the next client write
/// commits; the number of requests of the cut hook did not grow after the cut.
///
/// Mutation: the writer scope of a cut hook stays open (the transaction is not rolled back and the writer is not freed) →
/// the next write does not commit, and the hang guard ends the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_hook_in_the_writer_scope_frees_the_writer_after_one_statement_at_most() {
    let server = server_with(settings(), HookLimits { record: HOOK_LIMIT, ..HookLimits::default() });
    let cutting = server.send_write("cut", "writer-scope");
    seen(&server.pool, "mark:ws:3");
    server.timer.advance(Duration::from_millis(1200));
    server.pool.wake_limits_for_tests();
    let result = within_guard(&cutting, "the cut write");
    assert!(timed_out(&result), "{result:?}");
    let at_cut = server.pool.requests_for_tests().iter().filter(|seen| seen.starts_with("mark:ws:")).count();
    committed(&server.send_write("next", "plain"), "the write after the cut");
    server.settle().await;
    let after = server.pool.requests_for_tests().iter().filter(|seen| seen.starts_with("mark:ws:")).count();
    assert_eq!(after, at_cut, "the cut hook made a request after the cut");
    assert_eq!(server.result_names(), Vec::<String>::new(), "the rows of the cut hook were rolled back");
    assert_eq!(server.note_count(), 1);
}

/// Subject 5 for a `db.transaction` of a job: a job that is cut inside its callback frees the writer after one statement at
/// most (the next client write commits), and makes no request after the cut. The cut comes while the callback waits after
/// three statements, with the transaction open.
///
/// Mutation: the transaction of a cut call stays open → the next write does not commit, and the hang guard ends the test.
/// The test moves the timer while the fourth turn runs (after `mark:tx:3`, before `wait:tx-cut`) → the watchdog abandons
/// the thread: `abandoned` is 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_cut_inside_db_transaction_frees_the_writer_after_one_statement_at_most() {
    let server = server();
    // The fourth turn of the loop waits at this gate after its mark: a slow thread, in each run. A mark goes out during
    // the turn, but the requests of a turn go out after its end: the test moves the timer only after `wait:tx-cut`, which
    // holds the open transaction until the cut. Moved past the grace of a thread (2 s) while the turn runs, the timer
    // makes the turn stuck, and the watchdog abandons the thread with each call on it.
    let fourth_turn = server.pool.shared_gate_for_tests(0, "tx-turn");
    server.work(json!({ "name": "txloop", "then": "txloop" }));
    seen(&server.pool, "mark:tx:3");
    fourth_turn.send(()).unwrap();
    seen(&server.pool, "wait:tx-cut");
    // Past the wall backstop of the limit of a call (30 s): the call waits off the CPU (ruling 14 of g88).
    server.timer.advance(Duration::from_secs(31));
    server.pool.wake_limits_for_tests();
    server.jobs_ended(1).await;
    assert_eq!(server.pool.counts().abandoned, 0, "the cut of a call that waits abandons no thread");
    let at_cut = server.pool.requests_for_tests().iter().filter(|seen| seen.starts_with("mark:tx:")).count();
    committed(&server.send_write("next", "plain"), "the write after the cut");
    let after = server.pool.requests_for_tests().iter().filter(|seen| seen.starts_with("mark:tx:")).count();
    assert_eq!(after, at_cut, "the cut job made a request after the cut");
    assert!(!server.result_names().iter().any(|name| name.starts_with("tx")), "the rows of the cut transaction were rolled back");
}

/// The lock order (J17 of plan 1, Task 13): 16 client writes and 4 jobs with a `db.transaction`, at one time, all awaited.
/// Each ends with a commit; none ends with `hook_timeout`; and at least one job transaction and one client write committed.
///
/// Mutation: a job takes the writer before its write runtime (the inverse order) → a client write holds a runtime and waits
/// for the writer that a job's transaction holds while it waits for a runtime: the hang guard ends the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lock_order_holds_with_client_writes_and_job_transactions_at_one_time() {
    let server = server_with(PoolSettings { write_runtimes: 4, server_sessions: 2, ..settings() }, HookLimits::default());
    let writes: Vec<Sent> = (0..16).map(|index| server.send_write(&format!("c{index}"), "plain")).collect();
    for index in 0..4 {
        server.work(json!({ "name": format!("t{index}"), "then": "tx", "note": test_id(&format!("t{index}")), "owner": test_id("alice") }));
    }
    let results: Vec<Result<Written, WriteError>> = writes.iter().map(|sent| within_guard(sent, "a client write")).collect();
    assert!(results.iter().all(|result| !timed_out(result)), "a client write ended with hook_timeout: {results:?}");
    let committed_writes = results.iter().filter(|result| result.is_ok()).count();
    server.idle().await;
    let committed_jobs = (0..4).filter(|index| server.attempts_of(&format!("t{index}")) == [1]).count();
    assert!(committed_writes > 0 && committed_jobs > 0, "{committed_writes} client writes and {committed_jobs} job transactions committed");
    assert!(results.iter().all(|result| result.is_ok() || matches!(result, Err(WriteError::Busy))), "{results:?}");
    assert_eq!(server.note_count(), committed_writes + committed_jobs);
}

/// The next number of a fixed sequence (splitmix64): the cases of a model test are random, and the same at each run.
fn next_random(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut mixed = *seed;
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^ (mixed >> 31)
}

/// A number of the fixed sequence below `bound`.
fn random_below(seed: &mut u64, bound: usize) -> usize {
    let below = next_random(seed) % u64::try_from(bound.max(1)).unwrap_or(u64::MAX);
    usize::try_from(below).unwrap_or(0)
}

/// One call of the model of the memory of the calls: a route call of a package, with its gate, or a job.
enum Weighed {
    Route { gate: String, memory: usize, call: tokio::task::JoinHandle<ferrobase_js::RouteResponse> },
    Job(Receiver<Option<Result<String, ferrobase_js::CallError>>>),
}

/// Ruling 16 of user-sql-read: the memory of the calls of a shared thread never passes the memory of the thread. Each
/// case gives three packages a random route memory (16 to 152 MiB, in steps of 4 MiB, so some are not a whole count of
/// places, and some are above the thread) on one thread of 8 places of 16 MiB. The odd cases give the thread 8 MiB
/// more (136 MiB), which is not a whole count of places: the pool cuts a route memory to the 8 whole places. Each
/// case starts 12 calls of random packages and jobs (16 MiB) that wait at their gates. When the pool settles, the
/// calls in their JS (their requests `wait:<gate>`) hold at most the memory of the thread. Then the gates open in a
/// random order; each call ends, and the peak of the memory limits of the runtimes of the thread stays at most the
/// memory of the thread.
///
/// Mutation: a call takes one place whatever its memory (`call::places_of` gives 1) → 8 calls are in their JS at once,
/// above 128 MiB.
#[test]
fn the_memory_of_the_calls_of_a_thread_never_passes_the_memory_of_the_thread() {
    const PLACES: usize = 8;
    const PACKAGES: [&str; 3] = ["notes", "crm", "docs"];
    let mut seed = 0x5eed_u64;
    for case in 0..8 {
        let thread_memory = PLACES * CALL_MEMORY + if case % 2 == 1 { CALL_MEMORY / 2 } else { 0 };
        let asked: Vec<usize> = (0..PACKAGES.len()).map(|_| (4 + random_below(&mut seed, 35)) * 4 * 1024 * 1024).collect();
        let packages: Vec<(&str, Option<usize>)> = PACKAGES.iter().zip(&asked).map(|(name, memory)| (*name, Some(*memory))).collect();
        let settings = PoolSettings { idle_runtimes: 0, shared_thread_memory_bytes: thread_memory, ..support::shared_settings(1, PLACES) };
        let routes = support::RoutePool::start_with(&packages, settings, "");
        let pool = &routes.pool;
        // The memory that each call gets: the pool cuts a route memory above the whole places of the thread.
        let bundle = pool.current_bundle();
        let memories: Vec<usize> = PACKAGES
            .iter()
            .map(|name| *bundle.route_memory.get(&ferrobase_data::PackageName::parse(name).unwrap()).expect("a route memory"))
            .collect();
        assert!(memories.iter().all(|memory| *memory <= PLACES * CALL_MEMORY), "case {case}: {asked:?} gave {memories:?}");
        let mut calls = Vec::new();
        for index in 0..12 {
            let pick = random_below(&mut seed, PACKAGES.len() + 1);
            let call = match PACKAGES.get(pick) {
                Some(package) => {
                    let gate = format!("g{index}");
                    let call = routes.spawn_route(package, &format!("/big/{gate}"));
                    Weighed::Route { gate, memory: memories[pick], call }
                }
                None => Weighed::Job(support::spawn_job(&routes.runtime, pool, "hold", support::HOUR)),
            };
            calls.push(call);
        }
        let total = calls.len();
        support::wait_for(pool, move |counts| counts.shared_calls + counts.waiting_calls == total);
        let placed = pool.counts().shared_calls;
        assert!(placed > 0, "case {case}: no call has a place");
        pool.wait_for_requests_containing_for_tests("wait:", placed);
        let seen = pool.requests_for_tests();
        let in_js: usize = calls
            .iter()
            .map(|call| match call {
                Weighed::Route { gate, memory, .. } => {
                    if seen.contains(&format!("wait:{gate}")) {
                        *memory
                    } else {
                        0
                    }
                }
                Weighed::Job(_) => 0,
            })
            .sum::<usize>()
            + seen.iter().filter(|text| *text == "wait:job").count() * CALL_MEMORY;
        assert!(in_js <= thread_memory, "case {case} ({memories:?}): the calls in their JS hold {in_js} bytes, above {thread_memory}");
        let mut gates: Vec<String> = calls
            .iter()
            .filter_map(|call| match call {
                Weighed::Route { gate, .. } => Some(gate.clone()),
                Weighed::Job(_) => None,
            })
            .chain(["job".to_string()])
            .collect();
        let largest = calls
            .iter()
            .map(|call| match call {
                Weighed::Route { memory, .. } => *memory,
                Weighed::Job(_) => CALL_MEMORY,
            })
            .max()
            .unwrap_or(0);
        while !gates.is_empty() {
            let at = random_below(&mut seed, gates.len());
            pool.open_for_tests(&gates.swap_remove(at));
        }
        for call in calls {
            match call {
                Weighed::Route { call, .. } => assert_eq!(routes.status(call), 200, "case {case}"),
                Weighed::Job(job) => assert_eq!(support::job_result(&job, "a job"), Ok("\"held\"".to_string()), "case {case}"),
            }
        }
        let peaks = pool.memory_peaks_of_shared_for_tests();
        assert_eq!(peaks.len(), 1, "case {case}");
        assert!(
            peaks[0] <= thread_memory,
            "case {case} ({memories:?}): the runtimes of the thread held {} bytes, above {thread_memory}",
            peaks[0]
        );
        // Each call held its runtime: the peak counts the largest of them at least.
        assert!(peaks[0] >= largest, "case {case}: the peak {} is below the largest call, {largest} bytes", peaks[0]);
    }
}
