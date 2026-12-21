//! The log capture of the tests (feature `test-support`): one `tracing` subscriber for the whole process, whose lines
//! go to the capture of the thread that logs them.
//!
//! Why not a scoped subscriber for each test (`tracing::subscriber::with_default`): `tracing` caches the interest of
//! each callsite when a thread hits it first. While one scoped subscriber is live, a thread with no subscriber that
//! hits a callsite first caches "never" for it (the cache asks only the default of the thread that registers), and
//! the thread of the scoped subscriber then misses its own line. Tests run on parallel threads, so a warning test
//! failed only when another test hit the same callsite first. With one global subscriber, each thread's default is
//! that subscriber, so no thread caches "never" for a line that a capture can want.
use std::{
    cell::RefCell,
    io::Write,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

use tracing::{Level, Metadata, subscriber::Interest};
use tracing_subscriber::{Layer, filter::DynFilterFn, fmt::MakeWriter, layer::SubscriberExt};

type Buffer = Arc<Mutex<Vec<u8>>>;

/// A capture that is live on a thread: its buffer, and the most verbose level that it takes.
#[derive(Clone)]
struct Live {
    buffer: Buffer,
    level: Level,
}

thread_local! {
    /// The capture that is live on this thread, if any.
    static CURRENT: RefCell<Option<Live>> = const { RefCell::new(None) };
}

/// Whether the capture of this thread takes an event or a span of `meta`. A span of `INFO` and up is always kept, so the
/// context of a line is the same for each capture.
fn wanted(meta: &Metadata<'_>) -> bool {
    let live = CURRENT.with(|current| current.borrow().as_ref().is_some_and(|live| *meta.level() <= live.level));
    live || (meta.is_span() && *meta.level() <= Level::INFO)
}

/// The capture of the lines that this thread logs while it is live; dropping it stops the capture (an outer capture of
/// the thread, if any, is live again).
///
/// It captures the lines of the thread that started it only: a line that another thread logs (a thread that the code
/// under test spawns, a task of a multi-thread runtime) goes to that thread's capture, or nowhere. A test of such a
/// line starts a capture on that thread. A capture must be dropped on the thread that started it: its drop on another
/// thread panics.
pub struct Capture {
    buffer: Buffer,
    outer: Option<Live>,
    thread: std::thread::ThreadId,
}

impl Capture {
    /// Starts a capture of `INFO` and up on this thread. The first capture of the process installs the global
    /// subscriber (no colours; each line is checked against the capture of its thread when it is logged); it panics
    /// when another global subscriber is installed.
    #[must_use]
    pub fn start() -> Self {
        Self::start_at(Level::INFO)
    }

    /// Starts a capture of every level on this thread, `TRACE` included (a check that a text is in no line at all).
    #[must_use]
    pub fn start_all() -> Self {
        Self::start_at(Level::TRACE)
    }

    fn start_at(level: Level) -> Self {
        install();
        let buffer = Buffer::default();
        let outer = CURRENT.with(|current| current.replace(Some(Live { buffer: Arc::clone(&buffer), level })));
        Self { buffer, outer, thread: std::thread::current().id() }
    }

    /// The text that this capture holds now.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.buffer.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // On another thread the capture would put that thread's capture back and leave its own thread's live.
        assert!(
            std::thread::current().id() == self.thread || std::thread::panicking(),
            "a test log capture must be dropped on the thread that started it"
        );
        let outer = self.outer.take();
        CURRENT.with(|current| *current.borrow_mut() = outer);
    }
}

/// Installs the global subscriber of the captures, once for the process; it panics when another global subscriber is
/// installed.
fn install() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        // `sometimes` for each callsite: the filter asks the capture of the logging thread at each event, so no
        // thread caches an answer that another thread's capture does not want.
        let filter = DynFilterFn::new(|meta: &Metadata<'_>, _| wanted(meta)).with_callsite_filter(|_| Interest::sometimes());
        let layer = tracing_subscriber::fmt::layer().with_ansi(false).with_writer(ThreadWriter).with_filter(filter);
        if tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer)).is_err() {
            panic!("the test log capture needs the global tracing subscriber, and another one is installed");
        }
    });
    // A thread that registered a callsite while the global subscriber was being installed can have cached
    // "never" for it; a rebuild asks this thread's default, which is the global subscriber now.
    tracing::callsite::rebuild_interest_cache();
}

/// Runs `work` with `subscriber` as the default of this thread: for a test that needs a subscriber of its own (the
/// text format of the binary). A test must not call `tracing::subscriber::with_default` itself.
///
/// It installs the global subscriber of the captures first. A scoped subscriber that `tracing` registers while no
/// global subscriber is installed makes the interest of each callsite "always" (each live dispatcher wants it). Then
/// a thread whose default is the no-op dispatcher makes real spans, each with the id `Id(57005)`, and does not ask
/// whether they are enabled. When a capture later installs the global subscriber, a span that such a thread holds
/// (the bundle span of a Rolldown build) becomes the parent of a span of the global subscriber, whose registry panics:
/// "tried to clone Id(57005), but no span exists". With the global subscriber first, it stays a live dispatcher whose
/// interest is "sometimes", so no callsite is "always": the no-op dispatcher is asked, and makes no span.
pub fn scoped<R>(subscriber: impl tracing::Subscriber + Send + Sync + 'static, work: impl FnOnce() -> R) -> R {
    install();
    tracing::subscriber::with_default(subscriber, work)
}

/// Runs `call` under a capture of this thread and gives its result and the text that it logged.
pub fn capture<R>(call: impl FnOnce() -> R) -> (R, String) {
    let capture = Capture::start();
    let result = call();
    (result, capture.text())
}

/// The writer of the global subscriber: the buffer of the capture of the logging thread, or nothing.
struct ThreadWriter;

impl<'a> MakeWriter<'a> for ThreadWriter {
    type Writer = ThreadLines;

    fn make_writer(&'a self) -> Self::Writer {
        ThreadLines(CURRENT.with(|current| current.borrow().as_ref().map(|live| Arc::clone(&live.buffer))))
    }
}

/// The lines of one event, for the capture of its thread; with no capture they are dropped.
struct ThreadLines(Option<Buffer>);

impl Write for ThreadLines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if let Some(buffer) = &self.0 {
            buffer.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_has_the_lines_of_its_thread_only() {
        let capture = Capture::start();
        tracing::info!("the test thread");
        ferrobase_log::spawn_thread(|| tracing::info!("another thread")).join().unwrap();
        let text = capture.text();
        assert!(text.contains("the test thread"), "{text}");
        assert!(!text.contains("another thread"), "{text}");
    }

    /// Review 16 of 5e, item 6: a capture of every level has the `TRACE` and `DEBUG` lines of its thread; a plain capture
    /// has `INFO` and up only.
    #[test]
    fn a_capture_of_every_level_has_the_trace_lines() {
        let all = Capture::start_all();
        tracing::trace!("a trace line");
        tracing::debug!("a debug line");
        let text = all.text();
        assert!(text.contains("a trace line") && text.contains("a debug line"), "{text}");
        drop(all);
        let plain = Capture::start();
        tracing::debug!("a second debug line");
        tracing::info!("an info line");
        let text = plain.text();
        assert!(!text.contains("a second debug line") && text.contains("an info line"), "{text}");
    }

    /// Review 17, item 8: a capture that is dropped on another thread would put that thread's capture back, and leave
    /// its own thread's capture live: it panics.
    #[test]
    fn a_capture_dropped_on_another_thread_panics() {
        let capture = Capture::start();
        let error = ferrobase_log::spawn_thread(move || drop(capture)).join().expect_err("the drop on another thread panics");
        let message =
            error.downcast_ref::<String>().cloned().or_else(|| error.downcast_ref::<&str>().map(ToString::to_string)).unwrap_or_default();
        assert!(message.contains("must be dropped on the thread that started it"), "{message}");
        // This thread's capture is still the one that it started; end it here.
        CURRENT.with(|current| *current.borrow_mut() = None);
    }
}
