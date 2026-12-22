//! Test support: the `tracing` events that a piece of work emits, with their fields and their spans (the way of
//! `omnidoc-testlog`; docs/specs/2026-12-06-js-runtime-3-design.md, section 12.2, item 8).
//!
//! A capture has its own dispatcher. It sees the events of the thread that runs the work, and of each other thread that
//! runs with that dispatcher: a thread that carries the context of its caller (`ferrobase_js::TraceContext`), or a
//! thread that a runtime thread of the pool took it from at its start. Tests that run in parallel do not see the
//! events of each other.
//!
//! A span keeps its fields in the registry's extensions of the span, behind an `Arc`, and each event holds the `Arc` of
//! each of its spans. So a field that a span records after the event (`duration_us`, `outcome`) is in the event's span
//! list, which a capture reads at its end.
//!
//! [`hello`] reads the ALPN protocols that a TLS client offers (the tests of the clients that speak HTTP/1.1 only).
//! [`child`] starts a child that holds a copy of the descriptor of a file (the tests of the file locks).
//! [`temp`] makes the temporary directories of the tests, mode 0700 ([`private_tempdir`]).

pub mod child;
pub mod hello;
pub mod temp;

pub use child::ChildWithCopy;
pub use temp::{private_tempdir, private_tempdir_in, private_tempdir_in_with_prefix, private_tempdir_with_prefix};

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use tracing::field::{Field, Visit};
use tracing::instrument::WithSubscriber;
use tracing::span::{Attributes, Id, Record};
use tracing::{Dispatch, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

/// One event of the log.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// The level.
    pub level: tracing::Level,
    /// The target.
    pub target: String,
    /// The message.
    pub message: String,
    /// The fields other than the message, as text.
    pub fields: BTreeMap<String, String>,
    /// The spans of the event, the outermost first, each with its fields.
    pub spans: Vec<(String, BTreeMap<String, String>)>,
}

impl Event {
    /// The value of the field `name`.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }

    /// True when the message is `name`, or starts with `name` and a colon (an event of the runtime:
    /// `floating_promise: …`).
    #[must_use]
    pub fn is(&self, name: &str) -> bool {
        self.message.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
    }

    /// The fields of the innermost span of the event with the name `name`.
    #[must_use]
    pub fn span(&self, name: &str) -> Option<&BTreeMap<String, String>> {
        self.spans.iter().rev().find(|(span, _)| span == name).map(|(_, fields)| fields)
    }
}

/// One span of the log, with the fields that it has at the end of the capture.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// The name.
    pub name: String,
    /// The level.
    pub level: tracing::Level,
    /// The fields.
    pub fields: BTreeMap<String, String>,
}

/// The events of a capture, in order, and its spans, in the order in which they were made.
pub struct Captured {
    /// The events.
    pub events: Vec<Event>,
    /// The spans, also the spans with no event.
    pub spans: Vec<Span>,
}

impl Captured {
    /// The spans with the name `name`, in the order in which they were made.
    #[must_use]
    pub fn spans_named(&self, name: &str) -> Vec<&Span> {
        self.spans.iter().filter(|span| span.name == name).collect()
    }

    /// The events whose message is `message`, or starts with `message` and a colon.
    #[must_use]
    pub fn events_named(&self, message: &str) -> Vec<&Event> {
        self.events.iter().filter(|event| event.is(message)).collect()
    }

    /// The fields of the innermost span of `event` with the name `name`.
    #[must_use]
    pub fn span<'a>(&self, event: &'a Event, name: &str) -> Option<&'a BTreeMap<String, String>> {
        event.span(name)
    }
}

/// Runs `work` and returns the events of each thread that it reached.
pub fn capture<T>(work: impl FnOnce() -> T) -> (Captured, T) {
    let (log, dispatch) = new_capture();
    let result = tracing::dispatcher::with_default(&dispatch, work);
    (log.captured(), result)
}

/// Awaits `work` and returns the events of each thread that it reached. The dispatcher of the capture is also the
/// default of the thread that awaits, until `work` ends: so a task that `work` spawns on a current-thread runtime
/// (`#[tokio::test]`) is captured too. On a multi-thread runtime only the threads that carry the context of the work
/// are captured.
#[expect(clippy::disallowed_methods, reason = "the default is set for the whole await")]
pub async fn capture_async<T>(work: impl Future<Output = T>) -> (Captured, T) {
    let (log, dispatch) = new_capture();
    let result = {
        let _default = tracing::dispatcher::set_default(&dispatch);
        work.with_subscriber(dispatch.clone()).await
    };
    (log.captured(), result)
}

/// A capture that lasts until its drop, for a test that reads the events while its work goes on. The dispatcher of
/// the capture is the default of the thread that starts it until the drop.
pub struct Capturing {
    log: Arc<Log>,
    dispatch: Dispatch,
    _default: tracing::dispatcher::DefaultGuard,
}

impl Capturing {
    /// Starts a capture on this thread.
    #[must_use]
    pub fn start() -> Capturing {
        let (log, dispatch) = new_capture();
        let default = tracing::dispatcher::set_default(&dispatch);
        Capturing { log, dispatch, _default: default }
    }

    /// The dispatcher of the capture, for a thread that must send its events here (a worker of a tokio runtime).
    #[must_use]
    pub fn dispatch(&self) -> &Dispatch {
        &self.dispatch
    }

    /// The events so far.
    #[must_use]
    pub fn captured(&self) -> Captured {
        self.log.captured()
    }

    /// Each event so far.
    #[must_use]
    pub fn all(&self) -> Vec<Event> {
        self.captured().events
    }

    /// The events so far whose message is `name`, or starts with `name` and a colon.
    #[must_use]
    pub fn named(&self, name: &str) -> Vec<Event> {
        self.all().into_iter().filter(|event| event.is(name)).collect()
    }

    /// The spans that the capture closes, also after the drop of the capture.
    #[must_use]
    pub fn closes(&self) -> Closes {
        self.log.closes.clone()
    }
}

/// The names of the spans that a capture closed (`on_close` of its registry), in the order of the closes.
#[derive(Clone, Default)]
pub struct Closes(Arc<Mutex<Vec<String>>>);

impl Closes {
    /// The names, sorted.
    #[must_use]
    pub fn sorted(&self) -> Vec<String> {
        let mut names = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        names.sort();
        names
    }
}

/// A new capture that is the default of no thread: its dispatcher, and the spans that it closes. For a test of which
/// dispatcher closes a span.
#[must_use]
pub fn closing() -> (Dispatch, Closes) {
    let (log, dispatch) = new_capture();
    (dispatch, log.closes.clone())
}

/// The name, the level and the fields of one span, which its events share.
struct SpanData {
    name: &'static str,
    level: tracing::Level,
    fields: BTreeMap<String, String>,
}

type SharedSpan = Arc<Mutex<SpanData>>;

fn lock(span: &SharedSpan) -> MutexGuard<'_, SpanData> {
    span.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An event as the layer keeps it: its spans are read at the end.
struct Raw {
    level: tracing::Level,
    target: String,
    message: String,
    fields: BTreeMap<String, String>,
    spans: Vec<SharedSpan>,
}

/// The events and the spans of one capture.
#[derive(Default)]
struct Log {
    events: Mutex<Vec<Raw>>,
    spans: Mutex<Vec<SharedSpan>>,
    closes: Closes,
}

impl Log {
    fn captured(&self) -> Captured {
        let spans = self
            .spans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|span| {
                let span = lock(span);
                Span { name: span.name.to_string(), level: span.level, fields: span.fields.clone() }
            })
            .collect();
        let raw = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        let events = raw
            .iter()
            .map(|raw| Event {
                level: raw.level,
                target: raw.target.clone(),
                message: raw.message.clone(),
                fields: raw.fields.clone(),
                spans: raw
                    .spans
                    .iter()
                    .map(|span| {
                        let span = lock(span);
                        (span.name.to_string(), span.fields.clone())
                    })
                    .collect(),
            })
            .collect();
        Captured { events, spans }
    }
}

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let mut text = String::new();
        let _ = write!(text, "{value:?}");
        self.0.insert(field.name().to_string(), text);
    }
}

/// The layer of a capture.
struct Capture(Arc<Log>);

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Capture {
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        let mut fields = BTreeMap::new();
        attributes.record(&mut Fields(&mut fields));
        if let Some(span) = context.span(id) {
            let metadata = attributes.metadata();
            let data: SharedSpan = Arc::new(Mutex::new(SpanData { name: metadata.name(), level: *metadata.level(), fields }));
            self.0.spans.lock().unwrap_or_else(PoisonError::into_inner).push(data.clone());
            span.extensions_mut().insert(data);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, context: Context<'_, S>) {
        if let Some(span) = context.span(id)
            && let Some(data) = span.extensions().get::<SharedSpan>()
        {
            values.record(&mut Fields(&mut lock(data).fields));
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, context: Context<'_, S>) {
        let mut fields = BTreeMap::new();
        event.record(&mut Fields(&mut fields));
        let message = fields.remove("message").unwrap_or_default();
        let spans = context
            .event_scope(event)
            .map(|scope| scope.from_root().filter_map(|span| span.extensions().get::<SharedSpan>().cloned()).collect())
            .unwrap_or_default();
        let metadata = event.metadata();
        let raw = Raw { level: *metadata.level(), target: metadata.target().to_string(), message, fields, spans };
        self.0.events.lock().unwrap_or_else(PoisonError::into_inner).push(raw);
    }

    fn on_close(&self, id: Id, context: Context<'_, S>) {
        if let Some(span) = context.span(&id) {
            self.0.closes.0.lock().unwrap_or_else(PoisonError::into_inner).push(span.name().to_string());
        }
    }
}

/// A new capture: its log and its dispatcher.
fn new_capture() -> (Arc<Log>, Dispatch) {
    keep_call_sites_open();
    let log = Arc::new(Log::default());
    let dispatch = Dispatch::new(tracing_subscriber::registry().with(Capture(log.clone())));
    (log, dispatch)
}

/// A dispatcher that lives as long as the process and is interested in nothing. When a process has one scoped
/// dispatcher only, `tracing` takes the default of the current thread for the interest of a call site that it
/// registers: a thread with no subscriber that reaches a call site first makes the call site "never", and a capture on
/// another thread loses its events. With two, the interest of a call site comes from each live dispatcher
/// ("sometimes"), and each event asks the dispatcher of its own thread.
///
/// Each capture calls it. A test with a subscriber of its own (the fmt layer of the binary) calls it first.
pub fn keep_call_sites_open() {
    static NONE: OnceLock<Dispatch> = OnceLock::new();
    NONE.get_or_init(|| Dispatch::new(tracing::subscriber::NoSubscriber::default()));
}

#[cfg(test)]
mod tests {
    use super::capture;

    /// What `ferrobase_js::TraceContext` carries to another thread: the dispatcher and the span of the caller.
    fn carried() -> (tracing::Dispatch, tracing::Span) {
        (tracing::dispatcher::get_default(Clone::clone), tracing::Span::current())
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "the test needs plain threads: one with a context that it carries itself, one with none")]
    fn an_event_of_a_spawned_thread_with_a_trace_context_is_captured() {
        let (logs, ()) = capture(|| {
            let span = tracing::info_span!("call", id = 7, outcome = tracing::field::Empty);
            let (dispatch, inner) = span.in_scope(carried);
            std::thread::spawn(move || {
                tracing::dispatcher::with_default(&dispatch, || inner.in_scope(|| tracing::info!(count = 3, "on the thread")));
            })
            .join()
            .unwrap();
            // A thread with no context is not captured.
            std::thread::spawn(|| tracing::info!("lost")).join().unwrap();
            span.record("outcome", "ok");
        });
        assert_eq!(logs.events.len(), 1, "{:?}", logs.events);
        let event = &logs.events[0];
        assert_eq!((event.level, event.message.as_str()), (tracing::Level::INFO, "on the thread"));
        assert_eq!(event.fields["count"], "3");
        assert_eq!(event.spans.len(), 1);
        let (name, fields) = &event.spans[0];
        assert_eq!(name, "call");
        assert_eq!((fields["id"].as_str(), fields["outcome"].as_str()), ("7", "ok"), "a field recorded late is read at the end");
        let spans = logs.spans_named("call");
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].level, spans[0].fields["outcome"].as_str()), (tracing::Level::INFO, "ok"));
    }
}
