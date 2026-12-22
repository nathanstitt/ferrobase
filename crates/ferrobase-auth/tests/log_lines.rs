//! The log lines of a test. The process has one `tracing` subscriber, set at the first call, so that the lines of the
//! blocking threads and of the worker threads of the server are in it too. The tests of the binary share it, and they
//! run at the same time, so a test reads only its own lines: it runs in a span `test{name=…}` of its own, each task and
//! thread that it starts keeps that span (`ferrobase_spawn`), and each line in the span names it.
//!
//! No time on a line: a time is a run of digits that could hold a code of 6 digits by chance.
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use tracing::span::EnteredSpan;

/// The text of the log of the process so far.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The log lines of the process, at each level. The first call sets the subscriber.
fn log_lines() -> &'static Lines {
    static LINES: OnceLock<Lines> = OnceLock::new();
    LINES.get_or_init(|| {
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::TRACE)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one subscriber for the process");
        lines
    })
}

/// The log of one test, while the test holds it: the test runs in its span.
pub struct TestLog {
    /// The text that each line in the span holds.
    marker: String,
    _entered: EnteredSpan,
}

/// Enters the span of the test `name` (`module::test`, unique in the binary). Call it first in the test, before it
/// starts a server, so that the work of the server runs in the span.
pub fn test_log(name: &str) -> TestLog {
    log_lines();
    TestLog { marker: format!("test{{name={name}}}"), _entered: tracing::info_span!("test", name = %name).entered() }
}

impl TestLog {
    /// The lines of this test so far, each with its line end.
    pub fn text(&self) -> String {
        let all = String::from_utf8_lossy(&log_lines().0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned();
        all.lines().filter(|line| line.contains(&self.marker)).map(|line| format!("{line}\n")).collect()
    }

    /// All the lines of the process so far: those of the other tests, and those with no test span (a detached
    /// worker). A check that a secret is in no line reads these: no test ever logs a secret, so a hit in any line is a
    /// defect.
    pub fn all_text(&self) -> String {
        String::from_utf8_lossy(&log_lines().0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }
}
