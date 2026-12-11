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

use tracing_subscriber::fmt::MakeWriter;

type Buffer = Arc<Mutex<Vec<u8>>>;

thread_local! {
    /// The buffer of the capture that is live on this thread, if any.
    static CURRENT: RefCell<Option<Buffer>> = const { RefCell::new(None) };
}

/// The capture of the lines that this thread logs while it is live; dropping it stops the capture (an outer capture of
/// the thread, if any, is live again).
pub struct Capture {
    buffer: Buffer,
    outer: Option<Buffer>,
}

impl Capture {
    /// Starts a capture on this thread. The first capture of the process installs the global subscriber (`INFO` and
    /// up, no colours); it panics when another global subscriber is installed.
    #[must_use]
    pub fn start() -> Self {
        static INSTALLED: OnceLock<()> = OnceLock::new();
        INSTALLED.get_or_init(|| {
            let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(ThreadWriter).finish();
            if tracing::subscriber::set_global_default(subscriber).is_err() {
                panic!("the test log capture needs the global tracing subscriber, and another one is installed");
            }
        });
        // A thread that registered a callsite while the global subscriber was being installed can have cached
        // "never" for it; a rebuild asks this thread's default, which is the global subscriber now.
        tracing::callsite::rebuild_interest_cache();
        let buffer = Buffer::default();
        let outer = CURRENT.with(|current| current.replace(Some(Arc::clone(&buffer))));
        Self { buffer, outer }
    }

    /// The text that this capture holds now.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.buffer.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let outer = self.outer.take();
        CURRENT.with(|current| *current.borrow_mut() = outer);
    }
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
        ThreadLines(CURRENT.with(|current| current.borrow().clone()))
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
