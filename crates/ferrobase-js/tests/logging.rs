//! The log of server code (docs/specs/2026-12-06-js-runtime-3-design.md, sections 12.2 and 16.5; plan 2, Task 4): the
//! span of each call with its fields and its outcome, the request id, the log API, and the levels of the events of the
//! runtime.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The pool and the writer
//! share a held timer, and the jobs have a `TestClock`: no limit comes by real time. A test waits on `Jobs::idle()` of
//! the job runner or of the after runner, on a request that the pool recorded, or on a gate that it opens. `HANG_GUARD` is a failure path
//! only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookDeadline, HookError, HookSession, HookTimer, NewJob, Op, Options, Origin,
    PackageName, Row, RowId, Schema, ServerCode, TestClock, TimeoutKind, User, Value, WriteError, Written, test_id,
};
use ferrobase_js::{JobSettings, Jobs, Pool, PoolSettings};
use ferrobase_testlog::{Captured, Capturing, Event, Span};
use support::{CALL_MEMORY, HANG_GUARD, TestTimer, bundle, on_thread, seen, within_guard};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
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

/// The time of the job clock at the start of each test: 2026-01-01, in ms.
const START_MS: i64 = 1_767_225_600_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// The insert of the note `id` (a test id) with `title`, owned by alice.
fn insert_note(id: &str, title: &str) -> Op {
    Op::Insert {
        collection: notes(),
        row: [("id".to_string(), text(&test_id(id))), ("title".to_string(), text(title)), ("owner".to_string(), text(&test_id("alice")))]
            .into(),
    }
}

/// The pool settings of the tests: two write runtimes, one shared thread of 8 places, the default limits (which the
/// held timer holds), and at most 8 `after` runs at one time.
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

/// The server of a test: a database whose commits store the `after` runs of the pool, the pool attached to it, the job
/// runner (concurrency 2) and the after runner. The capture of the log starts before the pool, so each thread of the
/// pool sends its events to it.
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

fn server(code: &str) -> Server {
    let logs = Capturing::start();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(code), Arc::new(schema()), settings(), timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), clock: Arc::new(clock.clone()), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let job_settings = JobSettings { concurrency: 2, ..JobSettings::for_pool(&settings()) };
    let jobs = Jobs::start(pool.clone(), db.clone(), job_settings).unwrap();
    let after = support::after_runner(&pool, &db);
    Server { _dir: dir, db, pool, jobs, after, clock, timer, logs }
}

/// A client write of alice with the request id `request_id`, as the sync server makes it: the session, the guards,
/// then the write.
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
    fn write(&self, request_id: &str, ops: Vec<Op>) -> Result<Written, WriteError> {
        write(&self.pool, &self.db, request_id, ops)
    }

    /// `write` on a new thread, which sends its events to the capture: the test moves the timer while it runs.
    fn write_on_thread(&self, request_id: &str, ops: Vec<Op>) -> std::sync::mpsc::Receiver<Result<Written, WriteError>> {
        let (pool, db, request_id, dispatch) = (self.pool.clone(), self.db.clone(), request_id.to_string(), self.logs.dispatch().clone());
        on_thread(move || tracing::dispatcher::with_default(&dispatch, || write(&pool, &db, &request_id, ops)))
    }

    fn enqueue(&self, request_id: &str, name: &str) -> String {
        let origin = Origin::new(request_id.to_string(), None);
        let job = NewJob { package: "notes".to_string(), name: name.to_string(), payload: "{}".to_string(), key: None, delay_ms: 0 };
        self.db.enqueue_job(&origin, job, None).unwrap()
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
            panic!("{count} runs did not end in {HANG_GUARD:?}");
        }
    }

    fn title(&self, id: &str) -> Option<Value> {
        let row: Option<Row> = self.db.get_record(&Authority::Full, &notes(), &RowId::from(test_id(id))).unwrap();
        row.and_then(|row| row.get("title").cloned())
    }
}

/// The one span named `name` whose field `field` is `value`.
fn only<'a>(logs: &'a Captured, name: &str, field: &str, value: &str) -> &'a Span {
    let spans: Vec<&Span> =
        logs.spans_named(name).into_iter().filter(|span| span.fields.get(field).is_some_and(|of| of == value)).collect();
    assert_eq!(spans.len(), 1, "one span {name} with {field} = {value}; spans: {:?}", logs.spans);
    spans[0]
}

/// The one event of server code with the message `message`.
fn logged<'a>(logs: &'a Captured, message: &str) -> &'a Event {
    let events: Vec<&Event> =
        logs.events.iter().filter(|event| event.target == "ferrobase::server_code" && event.message == message).collect();
    assert_eq!(events.len(), 1, "one event {message}; events: {:?}", logs.events);
    events[0]
}

/// The name of the innermost span of `event`.
fn innermost(event: &Event) -> &str {
    event.spans.last().map_or("", |(name, _)| name.as_str())
}

fn field<'a>(span: &'a Span, name: &str) -> &'a str {
    span.fields.get(name).map_or_else(|| panic!("the span {} has no field {name}: {span:?}", span.name), String::as_str)
}

/// The fields that each span of a call has.
fn assert_common(span: &Span, kind: &str, level: tracing::Level) {
    assert_eq!(span.level, level, "{span:?}");
    assert_eq!((field(span, "package"), field(span, "kind")), ("notes", kind), "{span:?}");
    assert_eq!(field(span, "build_id"), "engine-test", "{span:?}");
    assert!(field(span, "duration_us").parse::<u64>().is_ok(), "{span:?}");
    assert!(span.fields.contains_key("depth"), "{span:?}");
}

/// G115c: each hook span has the CPU time that the writer counts for the call. A call that the engine did not run has no
/// CPU time of its own: the span has its wall time, and says so with `cpu_measured`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_hook_span_has_cpu_us() {
    let server = server(
        "import { hooks } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', () => {})
hooks.before('notes/notes', 'create', async () => { await __test.wait('g') })
hooks.beforeCommit('notes/notes', () => {})
",
    );
    server.pool.gate_hooks_for_tests("g");
    let written = server.write_on_thread("c1", vec![insert_note("n1", "title")]);
    seen(&server.pool, "wait:g");
    // The `before` hook uses 7 ms of CPU time and 27 ms of wall time; the other hooks use none.
    server.timer.advance(Duration::from_millis(7));
    server.timer.advance_wall(Duration::from_millis(20));
    server.pool.open_for_tests("g");
    within_guard(&written, "the write").unwrap();
    // A zero CPU budget refuses the call before it starts.
    let mut lease = server.pool.lease().unwrap_or_else(|_| panic!("the pool gave no lease"));
    let refused = HookDeadline { cpu: Some(Duration::ZERO), wall: server.timer.now() + Duration::from_secs(3600) };
    let outcome = lease.call(support::before_create(support::note("n2", "x")), &mut support::MemoryTx::default(), refused);
    assert_eq!(outcome.reply, Err(HookError::Timeout(TimeoutKind::Cpu)));
    drop(lease);
    let logs = server.logs.captured();
    for (name, cpu_us) in [("ferrobase.guard", "0"), ("ferrobase.before", "7000"), ("ferrobase.before_commit", "0")] {
        let span = only(&logs, name, "request_id", "c1");
        assert_eq!(field(span, "cpu_us"), cpu_us, "{span:?}");
        assert!(!span.fields.contains_key("cpu_measured"), "{span:?}");
    }
    let span = only(&logs, "ferrobase.before", "request_id", "pool-test");
    assert_eq!((field(span, "cpu_us"), field(span, "cpu_measured")), ("0", "false"), "{span:?}");
}

/// G1. Each kind of call has its span, at its level, with its fields and its outcome.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_kind_of_call_has_its_span_and_its_outcome() {
    let server = server(
        "import { hooks, jobs, log, reject } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', ({ values }) => { log.info('g1', 'guard'); if (values.title === 'reject-me') throw reject('no', 'refused') })
hooks.before('notes/notes', 'create', ({ record }) => { log.info('g1', 'before'); if (record.title === 'throw') throw new Error('thrown') })
hooks.beforeCommit('notes/notes', ({ changes }) => { log.info('g1', 'beforeCommit'); if (changes[0].record.title === 'loop') { __test.mark('loop'); for (;;) {} } })
hooks.after('notes/notes', 'create', ({ record }) => { log.info('g1', 'after'); if (record.title === 'fill') { const a = []; for (;;) a.push('x'.repeat(1 << 16) + a.length) } })
jobs.define('fine', () => { log.info('g1', 'job') })
",
    );
    let refused = server.write("g1-reject", vec![insert_note("n1", "reject-me")]);
    assert!(matches!(refused, Err(WriteError::Rejected { .. })), "{refused:?}");
    let thrown = server.write("g1-throw", vec![insert_note("n2", "throw")]);
    assert!(matches!(thrown, Err(WriteError::ServerError(_))), "{thrown:?}");
    let looping = server.write_on_thread("g1-loop", vec![insert_note("n3", "loop")]);
    seen(&server.pool, "mark:loop");
    // Past the commit limit of the hook (100 ms) and not past its end plus `THREAD_GRACE` (2 s): a move of one hour
    // also made the watchdog due, and when it ran first it abandoned the thread ("the runtime thread of the session
    // ended") before the interrupt ended the call with its time-out.
    server.timer.advance(Duration::from_millis(200));
    let looped = within_guard(&looping, "the end of the beforeCommit loop");
    assert!(matches!(looped, Err(WriteError::HookTimeout { .. })), "{looped:?}");
    server.write("g1-fill", vec![insert_note("n4", "fill")]).unwrap();
    server.settle().await;
    let job = server.enqueue("g1-enqueue", "fine");
    server.idle().await;
    let logs = server.logs.captured();

    let guard = only(&logs, "ferrobase.guard", "request_id", "g1-reject");
    assert_common(guard, "guard", tracing::Level::DEBUG);
    assert_eq!((field(guard, "collection"), field(guard, "operation")), ("notes/notes", "create"));
    assert_eq!((field(guard, "outcome"), field(guard, "user.id")), ("rejected", test_id("alice").as_str()));
    let before = only(&logs, "ferrobase.before", "request_id", "g1-throw");
    assert_common(before, "before", tracing::Level::DEBUG);
    assert_eq!(field(before, "outcome"), "error");
    let before_commit = only(&logs, "ferrobase.before_commit", "request_id", "g1-loop");
    assert_common(before_commit, "before_commit", tracing::Level::DEBUG);
    // The loop runs on the CPU: the commit limit is a CPU budget, so the reason is `cpu` (spec 12.2).
    assert_eq!((field(before_commit, "outcome"), field(before_commit, "reason")), ("timeout", "cpu"));
    let after = only(&logs, "ferrobase.after", "request_id", "g1-fill");
    assert_common(after, "after", tracing::Level::DEBUG);
    assert_eq!(
        (field(after, "collection"), field(after, "operation"), field(after, "outcome")),
        ("notes/notes", "create", "out_of_memory")
    );
    assert!(!after.fields.contains_key("reason"), "{after:?}");
    let run = only(&logs, "ferrobase.job", "job.id", &job);
    assert_common(run, "job", tracing::Level::INFO);
    assert_eq!((field(run, "job"), field(run, "attempt"), field(run, "outcome")), ("fine", "1", "ok"));
    // The log of each kind is inside the span of its call.
    for (message, span) in [("guard", "ferrobase.guard"), ("before", "ferrobase.before"), ("beforeCommit", "ferrobase.before_commit")] {
        let inside = logs.events.iter().filter(|event| event.target == "ferrobase::server_code" && event.message == message);
        assert!(inside.clone().count() >= 1, "{message}");
        assert!(inside.clone().all(|event| innermost(event) == span), "{message}: {:?}", logs.events);
    }
    assert_eq!(innermost(logged(&logs, "job")), "ferrobase.job");
    assert!(logs.events.iter().filter(|event| event.message == "after").all(|event| innermost(event) == "ferrobase.after"));
    // The span of the thin slice is gone.
    assert!(logs.spans_named("hook").is_empty(), "{:?}", logs.spans_named("hook"));
}

/// G2. An `after` run has the request id of its write, and the sequence number of its commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_hook_has_the_request_id_of_its_write_and_seq() {
    let server =
        server("import { hooks, log } from 'ferrobase:server'\nhooks.after('notes/notes', 'create', () => { log.info('g2', 'after') })\n");
    let written = server.write("g2-write", vec![insert_note("n1", "a")]).unwrap();
    server.settle().await;
    let logs = server.logs.captured();
    let after = only(&logs, "ferrobase.after", "request_id", "g2-write");
    assert_eq!((field(after, "seq"), field(after, "depth")), (written.seq.to_string().as_str(), "1"));
    assert_eq!(field(after, "user.id"), test_id("alice"));
    assert_eq!(logged(&logs, "after").span("ferrobase.after").map(|fields| fields["request_id"].as_str()), Some("g2-write"));
}

/// G3. A job run has a request id of its own, and its span has `enqueued_by`: the request id of the enqueue.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_run_has_its_own_request_id_and_enqueued_by() {
    let server = server("import { jobs, log } from 'ferrobase:server'\njobs.define('one', () => { log.info('g3', 'ran') })\n");
    let job = server.enqueue("g3-enqueue", "one");
    server.idle().await;
    let logs = server.logs.captured();
    let run = only(&logs, "ferrobase.job", "job.id", &job);
    assert_eq!(field(run, "enqueued_by"), "g3-enqueue");
    let request_id = field(run, "request_id");
    assert_eq!(request_id.len(), 26, "a ULID: {request_id}");
    assert_ne!(request_id, "g3-enqueue");
    assert_eq!(logged(&logs, "ran").span("ferrobase.job").map(|fields| fields["request_id"].as_str()), Some(request_id));
}

/// G4 (Review Focus 3). An `extra` that JSON cannot write, or a very large one, does not change the result of the hook.
/// Mutation: the log call throws on an `extra` that JSON cannot write → the write fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_extra_that_is_cyclic_or_very_large_does_not_change_the_hook() {
    let server = server(
        "import { hooks, log } from 'ferrobase:server'
hooks.before('notes/notes', 'create', ({ record }) => {
    const cyclic = {}; cyclic.self = cyclic
    log.info('g4', 'cyclic', cyclic)
    log.info('g4', 'large', 'x'.repeat(1 << 20))
    record.title = 'done'
})
",
    );
    server.write("g4-write", vec![insert_note("n1", "first")]).unwrap();
    assert_eq!(server.title("n1"), Some(text("done")));
    let logs = server.logs.captured();
    let cyclic = logged(&logs, "cyclic");
    assert_eq!(cyclic.field("extra_invalid"), Some("true"), "{cyclic:?}");
    assert!(cyclic.field("extra").is_some_and(|extra| extra.starts_with("[not JSON: ")), "{cyclic:?}");
    assert_eq!(cyclic.field("extra_cut"), None);
    let large = logged(&logs, "large");
    assert_eq!(large.field("extra_cut"), Some("true"));
    assert_eq!(large.field("extra_invalid"), None);
    let extra = large.field("extra").unwrap();
    assert!(extra.len() <= 8192 && extra.starts_with("\"xxx"), "{}", extra.len());
}

/// G5. No event and no span of the runtime holds a field value of a record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_event_of_the_runtime_holds_a_field_value() {
    const SECRET: &str = "SECRET-TITLE-7";
    let server = server(
        "import { hooks } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', () => {})
hooks.before('notes/notes', 'create', ({ record }) => { record.owner = record.owner })
hooks.beforeCommit('notes/notes', () => {})
hooks.after('notes/notes', 'create', () => {})
hooks.before('notes/notes', 'update', () => { throw new Error('the update fails') })
",
    );
    // Four creates and a delete: each commit logs a `debug` event, so the capture has more than 5 events.
    for id in ["n1", "n2", "n3", "n4"] {
        server.write("g5-create", vec![insert_note(id, SECRET)]).unwrap();
    }
    let set: Row = [("title".to_string(), text(SECRET))].into();
    let failed = server.write("g5-update", vec![Op::Update { collection: notes(), id: RowId::from(test_id("n1")), set }]);
    assert!(matches!(failed, Err(WriteError::ServerError(_))), "{failed:?}");
    server.write("g5-delete", vec![Op::Delete { collection: notes(), id: RowId::from(test_id("n4")) }]).unwrap();
    server.settle().await;
    let logs = server.logs.captured();
    assert!(logs.events.len() > 5, "{:?}", logs.events);
    for event in &logs.events {
        let texts =
            std::iter::once(&event.message).chain(event.fields.values()).chain(event.spans.iter().flat_map(|(_, fields)| fields.values()));
        for text in texts {
            assert!(!text.contains(SECRET), "{event:?}");
        }
    }
    for span in &logs.spans {
        assert!(span.fields.values().all(|value| !value.contains(SECRET)), "{span:?}");
    }
}

/// G6. Two calls that take turns on one shared thread log inside their own spans. Mutation: the span of a call is
/// entered one time, at the start of the call → the second event of A is in no span, or in the span of B.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_calls_that_take_turns_on_one_shared_thread_log_inside_their_own_spans() {
    let server = server(
        "import { jobs, log } from 'ferrobase:server'
jobs.define('a', async () => { log.info('g6', 'a1'); await __test.wait('a'); log.info('g6', 'a2') })
jobs.define('b', async () => { log.info('g6', 'b1'); await __test.wait('b'); log.info('g6', 'b2') })
",
    );
    let a = server.enqueue("g6-a", "a");
    let b = server.enqueue("g6-b", "b");
    seen(&server.pool, "wait:a");
    seen(&server.pool, "wait:b");
    server.pool.open_for_tests("b");
    server.jobs_ended(1).await;
    server.pool.open_for_tests("a");
    server.idle().await;
    let logs = server.logs.captured();
    for (message, job) in [("a1", &a), ("a2", &a), ("b1", &b), ("b2", &b)] {
        let event = logged(&logs, message);
        assert_eq!(innermost(event), "ferrobase.job", "{message}: {event:?}");
        assert_eq!(event.span("ferrobase.job").map(|fields| fields["job.id"].as_str()), Some(job.as_str()), "{message}");
    }
}

/// G7. A rejection is a `debug` event inside the span of its hook; a throw is an `error` event.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejection_is_a_debug_event_and_a_throw_is_an_error_event() {
    let server = server(
        "import { hooks, reject } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', ({ values }) => { if (values.title === 'no') throw reject('no_title', 'refused') })
hooks.before('notes/notes', 'create', ({ record }) => { if (record.title === 'boom') throw new Error('boom') })
",
    );
    let refused = server.write("g7-reject", vec![insert_note("n1", "no")]);
    assert!(matches!(refused, Err(WriteError::Rejected { .. })), "{refused:?}");
    let logs = server.logs.captured();
    let rejected = logs.events_named("rejected_by_hook");
    assert_eq!(rejected.len(), 1, "{:?}", logs.events);
    assert_eq!((rejected[0].level, rejected[0].field("reason")), (tracing::Level::DEBUG, Some("no_title")));
    assert_eq!(innermost(rejected[0]), "ferrobase.guard");
    let loud: Vec<&Event> =
        logs.events.iter().filter(|event| matches!(event.level, tracing::Level::WARN | tracing::Level::ERROR)).collect();
    assert!(loud.is_empty(), "a rejection logs no warn or error event: {loud:?}");
    let thrown = server.write("g7-throw", vec![insert_note("n2", "boom")]);
    assert!(matches!(thrown, Err(WriteError::ServerError(_))), "{thrown:?}");
    let logs = server.logs.captured();
    let errors: Vec<&Event> = logs.events.iter().filter(|event| event.level == tracing::Level::ERROR).collect();
    assert_eq!(errors.len(), 1, "one error event for the throw: {:?}", logs.events);
    assert_eq!(errors[0].field("event"), Some("hook_failed"), "{:?}", errors[0]);
}

/// The `ferrobase.job` span of the attempt `attempt` of the job `name`.
fn attempt_span<'a>(logs: &'a Captured, name: &str, attempt: &str) -> &'a Span {
    let spans: Vec<&Span> = logs
        .spans_named("ferrobase.job")
        .into_iter()
        .filter(|span| span.fields.get("job").is_some_and(|job| job == name) && span.fields.get("attempt").is_some_and(|of| of == attempt))
        .collect();
    assert_eq!(spans.len(), 1, "one span of attempt {attempt} of {name}: {:?}", logs.spans);
    spans[0]
}

/// G8. The set-up of R8 (`tests/jobs.rs`): the end of a thread by a panic ends each started job of the thread, and the
/// span of each has the outcome `recreated` and the reason `panic`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_whose_thread_ended_has_the_outcome_recreated() {
    let server = server(
        "import { jobs, log } from 'ferrobase:server'
jobs.define('a', async ({ job }) => { log.info('g8', 'a'); await __test.wait('a') })
jobs.define('b', async ({ job }) => { log.info('g8', 'b'); if (job.attempt === 1) { await __test.wait('b'); __test.panic() } })
",
    );
    server.enqueue("g8-a", "a");
    server.enqueue("g8-b", "b");
    seen(&server.pool, "wait:a");
    seen(&server.pool, "wait:b");
    server.pool.open_for_tests("b");
    server.idle().await;
    let logs = server.logs.captured();
    for name in ["a", "b"] {
        let span = attempt_span(&logs, name, "1");
        assert_eq!((field(span, "outcome"), field(span, "reason")), ("recreated", "panic"), "{name}");
    }
}

/// G8, with the set-up of R8b: the memory limit of job B ends B alone; the span of B has the outcome `out_of_memory`
/// and no reason, and the span of A has the outcome `ok`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_memory_limit_of_one_job_is_the_outcome_of_that_job_alone() {
    let server = server(
        "import { jobs, log } from 'ferrobase:server'
jobs.define('a', async () => { log.info('g8', 'a'); await __test.wait('a') })
jobs.define('b', async ({ job }) => { if (job.attempt === 1) { __test.block('b'); const a = []; for (;;) a.push({ i: a.length }) } })
",
    );
    // The fill of B runs in the turn of its gate (as in R8b).
    let gate_b = server.pool.shared_gate_for_tests(0, "b");
    server.enqueue("g8b-a", "a");
    seen(&server.pool, "wait:a");
    server.enqueue("g8b-b", "b");
    seen(&server.pool, "block:b");
    gate_b.send(()).unwrap();
    server.jobs_ended(1).await;
    server.pool.open_for_tests("a");
    server.idle().await;
    server.clock.advance(Duration::from_secs(10));
    server.idle().await;
    let logs = server.logs.captured();
    let b = attempt_span(&logs, "b", "1");
    assert_eq!(field(b, "outcome"), "out_of_memory");
    assert!(!b.fields.contains_key("reason"), "{b:?}");
    assert_eq!(field(attempt_span(&logs, "a", "1"), "outcome"), "ok");
}
