//! Test support for the call engine of a runtime thread and for the pool: a driver of the events of calls, a timer
//! that only the test moves, the gates and flags of `__test`, the capture of the log (`ferrobase_testlog`), and a
//! transaction server over a map of rows (`MemoryTx`).
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ferrobase_data::{
    CollectionName, HookCall, HookDeadline, HookError, HookInput, HookKind, HookReply, HookSession, HookTimer, Op, Operation, Origin,
    PackageName, Row, Schema, TxReply, TxRequest, TxServer, User, Value, test_id,
};
use ferrobase_js::{
    Bundle, CallEnd, CallError, CallEvent, CallStart, CallTarget, Class, EngineCounts, Pool, PoolCounts, PoolSettings, RuntimeKind,
    RuntimeSettings, RuntimeThread, SharedTestCounts, TopCall, TopTarget,
};

/// The longest wait for one event. It is a failure path only: no passing test waits this long.
pub const HANG_GUARD: Duration = Duration::from_secs(60);

/// The wait of a helper of this module that runs now, and its call site, for the line of the watchdog of a child
/// (`in_child`): that watchdog starts first, so with the same guard it fires before the guard of the wait, and without
/// this label its line does not say which wait hung. A static, not a value passed to each helper: the helpers record it
/// with no new parameter at their many call sites, and a child runs one test (`--test-threads 1`), so the label is the
/// wait of that test. In the parent the tests of the binary share it, and nothing reads it there.
static WAITING: Mutex<Option<String>> = Mutex::new(None);

/// The record of a wait in [`WAITING`]; its drop puts back the wait around it.
#[must_use]
pub struct Waiting {
    around: Option<String>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        *WAITING.lock().unwrap_or_else(PoisonError::into_inner) = self.around.take();
    }
}

/// Records the wait `what` at the call site of the helper, until the drop of the value.
#[track_caller]
pub fn waiting(what: &str) -> Waiting {
    let at = std::panic::Location::caller();
    let label = format!("{what} at {}:{}", at.file(), at.line());
    Waiting { around: WAITING.lock().unwrap_or_else(PoisonError::into_inner).replace(label) }
}

/// The name of each runtime thread (`ferrobase_log::thread` in `runtime.rs`): `TestTimer::advance` moves its CPU clock.
pub const RUNTIME_THREAD: &str = "ferrobase-js";

/// A hook timer whose time is the time of its creation plus what the test added with `advance` or `advance_wall`. The
/// CPU clock of a thread is zero plus what the test added for the name of the thread with `advance` or
/// `advance_cpu_of`.
pub struct TestTimer {
    base: Instant,
    clocks: Mutex<Clocks>,
    held: bool,
}

#[derive(Default)]
struct Clocks {
    wall: Duration,
    /// Each move of a CPU clock: the prefix of the names of the threads that it moves, and the time.
    cpu: Vec<(String, Duration)>,
}

impl TestTimer {
    /// A timer at the time of now.
    pub fn new() -> Arc<TestTimer> {
        Arc::new(TestTimer { base: Instant::now(), clocks: Mutex::default(), held: false })
    }

    /// A timer at the time of now that holds each limit (`HookTimer::held`): the hook limits, the call limits, the
    /// turn limits and the wait of the queue end only when the test moves the timer (then `Pool::wake_limits_for_tests`
    /// for the waits that sleep), never by real time.
    pub fn held() -> Arc<TestTimer> {
        Arc::new(TestTimer { base: Instant::now(), clocks: Mutex::default(), held: true })
    }

    /// Moves the wall clock and the CPU clock of the runtime threads (named `ferrobase-js`) forward by `by`: the time
    /// of a hook that runs on the CPU. The CPU clock of a serving thread does not move, so a move counts once.
    pub fn advance(&self, by: Duration) {
        let mut clocks = self.clocks.lock().unwrap();
        clocks.wall += by;
        clocks.cpu.push((RUNTIME_THREAD.to_owned(), by));
    }

    /// Moves only the wall clock forward by `by`: the time of a hook that waits off the CPU.
    pub fn advance_wall(&self, by: Duration) {
        self.clocks.lock().unwrap().wall += by;
    }

    /// Moves only the CPU clock of the threads whose name starts with `prefix` forward by `by`. Only for serving
    /// threads: the engine assumes that the CPU clock of a runtime thread does not pass its wall clock.
    pub fn advance_cpu_of(&self, prefix: &str, by: Duration) {
        self.clocks.lock().unwrap().cpu.push((prefix.to_owned(), by));
    }
}

impl HookTimer for TestTimer {
    fn now(&self) -> Instant {
        self.base + self.clocks.lock().unwrap().wall
    }

    fn thread_cpu(&self) -> Option<Duration> {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or_default();
        let clocks = self.clocks.lock().unwrap();
        Some(clocks.cpu.iter().filter(|(prefix, _)| name.starts_with(prefix.as_str())).map(|(_, by)| *by).sum())
    }

    fn held(&self) -> bool {
        self.held
    }
}

/// A bundle of the text `code`.
pub fn bundle(code: &str) -> Bundle {
    single(ferrobase_data::PackageName::parse("notes").unwrap(), code, None, "engine-test")
}

/// `Bundle::single` of `code` after the fingerprint step of the server build (ruling B of g88): each `hooks.after` call
/// gets the hash of its function, as a built bundle gives it. A test of the code with no hash calls `Bundle::single`.
pub fn single(package: ferrobase_data::PackageName, code: impl Into<String>, map: Option<String>, build_id: &str) -> Bundle {
    Bundle::single(package, fingerprinted(&code.into()), map, build_id)
}

/// The text `code` after the fingerprint step of the server build. A refusal of the step fails the test.
pub fn fingerprinted(code: &str) -> String {
    ferrobase_build::fingerprint_server_code(code).unwrap_or_else(|refusal| panic!("the build refuses the test code: {refusal}"))
}

/// The shared kind of the tests: 8 calls, 16 MiB for each call, a turn limit of 1 h, no idle runtime. A test names
/// the fields that it changes.
pub fn shared() -> RuntimeKind {
    RuntimeKind::Shared { calls: 8, call_memory_bytes: 16 * 1024 * 1024, turn_limit: Duration::from_secs(3600), idle_runtimes: 0 }
}

/// Starts a runtime thread of `kind` for `code`, with the limits of a runtime and `timer`.
pub fn start(code: &str, kind: RuntimeKind, timer: Arc<dyn HookTimer>) -> RuntimeThread {
    match RuntimeThread::start_kind(&bundle(code), &RuntimeSettings::default(), kind, timer) {
        Ok((thread, _)) => thread,
        Err(error) => panic!("the runtime thread did not start: {error}"),
    }
}

/// As `start`, with the counts `counts` of the thread.
pub fn start_counted(code: &str, kind: RuntimeKind, timer: Arc<dyn HookTimer>, counts: Arc<EngineCounts>) -> RuntimeThread {
    match RuntimeThread::start_counted(&bundle(code), &RuntimeSettings::default(), kind, timer, counts) {
        Ok((thread, _)) => thread,
        Err(error) => panic!("the runtime thread did not start: {error}"),
    }
}

/// Starts a shared thread for `code` (whose registration 0 is a job) and runs that job once, so that the job loads
/// the bundle again in a runtime of its own. Gives the raw table of the first load (the table of the thread) and the
/// end of the call. `__test.loads()` is 1 in the first load and 2 in the load of the call: a value that the code
/// makes from it differs in the two loads by construction, so the end is `registration_differs` when the table holds it.
pub fn call_runtime_end(code: &str) -> (Vec<ferrobase_js::RawRegistration>, CallEnd) {
    let timer = TestTimer::new();
    let (thread, raw) = match RuntimeThread::start_kind(&bundle(code), &RuntimeSettings::default(), shared(), timer.clone()) {
        Ok(started) => started,
        Err(error) => panic!("the runtime thread did not start: {error}"),
    };
    let mut driver = Driver::new(timer);
    driver.begin(&thread, 1, job(0));
    (raw, driver.run(1))
}

/// The input of a call: an empty context object.
pub const NO_INPUT: &str = "{}";

/// JS that fills the heap inside `try`, then queues a promise job when `resolve` is true, frees the fill and awaits a
/// promise that never settles. Before G125 QuickJS threw `null` at the limit, which `catch` took, and dropped the job
/// that did not fit. Now the first refusal ends the script.
pub fn dropped_job(resolve: bool) -> String {
    let resolve = if resolve { "resolve()\n" } else { "" };
    format!(
        "let resolve
const gate = new Promise((done) => {{ resolve = done }})
const after = gate.then(() => 'ran')
const slots = new Array(4096).fill(0)
let chain = null
for (;;) {{ try {{ chain = {{ next: chain }} }} catch {{ break }} }}
for (let i = 0; i < slots.length; i++) {{ try {{ slots[i] = 'x' + i }} catch {{ break }} }}
{resolve}chain = null
slots.fill(0)
await after
"
    )
}

/// The job function at `index` of the registrations.
pub fn job(index: usize) -> CallTarget {
    CallTarget::Job { index }
}

/// What the driver read, for one call.
#[derive(Debug, Clone, PartialEq)]
pub enum Seen {
    /// An event of the call.
    Event(CallEvent),
    /// The channel of the call disconnected.
    Gone,
}

/// The events of the calls of a test. It owns the receiver of each call, and one list of all that it read, in the
/// order in which it read it.
pub struct Driver {
    timer: Arc<dyn HookTimer>,
    receivers: HashMap<u64, Receiver<CallEvent>>,
    seen: Vec<(u64, Seen)>,
}

impl Driver {
    /// A driver whose `far` is one hour ahead of `timer`.
    pub fn new(timer: Arc<dyn HookTimer>) -> Driver {
        Driver { timer, receivers: HashMap::new(), seen: Vec::new() }
    }

    /// One hour ahead of the timer.
    pub fn far(&self) -> Instant {
        self.timer.now() + Duration::from_secs(3600)
    }

    /// `by` ahead of the timer.
    pub fn after(&self, by: Duration) -> Instant {
        self.timer.now() + by
    }

    /// The `CallStart` of the call `id`, whose events this driver reads.
    pub fn call(&mut self, id: u64, parent: Option<u64>, target: CallTarget, input: &str, deadline: Instant) -> CallStart {
        let (events, receiver): (Sender<CallEvent>, Receiver<CallEvent>) = std::sync::mpsc::channel();
        assert!(self.receivers.insert(id, receiver).is_none(), "the call {id} is not new");
        CallStart {
            id,
            parent,
            target,
            input: input.to_string(),
            origin: Origin::new(format!("call-{id}"), None),
            deadline,
            run_limit: None,
            cpu: None,
            events: events.into(),
            // The context of the test thread: the events of the turns of the call go to its capture.
            trace: ferrobase_js::TraceContext::capture(),
            clock: None,
            date_clock: None,
            permits: None,
            turn_limit: None,
            memory_bytes: None,
            ahead: false,
        }
    }

    /// Begins the top-level call `id` of `target` with no input, with the deadline `far()`.
    pub fn begin(&mut self, thread: &RuntimeThread, id: u64, target: CallTarget) {
        let deadline = self.far();
        self.begin_with(thread, id, None, target, NO_INPUT, deadline);
    }

    /// Begins the top-level call `id` of `target` with the in-flight permits `permits` (`CallStart::permits`).
    pub fn begin_with_permits(&mut self, thread: &RuntimeThread, id: u64, target: CallTarget, permits: Arc<tokio::sync::Semaphore>) {
        let deadline = self.far();
        let mut call = self.call(id, None, target, NO_INPUT, deadline);
        call.permits = Some(permits);
        assert!(thread.begin(call).is_ok(), "the thread ended before the begin of call {id}");
    }

    /// Begins the top-level call `id` of `target` with the memory limit `memory` (`CallStart::memory_bytes`).
    pub fn begin_with_memory(&mut self, thread: &RuntimeThread, id: u64, target: CallTarget, memory: Option<usize>) {
        let deadline = self.far();
        let mut call = self.call(id, None, target, NO_INPUT, deadline);
        call.memory_bytes = memory;
        assert!(thread.begin(call).is_ok(), "the thread ended before the begin of call {id}");
    }

    /// Begins a call.
    pub fn begin_with(&mut self, thread: &RuntimeThread, id: u64, parent: Option<u64>, target: CallTarget, input: &str, deadline: Instant) {
        let call = self.call(id, parent, target, input, deadline);
        assert!(thread.begin(call).is_ok(), "the thread ended before the begin of call {id}");
    }

    /// The next event of the call `id`; `None` when its channel disconnected. A wait past `HANG_GUARD` fails the test.
    #[track_caller]
    pub fn next(&mut self, id: u64) -> Option<CallEvent> {
        let _waiting = waiting(&format!("Driver::next of call {id}"));
        let receiver = self.receivers.get(&id).unwrap_or_else(|| panic!("no call {id}"));
        let seen = match receiver.recv_timeout(HANG_GUARD) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => panic!("no event of call {id} came in {HANG_GUARD:?}; seen: {:?}", self.seen),
        };
        self.seen.push((id, seen.clone().map_or(Seen::Gone, Seen::Event)));
        seen
    }

    /// The next event of the call `id` when one was sent already; `None` when none was sent. It does not wait.
    pub fn try_next(&mut self, id: u64) -> Option<Seen> {
        let receiver = self.receivers.get(&id).unwrap_or_else(|| panic!("no call {id}"));
        let seen = match receiver.try_recv() {
            Ok(event) => Seen::Event(event),
            Err(TryRecvError::Disconnected) => Seen::Gone,
            Err(TryRecvError::Empty) => return None,
        };
        self.seen.push((id, seen.clone()));
        Some(seen)
    }

    /// Reads the event `Started` of the call `id`.
    pub fn started(&mut self, id: u64) {
        let event = self.next(id);
        assert_eq!(event, Some(CallEvent::Started), "call {id}");
    }

    /// Reads a `Request` of the call `id` and gives its id and text.
    pub fn request(&mut self, id: u64) -> (u64, String) {
        match self.next(id) {
            Some(CallEvent::Request { request, text, .. }) => (request, text),
            other => panic!("call {id}: expected a request, got {other:?}"),
        }
    }

    /// Reads `Ended` of the call `id` and gives the end.
    pub fn ended(&mut self, id: u64) -> CallEnd {
        match self.next(id) {
            Some(CallEvent::Ended(end)) => end,
            other => panic!("call {id}: expected the end, got {other:?}"),
        }
    }

    /// Reads `Started` and then `Ended` of the call `id`, and gives the end.
    pub fn run(&mut self, id: u64) -> CallEnd {
        self.started(id);
        self.ended(id)
    }

    /// Asserts that the channel of the call `id` disconnects next.
    pub fn gone(&mut self, id: u64) {
        let event = self.next(id);
        assert_eq!(event, None, "call {id}: expected a disconnect");
    }

    /// All that the driver read, in the order in which it read it.
    pub fn seen(&self) -> &[(u64, Seen)] {
        &self.seen
    }

    /// The place of the first `seen` of the call `id` in the list of the driver.
    pub fn position(&self, id: u64, seen: &Seen) -> Option<usize> {
        self.seen.iter().position(|(call, read)| *call == id && read == seen)
    }
}

/// The end `Done` with the JSON text `result` and no record.
pub fn done(result: &str) -> CallEnd {
    CallEnd::Done { result: result.to_string(), record: None }
}

/// A gate of `__test.block(name)`: the JS of the call waits on it until the test opens it.
pub struct Gate(Sender<()>);

impl Gate {
    /// The gate `name` of `thread`.
    pub fn new(thread: &RuntimeThread, name: &str) -> Gate {
        Gate(thread.gate_for_tests(name))
    }

    /// Opens the gate.
    pub fn open(&self) {
        self.0.send(()).unwrap();
    }
}

/// The flags of `__test.flag(name)` of a thread.
pub struct TestFlags<'a>(pub &'a RuntimeThread);

impl TestFlags<'_> {
    /// Sets the flag `name`.
    pub fn set(&self, name: &str) {
        self.0.set_flag_for_tests(name, true);
    }

    /// Clears the flag `name`.
    pub fn clear(&self, name: &str) {
        self.0.set_flag_for_tests(name, false);
    }
}

/// The capture of the log of a test (`ferrobase_testlog`), from `collect_events` until its drop. A runtime thread that
/// starts in that time sends its events there too: it takes the dispatcher of the thread that starts it.
pub use ferrobase_testlog::Capturing as Events;

/// Starts a capture of the log of this thread.
pub fn collect_events() -> Events {
    Events::start()
}

/// A tokio runtime whose threads (its workers and its blocking pool) send their events to `events` too.
pub fn tokio_runtime_with(events: &Events) -> tokio::runtime::Runtime {
    let dispatch = events.dispatch().clone();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // The guard lives as long as the thread: each thread of the runtime keeps this dispatcher.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
        .unwrap()
}

/// The environment variable that names the case that a child process of a test binary runs.
pub const CHILD_CASE: &str = "FERROBASE_ENGINE_CHILD_CASE";

/// True in the child process of the case `name`. The child also starts a watchdog: when a step of the child does not
/// return in `HANG_GUARD`, the child prints a line and ends with the status 3 (a failure path only).
pub fn in_child(name: &str) -> bool {
    in_child_of(CHILD_CASE, name)
}

/// As `in_child`, with the environment variable `variable`.
pub fn in_child_of(variable: &str, name: &str) -> bool {
    in_child_guarded(variable, name, HANG_GUARD)
}

/// As `in_child_of`, with the watchdog `guard` in place of `HANG_GUARD`: for a child whose step waits longer than
/// `HANG_GUARD` by design (the wait of the host for a load is the wall backstop of its limit plus `THREAD_GRACE`).
pub fn in_child_guarded(variable: &str, name: &str, guard: Duration) -> bool {
    if std::env::var(variable).ok().as_deref() != Some(name) {
        return false;
    }
    // The test harness writes the name of the test with no line end before the first line of the child.
    println!();
    let (keep, never) = std::sync::mpsc::channel::<()>();
    std::mem::forget(keep);
    ferrobase_log::spawn_thread(move || {
        if never.recv_timeout(guard).is_err() {
            let wait = WAITING.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let wait = wait.unwrap_or_else(|| "no wait of the support module".to_string());
            println!("WATCHDOG: a step of the child did not return; the wait in progress: {wait}");
            std::process::exit(3);
        }
    });
    true
}

/// The output of a child process that ran the test `name` of this binary with `variable` set to `name`.
pub struct Child {
    pub status: std::process::ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl Child {
    /// True when the child printed the line `line`.
    pub fn printed(&self, line: &str) -> bool {
        self.stdout.lines().any(|printed| printed.trim() == line)
    }
}

/// The name of a test for `--exact`: the module path without the name of the crate, then the function's name.
/// `module` is the `module_path!()` of the test's file.
pub fn test_path(module: &str, name: &str) -> String {
    match module.split_once("::") {
        Some((_, path)) => format!("{path}::{name}"),
        None => name.to_string(),
    }
}

/// Runs the test `name` of the module `module` (its `module_path!()`) of this binary in a child process, with
/// `variable` set to `name`.
pub fn run_child(variable: &str, module: &str, name: &str) -> Child {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test_path(module, name), "--nocapture", "--test-threads", "1"])
        .env(variable, name)
        .output()
        .unwrap();
    Child {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// A nested hook call that `MemoryTx` makes on the request `wait:nest`: the call, its wall end (on the pool's timer) and
/// its CPU budget (the writer gives a nested call the deadline of its outer call).
pub struct Nest {
    pub call: HookCall,
    pub deadline: Instant,
    pub cpu: Option<Duration>,
}

/// A `TxServer` over a map of rows, which records each request.
///
/// A test request of the lease loop (`__test.wait(name)` and `__test.mark(name)`) comes as `TxRequest::Sql` with the
/// text of the request (`wait:<name>`, `mark:<name>`). On `wait:nest` the server makes its nested call (`nest`) on the
/// session and keeps the result. Each request text also goes to `seen`, when it is set.
#[derive(Default)]
pub struct MemoryTx {
    rows: BTreeMap<(String, String), Row>,
    requests: Vec<TxRequest>,
    seen: Option<Sender<String>>,
    nest: Option<Nest>,
    nested: Vec<Result<HookReply, HookError>>,
    gate: Option<(String, Receiver<()>)>,
}

impl MemoryTx {
    /// A server that sends the text of each request to `seen`.
    pub fn with_seen(seen: Sender<String>) -> MemoryTx {
        MemoryTx { seen: Some(seen), ..MemoryTx::default() }
    }

    /// A server whose answer to the request `wait:<name>` waits until the test sends on the result (a gate).
    pub fn with_gate(name: &str) -> (MemoryTx, Sender<()>) {
        let (open, gate) = std::sync::mpsc::channel();
        (MemoryTx { gate: Some((format!("wait:{name}"), gate)), ..MemoryTx::default() }, open)
    }

    /// The same server, which also sends the text of each request to `seen` (for a gate: before its wait).
    #[must_use]
    pub fn and_seen(self, seen: Sender<String>) -> MemoryTx {
        MemoryTx { seen: Some(seen), ..self }
    }

    /// A server that makes `nest` on the request `wait:nest`.
    pub fn with_nest(nest: Nest) -> MemoryTx {
        MemoryTx { nest: Some(nest), ..MemoryTx::default() }
    }

    /// Each request so far, in order.
    pub fn requests(&self) -> Vec<TxRequest> {
        self.requests.clone()
    }

    /// The results of the nested calls so far.
    pub fn nested(&self) -> Vec<Result<HookReply, HookError>> {
        self.nested.clone()
    }

    fn key(collection: &CollectionName, id: &str) -> (String, String) {
        (collection.to_string(), id.to_string())
    }

    fn apply(&mut self, ops: Vec<Op>) -> Vec<Row> {
        let mut written = Vec::new();
        for op in ops {
            match op {
                Op::Insert { collection, row } => {
                    let id = match row.get("id") {
                        Some(Value::Text(id)) => id.clone(),
                        _ => String::new(),
                    };
                    self.rows.insert(MemoryTx::key(&collection, &id), row.clone());
                    written.push(row);
                }
                Op::Update { collection, id, set } => {
                    let row = self.rows.entry(MemoryTx::key(&collection, id.as_str())).or_default();
                    row.extend(set);
                    written.push(row.clone());
                }
                Op::Delete { collection, id } => {
                    self.rows.remove(&MemoryTx::key(&collection, id.as_str()));
                }
            }
        }
        written
    }
}

/// The text of a request for `MemoryTx::with_seen`: the text of a test request, else its debug form.
fn request_text(request: &TxRequest) -> String {
    match request {
        TxRequest::Sql { text, .. } => text.clone(),
        other => format!("{other:?}"),
    }
}

impl TxServer for MemoryTx {
    fn serve(&mut self, request: TxRequest, session: &mut dyn HookSession) -> TxReply {
        self.requests.push(request.clone());
        if let Some(seen) = &self.seen {
            let _ = seen.send(request_text(&request));
        }
        match request {
            TxRequest::Sql { text, .. } if text == "wait:nest" => {
                if let Some(nest) = self.nest.take() {
                    let result = session.call(nest.call, self, HookDeadline { cpu: nest.cpu, wall: nest.deadline }).reply;
                    self.nested.push(result);
                }
                TxReply::Done
            }
            TxRequest::Sql { text, .. } if self.gate.as_ref().is_some_and(|(name, _)| *name == text) => {
                if let Some((_, gate)) = self.gate.take() {
                    let _waiting = waiting(&format!("the gate of {text} of a MemoryTx"));
                    assert!(gate.recv_timeout(HANG_GUARD).is_ok(), "the gate of {text} was not opened in {HANG_GUARD:?}");
                }
                TxReply::Done
            }
            TxRequest::Get { collection, id, .. } => TxReply::Record(self.rows.get(&MemoryTx::key(&collection, id.as_str())).cloned()),
            TxRequest::Find { collection, .. } => {
                let name = collection.to_string();
                TxReply::Records(self.rows.iter().filter(|((of, _), _)| *of == name).map(|(_, row)| row.clone()).collect())
            }
            TxRequest::Write { ops, .. } => TxReply::Written(self.apply(ops)),
            _ => TxReply::Done,
        }
    }
}

/// The compiled schema of the pool tests: the package `notes` with one collection `notes`. A user reads a note that is
/// not private, or that the user owns.
const POOL_SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

/// The schema of the pool tests.
pub fn pool_schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), POOL_SCHEMA).unwrap()
}

/// The import of the bundles of the pool tests, and `rejectWith(reason, message)`: the error that `reject` of
/// `ferrobase:server` will make (a `FerrobaseError` with the code `rejected`).
pub const POOL_PRELUDE: &str = "import { hooks, jobs } from 'ferrobase:server'
const rejectWith = (reason, message) => {
    const error = new Error(message)
    error.name = 'FerrobaseError'
    error.code = 'rejected'
    error.reason = reason
    return error
}
";

/// The settings of the pool tests: `write_runtimes` write runtimes, no shared thread, the other defaults.
pub fn pool_settings(write_runtimes: usize) -> PoolSettings {
    PoolSettings {
        write_runtimes,
        shared_threads: 0,
        server_sessions: ferrobase_js::default_server_sessions(write_runtimes),
        ..PoolSettings::default()
    }
}

/// A pool for the bundle `POOL_PRELUDE` + `body`, with `settings`, on a held timer: no limit comes by real time.
pub fn pool_with(body: &str, settings: PoolSettings) -> Arc<Pool> {
    pool_timed(body, settings).0
}

/// `pool_with`, and its held timer: a test about a limit moves the timer past the limit.
pub fn pool_timed(body: &str, settings: PoolSettings) -> (Arc<Pool>, Arc<TestTimer>) {
    let timer = TestTimer::held();
    let clock: Arc<dyn HookTimer> = timer.clone();
    match Pool::start_with_timer(bundle(&format!("{POOL_PRELUDE}{body}")), Arc::new(pool_schema()), settings, clock) {
        Ok(pool) => (pool, timer),
        Err(error) => panic!("the pool did not start: {error}"),
    }
}

/// Starts the after runner of `pool` on `db` (ruling 8 of g88): it runs the `after` rows that the commits of `db` store,
/// with `JobSettings::for_after` of the pool's settings. Call it in a tokio runtime.
pub fn after_runner(pool: &Arc<Pool>, db: &Arc<ferrobase_data::Database>) -> Arc<ferrobase_js::Jobs> {
    after_runner_with(pool, db, ferrobase_js::JobSettings::for_after(pool.settings()))
}

/// `after_runner` with `settings` (a test of the attempts or the backlog level gives its own).
pub fn after_runner_with(
    pool: &Arc<Pool>,
    db: &Arc<ferrobase_data::Database>,
    settings: ferrobase_js::JobSettings,
) -> Arc<ferrobase_js::Jobs> {
    ferrobase_js::Jobs::start(pool.clone(), db.clone(), settings)
        .unwrap_or_else(|error| panic!("the after runner did not start: {error:?}"))
}

/// Waits until `after` has no `after` row that runs or is due (`server.hooks.settled()`); a wait past `HANG_GUARD`
/// fails the test.
pub async fn settle(after: &ferrobase_js::Jobs) {
    if tokio::time::timeout(HANG_GUARD, after.idle()).await.is_err() {
        panic!("the after runs did not settle in {HANG_GUARD:?}");
    }
}

/// The collection `notes/notes`.
pub fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

/// The user `alice`.
pub fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

/// A note with the test id of `id`, the title `title`, owned by alice and not private.
pub fn note(id: &str, title: &str) -> Row {
    [
        ("id".to_string(), Value::Text(test_id(id))),
        ("title".to_string(), Value::Text(title.to_string())),
        ("owner".to_string(), Value::Text(test_id("alice"))),
        ("private".to_string(), Value::Bool(false)),
    ]
    .into()
}

/// The origin of a client write of alice.
pub fn origin() -> Origin {
    Origin::client("pool-test".to_string(), alice())
}

/// The origin of a client batch of `user` with the request id `request_id`, as the sync server makes it.
pub fn client_origin(request_id: &str, user: &User) -> Origin {
    Origin::client(request_id.to_string(), user.clone())
}

/// A call of the `before` hook `index` of a create of `record` in `notes/notes`.
pub fn before_at(index: usize, record: Row) -> HookCall {
    HookCall {
        kind: HookKind::Before,
        index,
        collection: notes(),
        operation: Some(Operation::Create),
        input: HookInput::Before { record, old: None },
        origin: origin(),
        authority: ferrobase_data::HookAuthority::User,
    }
}

/// A call of the first registration (index 0) as the `before` hook of a create of `record`.
pub fn before_create(record: Row) -> HookCall {
    before_at(0, record)
}

/// A call of the guard `index` of a create of `values` in `notes/notes`, for alice.
pub fn guard_at(index: usize, values: Row) -> HookCall {
    HookCall {
        kind: HookKind::Guard,
        index,
        collection: notes(),
        operation: Some(Operation::Create),
        input: HookInput::Guard { user: alice(), values: Some(values), old: None },
        origin: origin(),
        authority: ferrobase_data::HookAuthority::User,
    }
}

/// A call of the `beforeCommit` hook `index` of `notes/notes`, with no change.
pub fn before_commit_at(index: usize) -> HookCall {
    HookCall {
        kind: HookKind::BeforeCommit,
        index,
        collection: notes(),
        operation: None,
        input: HookInput::BeforeCommit { changes: Vec::new() },
        origin: origin(),
        authority: ferrobase_data::HookAuthority::User,
    }
}

/// The deadline of a call that must not end by time: `HANG_GUARD` from now. On a held timer it comes only when the test
/// moves the timer that far, and a held wait of a lease ends at its own hang guard. On a real clock it is the hang
/// guard: a failure path only, which no passing test reaches.
pub fn far() -> Instant {
    Instant::now() + HANG_GUARD
}

/// A hook call with a wall end only, and no CPU budget: the deadline of the tests of a lease whose limits come from a
/// moved timer.
pub trait CallUntil {
    /// Runs `call` on `tx` until `wall` (on the clock of the deadlines of the session) and gives its reply.
    fn call_until(&mut self, call: HookCall, tx: &mut dyn TxServer, wall: Instant) -> Result<HookReply, HookError>;
}

impl<S: HookSession + ?Sized> CallUntil for S {
    #[track_caller]
    fn call_until(&mut self, call: HookCall, tx: &mut dyn TxServer, wall: Instant) -> Result<HookReply, HookError> {
        let _waiting = waiting("call_until");
        self.call(call, tx, HookDeadline { cpu: None, wall }).reply
    }
}

/// Runs the hook call `call` of `session` on `tx` with the wall end `deadline` on a new thread: the test moves the timer
/// while the call runs. The receiver gets the result, the session and the server.
pub fn call_on_thread<S: HookSession + Send + 'static>(
    mut session: S,
    call: HookCall,
    mut tx: MemoryTx,
    deadline: Instant,
) -> Receiver<(Result<HookReply, HookError>, S, MemoryTx)> {
    on_thread(move || {
        let result = session.call_until(call, &mut tx, deadline);
        (result, session, tx)
    })
}

/// Runs `work` on a new thread and gives a receiver of its result.
pub fn on_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (sender, receiver) = std::sync::mpsc::channel();
    ferrobase_log::spawn_thread(move || {
        let _ = sender.send(work());
    });
    receiver
}

/// The value of `receiver`; a wait past `HANG_GUARD` fails the test with `what`.
#[track_caller]
pub fn within_guard<T>(receiver: &Receiver<T>, what: &str) -> T {
    let _waiting = waiting(&format!("within_guard: {what}"));
    match receiver.recv_timeout(HANG_GUARD) {
        Ok(value) => value,
        Err(error) => panic!("{what} did not happen in {HANG_GUARD:?}: {error}"),
    }
}

/// Blocks until `done` is true for the counts of `pool`; a wait past `HANG_GUARD` fails the test with the counts.
#[track_caller]
pub fn wait_for(pool: &Arc<Pool>, done: impl Fn(&PoolCounts) -> bool + Send + 'static) {
    let _waiting = waiting("wait_for (the counts of the pool)");
    let waiter = pool.clone();
    let reached = on_thread(move || waiter.wait_for_counts(done));
    if reached.recv_timeout(HANG_GUARD).is_err() {
        panic!("wait_for: the counts of the pool did not come in {HANG_GUARD:?}; now {:?}", pool.counts());
    }
}

/// Blocks until no call of `pool` holds a place of a shared thread. A route call answers at the head of its `Response`,
/// before its call ends and frees its place (`Pool::route`), and an rpc call answers before its place is free too. A
/// helper that calls with `wait: Duration::ZERO` waits for this after each answer: else the next call can find no free
/// place and get `server_busy`.
#[track_caller]
pub fn wait_for_free_places(pool: &Arc<Pool>) {
    wait_for(pool, |counts| counts.shared_calls == 0);
}

/// [`wait_for_free_places`] for an async helper: the wait blocks a thread of the blocking pool, not a worker of the
/// runtime of the test.
pub async fn free_places(pool: &Arc<Pool>) {
    let pool = pool.clone();
    if let Err(error) = ferrobase_log::spawn_blocking(move || wait_for_free_places(&pool)).await {
        std::panic::resume_unwind(error.into_panic());
    }
}

/// Blocks until the thread of the write slot `slot` of `pool` started `count` reloads of its runtime; a wait past
/// `WAIT_GUARD` fails the test.
#[track_caller]
pub fn wait_for_write_reloads(pool: &Pool, slot: usize, count: u64) {
    let _waiting = waiting(&format!("wait_for_write_reloads (slot {slot}, {count} reloads)"));
    pool.wait_for_write_reloads_for_tests(slot, count);
}

/// Blocks until `done` is true for the test counts of the shared threads of `pool` (restarts and held calls); a wait
/// past `HANG_GUARD` fails the test with the counts.
#[track_caller]
pub fn wait_for_shared(pool: &Arc<Pool>, done: impl Fn(&SharedTestCounts) -> bool + Send + 'static) {
    let _waiting = waiting("wait_for_shared (the test counts of the shared threads)");
    let waiter = pool.clone();
    let reached = on_thread(move || waiter.wait_for_shared_counts_for_tests(done));
    if reached.recv_timeout(HANG_GUARD).is_err() {
        panic!("the test counts of the shared threads did not come in {HANG_GUARD:?}; now {:?}", pool.shared_counts_for_tests());
    }
}

/// Blocks until a shared call of `pool` made the request `text`; a wait past `HANG_GUARD` fails the test.
#[track_caller]
pub fn seen(pool: &Arc<Pool>, text: &str) {
    let _waiting = waiting(&format!("seen (the request {text})"));
    let (waiter, wanted) = (pool.clone(), text.to_string());
    let reached = on_thread(move || waiter.wait_for_request_for_tests(&wanted));
    if reached.recv_timeout(HANG_GUARD).is_err() {
        panic!("no shared call made the request {text} in {HANG_GUARD:?}; requests: {:?}", pool.requests_for_tests());
    }
}

/// The memory of one call on a shared thread in the tests: 16 MiB.
pub const CALL_MEMORY: usize = 16 * 1024 * 1024;

/// The settings of the tests of the shared threads: two write runtimes, one of them for a server session (a bundle with
/// jobs or `after` hooks needs one, review 8 of 3a, item 3), `threads` shared threads of `places` places each, a turn
/// limit of 1 h, and no cap for `after` runs.
pub fn shared_settings(threads: usize, places: usize) -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: threads,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: thread_memory(places),
        turn_limit: Duration::from_secs(3600),
        after_calls: 1000,
        ..PoolSettings::default()
    }
}

/// The memory of a shared thread with room for `places` runtimes of `CALL_MEMORY` that have a loaded size of at most
/// 2 MiB (G125). Up to 9 places, the settings give the same count of places.
pub fn thread_memory(places: usize) -> usize {
    places * ferrobase_js::place_bytes(0, CALL_MEMORY) + (places * 2 * 1024 * 1024).min(CALL_MEMORY)
}

/// The tokio runtime of a test of the shared threads: the calls run on it, and the test thread waits on their results.
pub fn tokio_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

/// One hour: no limit of the calls of a `RoutePool` comes.
pub const HOUR: Duration = Duration::from_secs(3600);

/// A pool for the tests of the memory of a call (ruling 16 of user-sql-read): one shared thread of `places` places of
/// 16 MiB, a held timer and no idle runtime. Each package has the route memory that the test gives (its
/// `routeMemoryMb`), the route `GET /big/:gate`, which waits at its gate, and the job `hold`, which waits at the gate
/// `job`; a body of the test follows in the entry of each package. The log of the pool and of its calls goes to
/// `events`.
pub struct RoutePool {
    pub pool: Arc<Pool>,
    pub runtime: tokio::runtime::Runtime,
    pub events: Events,
}

impl RoutePool {
    /// The pool of the packages `packages` (a name and its route memory in bytes), with `places` places and `body` in
    /// each entry.
    pub fn start(packages: &[(&str, Option<usize>)], places: usize, body: &str) -> RoutePool {
        RoutePool::start_with(packages, PoolSettings { idle_runtimes: 0, ..shared_settings(1, places) }, body)
    }

    /// As `start`, with the settings `settings`.
    pub fn start_with(packages: &[(&str, Option<usize>)], settings: PoolSettings, body: &str) -> RoutePool {
        let code = format!(
            "import {{ routes, jobs }} from 'ferrobase:server'
routes.get('/big/:gate', async (request, ctx) => {{ await __test.wait(ctx.params.gate); return new Response('big') }}, {{ public: true }})
jobs.define('hold', async () => {{ await __test.wait('job'); return 'held' }})
{body}"
        );
        let names: Vec<PackageName> = packages.iter().map(|(name, _)| PackageName::parse(name).unwrap()).collect();
        let bundle = Bundle {
            modules: names
                .iter()
                .map(|name| ferrobase_js::BundleModule { name: ferrobase_js::module_of(name), code: code.clone(), map: None })
                .collect(),
            packages: names
                .iter()
                .map(|name| ferrobase_js::BundlePackage { package: name.clone(), entry: ferrobase_js::module_of(name) })
                .collect(),
            access: ferrobase_data::PackageAccess::new(names.iter().map(|name| (name.clone(), Default::default())).collect()),
            grants: ferrobase_data::PackageGrants::app_code(names.clone()),
            build_id: "route-memory".to_string(),
            build: ferrobase_data::BuildIdentity::unknown(),
            step_modules: Default::default(),
            route_memory: names
                .iter()
                .zip(packages)
                .filter_map(|(name, (_, memory))| memory.map(|memory| (name.clone(), memory)))
                .collect(),
        };
        let events = collect_events();
        let pool = Pool::start_with_timer(bundle, Arc::new(pool_schema()), settings, TestTimer::held())
            .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
        let runtime = tokio_runtime_with(&events);
        RoutePool { pool, runtime, events }
    }

    /// The route call `GET path` of the package `package` as a task. It waits for its place with no bound (a held
    /// timer), and no limit of the call comes.
    pub fn spawn_route(&self, package: &str, path: &str) -> tokio::task::JoinHandle<ferrobase_js::RouteResponse> {
        self.spawn_route_waiting(package, path, HOUR)
    }

    /// As `spawn_route`, with the longest wait for a place `wait` (`Duration::ZERO`: the call takes a place at once or
    /// gets `server_busy`).
    pub fn spawn_route_waiting(&self, package: &str, path: &str, wait: Duration) -> tokio::task::JoinHandle<ferrobase_js::RouteResponse> {
        let matched = match self.pool.find_route(package, "GET", path) {
            ferrobase_js::RouteLookup::Found(found) => found,
            other => panic!("GET {path} of {package} finds no route: {other:?}"),
        };
        let request = ferrobase_js::RouteRequest {
            matched,
            method: "GET".to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: None,
            client: None,
            body: None,
            request_id: format!("request-{package}-{path}"),
            session_slot: None,
        };
        let limits = ferrobase_js::RouteLimits { call: HOUR, call_wall: HOUR, stream_call: HOUR, wait };
        let pool = self.pool.clone();
        ferrobase_log::spawn_on(self.runtime.handle(), async move { pool.route(request, limits).await })
    }

    /// The answer of a route task.
    pub fn answer(&self, call: tokio::task::JoinHandle<ferrobase_js::RouteResponse>) -> ferrobase_js::RouteResponse {
        self.runtime
            .block_on(async { tokio::time::timeout(HANG_GUARD, call).await.expect("an answer in HANG_GUARD").expect("the task ended") })
    }

    /// The status of the answer of a route task; an error answer fails the test.
    pub fn status(&self, call: tokio::task::JoinHandle<ferrobase_js::RouteResponse>) -> u16 {
        match self.answer(call) {
            ferrobase_js::RouteResponse::Head { status, .. } => status,
            ferrobase_js::RouteResponse::Error { status, code, message, .. } => panic!("an error answer: {status} {code}: {message}"),
        }
    }
}

/// The top-level call of the job `name` of `pool`, with an empty payload and the limit `limit`. It is not a job run:
/// it has no job id, so its writes have no key.
pub fn job_call(pool: &Pool, name: &str, limit: Duration) -> TopCall {
    let package = ferrobase_data::PackageName::parse("notes").unwrap();
    assert!(pool.registrations().job_of(&package, name).is_some(), "no job {name}");
    TopCall {
        target: TopTarget::Job { package, name: name.to_string() },
        input: format!("{{\"payload\":null,\"job\":{{\"id\":null,\"name\":\"{name}\",\"attempt\":1}}}}"),
        origin: Origin::new(format!("job-{name}"), None),
        limit,
        wall_limit: ferrobase_js::call_backstop(limit),
        job: None,
        route: None,
        seq: None,
        listener: None,
    }
}

/// Runs the job `name` on a place of the class `Job` on `runtime`, with the limit `limit`, and gives a receiver of
/// the result. `None` in the result: the pool gave no place.
pub fn spawn_job(
    runtime: &tokio::runtime::Runtime,
    pool: &Arc<Pool>,
    name: &str,
    limit: Duration,
) -> Receiver<Option<Result<String, CallError>>> {
    spawn_call(runtime, pool, name, limit, Class::Job)
}

/// As `spawn_job`, on a place of the class `class`.
pub fn spawn_call(
    runtime: &tokio::runtime::Runtime,
    pool: &Arc<Pool>,
    name: &str,
    limit: Duration,
    class: Class,
) -> Receiver<Option<Result<String, CallError>>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let (pool, call) = (pool.clone(), job_call(pool, name, limit));
    ferrobase_log::spawn_on(runtime.handle(), async move {
        // The job is named by its name: each attempt finds it in the table of its place's generation.
        let result = match pool.place(class).await {
            Some(place) => Some(place.run(call).await),
            None => None,
        };
        let _ = sender.send(result);
    });
    receiver
}

/// The result of a job of `spawn_job`; a wait past `HANG_GUARD`, or no place, fails the test.
#[track_caller]
pub fn job_result(receiver: &Receiver<Option<Result<String, CallError>>>, what: &str) -> Result<String, CallError> {
    within_guard(receiver, what).unwrap_or_else(|| panic!("{what}: the pool gave no place"))
}

/// The read of the auth event log of the tests of `ctx.auth.events`: it records each call (the caller and the filter), and
/// answers a caller of the role `admin` with one row and each other caller `forbidden`, as the binary does for a manager
/// and a member.
pub struct RecordingEvents {
    calls: Mutex<Vec<(ferrobase_js::RouteIdentity, ferrobase_js::auth_events::AuthEventsFilter)>>,
    /// The number of calls that reached the service.
    arrivals: tokio::sync::watch::Sender<usize>,
    /// While false, a call does not end until the test opens the gate.
    gate: tokio::sync::watch::Sender<bool>,
}

impl Default for RecordingEvents {
    fn default() -> Self {
        Self { calls: Mutex::default(), arrivals: tokio::sync::watch::channel(0).0, gate: tokio::sync::watch::channel(true).0 }
    }
}

impl RecordingEvents {
    /// The calls so far, in order.
    pub fn calls(&self) -> Vec<(ferrobase_js::RouteIdentity, ferrobase_js::auth_events::AuthEventsFilter)> {
        self.calls.lock().unwrap().clone()
    }

    /// From now on, a call does not end until `release`.
    pub fn hold(&self) {
        self.gate.send_replace(false);
    }

    /// Ends the held calls and each call after.
    pub fn release(&self) {
        self.gate.send_replace(true);
    }

    /// Waits until `count` calls have reached the service (an event, not a time).
    pub async fn arrived(&self, count: usize) {
        let _waiting = waiting(&format!("RecordingEvents::arrived ({count} calls)"));
        let mut arrivals = self.arrivals.subscribe();
        if tokio::time::timeout(HANG_GUARD, arrivals.wait_for(|arrived| *arrived >= count)).await.is_err() {
            panic!("{count} calls did not reach the service in {HANG_GUARD:?}");
        }
    }
}

impl ferrobase_js::auth_events::AppAuthEvents for RecordingEvents {
    fn events(
        &self,
        caller: ferrobase_js::RouteIdentity,
        filter: ferrobase_js::auth_events::AuthEventsFilter,
    ) -> ferrobase_js::auth_events::AuthEventsFuture {
        let admin = caller.user.role == "admin";
        let user = caller.user.id.to_string();
        self.calls.lock().unwrap().push((caller, filter));
        self.arrivals.send_modify(|count| *count += 1);
        let mut gate = self.gate.subscribe();
        Box::pin(async move {
            // The sender lives as long as the service, which outlives each call.
            let _ = gate.wait_for(|open| *open).await;
            if admin {
                Ok(serde_json::json!({ "events": [{ "id": 7, "event": "sign_in", "user": user }], "next": null }))
            } else {
                Err(ferrobase_js::auth_events::AuthEventsRefusal {
                    code: "forbidden",
                    message: "only a superuser, a manager or a role with an operator group can read the auth event log".to_string(),
                })
            }
        })
    }
}
