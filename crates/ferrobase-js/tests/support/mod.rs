//! Test support for the call engine of a runtime thread: a driver of the events of calls, a timer that only the test
//! moves, the gates and flags of `__test`, and a capture of the log.
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferrobase_data::{HookTimer, Origin};
use ferrobase_js::{Bundle, CallEnd, CallEvent, CallStart, CallTarget, RuntimeKind, RuntimeSettings, RuntimeThread};
use tracing_subscriber::layer::SubscriberExt;

/// The longest wait for one event. It is a failure path only: no passing test waits this long.
pub const HANG_GUARD: Duration = Duration::from_secs(60);

/// A hook timer whose time is the time of its creation plus what the test added with `advance`.
pub struct TestTimer {
    base: Instant,
    offset: Mutex<Duration>,
}

impl TestTimer {
    /// A timer at the time of now.
    pub fn new() -> Arc<TestTimer> {
        Arc::new(TestTimer { base: Instant::now(), offset: Mutex::new(Duration::ZERO) })
    }

    /// Moves the time forward by `by`.
    pub fn advance(&self, by: Duration) {
        *self.offset.lock().unwrap() += by;
    }
}

impl HookTimer for TestTimer {
    fn now(&self) -> Instant {
        self.base + *self.offset.lock().unwrap()
    }
}

/// A bundle of the text `code`.
pub fn bundle(code: &str) -> Bundle {
    Bundle { code: code.to_string(), map: None, build_id: "engine-test".to_string() }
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

/// The input of a call: an empty context object.
pub const NO_INPUT: &str = "{}";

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
            origin: Origin { request_id: format!("call-{id}"), caller: None, depth: 0 },
            deadline,
            events,
        }
    }

    /// Begins the top-level call `id` of `target` with no input, with the deadline `far()`.
    pub fn begin(&mut self, thread: &RuntimeThread, id: u64, target: CallTarget) {
        let deadline = self.far();
        self.begin_with(thread, id, None, target, NO_INPUT, deadline);
    }

    /// Begins a call.
    pub fn begin_with(&mut self, thread: &RuntimeThread, id: u64, parent: Option<u64>, target: CallTarget, input: &str, deadline: Instant) {
        let call = self.call(id, parent, target, input, deadline);
        assert!(thread.begin(call).is_ok(), "the thread ended before the begin of call {id}");
    }

    /// The next event of the call `id`; `None` when its channel disconnected. A wait past `HANG_GUARD` fails the test.
    pub fn next(&mut self, id: u64) -> Option<CallEvent> {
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
            Some(CallEvent::Request { request, text }) => (request, text),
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

/// One event of the log, with its level, target and fields.
#[derive(Debug, Clone)]
pub struct Event {
    pub level: tracing::Level,
    pub target: String,
    pub fields: Vec<(String, String)>,
}

impl Event {
    /// The value of the field `name`.
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(field, _)| field == name).map(|(_, value)| value.as_str())
    }

    /// True when the message of the event starts with `name`.
    pub fn is(&self, name: &str) -> bool {
        self.field("message").is_some_and(|message| message.starts_with(name))
    }
}

#[derive(Clone, Default)]
struct Collect(Arc<Mutex<Vec<Event>>>);

struct Fields<'a>(&'a mut Vec<(String, String)>);

impl tracing::field::Visit for Fields<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push((field.name().to_string(), value.to_string()));
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_string(), format!("{value:?}")));
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Collect {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut fields = Vec::new();
        event.record(&mut Fields(&mut fields));
        let metadata = event.metadata();
        self.0.lock().unwrap().push(Event { level: *metadata.level(), target: metadata.target().to_string(), fields });
    }
}

/// The events of the log from the call of `collect_events` until the drop of the value. A runtime thread that starts
/// in that time sends its events here too: it takes the dispatcher of the thread that starts it.
pub struct Events {
    collect: Collect,
    _guard: tracing::subscriber::DefaultGuard,
}

impl Events {
    /// Each event so far.
    pub fn all(&self) -> Vec<Event> {
        self.collect.0.lock().unwrap().clone()
    }

    /// Each event so far whose message starts with `name`.
    pub fn named(&self, name: &str) -> Vec<Event> {
        self.all().into_iter().filter(|event| event.is(name)).collect()
    }
}

/// Starts a capture of the log of this thread.
pub fn collect_events() -> Events {
    keep_call_sites_open();
    let collect = Collect::default();
    let subscriber = tracing_subscriber::registry().with(collect.clone());
    let guard = tracing::subscriber::set_default(subscriber);
    Events { collect, _guard: guard }
}

/// A subscriber that wants each call site "sometimes" and no event.
struct Sometimes;

impl tracing::Subscriber for Sometimes {
    fn register_callsite(&self, _: &'static tracing::Metadata<'static>) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        false
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, _: &tracing::Event<'_>) {}

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// The tests of one binary run at one time on many threads, most with no subscriber. tracing keeps one interest for
/// each call site: a call site that a thread with no subscriber reaches while no other dispatcher lives can be cached
/// as "never". A dispatcher that lives for the whole run and wants each call site "sometimes" makes tracing ask the
/// current dispatcher at each event.
fn keep_call_sites_open() {
    static OPEN: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
    OPEN.get_or_init(|| tracing::Dispatch::new(Sometimes));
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
    if std::env::var(variable).ok().as_deref() != Some(name) {
        return false;
    }
    // The test harness writes the name of the test with no line end before the first line of the child.
    println!();
    let (keep, never) = std::sync::mpsc::channel::<()>();
    std::mem::forget(keep);
    std::thread::spawn(move || {
        if never.recv_timeout(HANG_GUARD).is_err() {
            println!("WATCHDOG: a step of the child did not return");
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

/// Runs the test `name` of this binary in a child process, with `variable` set to `name`.
pub fn run_child(variable: &str, name: &str) -> Child {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads", "1"])
        .env(variable, name)
        .output()
        .unwrap();
    Child {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}
