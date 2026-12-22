//! The log lines of a test. The process has one `tracing` subscriber, set at the first call: the one subscriber of a
//! shard (`ferrobase_log::LogRoutes`, whose routing the tests of the orgs need) with one more layer that writes the lines
//! into a buffer of the process. The tests of the binary share it and run at the same time, so a test reads only its own
//! lines: it runs in a span `test{name=…}` of its own, each task and thread that it starts keeps that span
//! (`ferrobase_spawn`), and each line in the span names it.
//!
//! The buffer keeps the lines of `INFO` and up, and in the span of a test of every level ([`test_log_all`]) the lines
//! of each level. No time on a line: a time is a run of digits that could hold a code by chance.
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use tracing::{Level, Metadata, span::EnteredSpan, subscriber::Interest};
use tracing_subscriber::{Layer, Registry, filter::DynFilterFn, layer::Context};

/// The target of the span of a test that keeps the lines of `INFO` and up.
const TARGET: &str = "integration::log_lines";
/// The target of the span of a test that keeps the lines of each level.
const TARGET_ALL: &str = "integration::log_lines::all";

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

/// The most verbose level that the span of a test keeps, for a span `meta` that is the span of a test.
fn test_level(meta: &Metadata<'_>) -> Option<Level> {
    if meta.name() != "test" {
        return None;
    }
    match meta.target() {
        TARGET => Some(Level::INFO),
        TARGET_ALL => Some(Level::TRACE),
        _ => None,
    }
}

/// Whether the buffer keeps a line or a span of `meta`: the span of a test always, else up to the level of the nearest
/// span of a test, else `INFO` and up.
fn wanted(meta: &Metadata<'_>, cx: &Context<'_, Registry>) -> bool {
    if test_level(meta).is_some() {
        return true;
    }
    let level = cx.lookup_current().and_then(|span| span.scope().find_map(|span| test_level(span.metadata()))).unwrap_or(Level::INFO);
    *meta.level() <= level
}

/// The log of the process: its routes (the global subscriber) and the buffer of its lines. The first call sets it.
fn process_log() -> &'static (ferrobase_log::LogRoutes, Lines) {
    static LOG: OnceLock<(ferrobase_log::LogRoutes, Lines)> = OnceLock::new();
    LOG.get_or_init(|| {
        ferrobase_testlog::keep_call_sites_open();
        let lines = Lines::default();
        let writer = lines.clone();
        // `sometimes` for each callsite: the filter asks the span of the test of the logging thread at each line.
        let filter = DynFilterFn::new(wanted).with_callsite_filter(|_| Interest::sometimes());
        let layer = tracing_subscriber::fmt::layer()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .without_time()
            .log_internal_errors(false)
            .with_filter(filter);
        let routes = ferrobase_log::LogRoutes::with_test_layer(Box::new(layer));
        tracing::dispatcher::set_global_default(routes.dispatch().clone()).expect("one subscriber for the process");
        // The records of the `log` crate (`rustls`, `tungstenite`) go to `tracing` too, at each level, as in a shard. The
        // hold layer of `LogRoutes` (`ferrobase_log::held`) holds the `TRACE` records of `tungstenite`, which hold the
        // payload of each frame (the dev socket's `hello` frame holds the session secret;
        // `dev_native::the_secret_is_only_in_the_head_line` reads the lines of each level).
        tracing_log::LogTracer::builder()
            .with_max_level(tracing_log::log::LevelFilter::Trace)
            .init()
            .expect("one log bridge for the process");
        (routes, lines)
    })
}

/// The log of the process of a test binary that runs orgs: its dispatch is the global subscriber, as in a shard. Each
/// org registers its own delivery in it.
pub fn process_routes() -> &'static ferrobase_log::LogRoutes {
    &process_log().0
}

/// The log of one test, while the test holds it: the test runs in its span.
pub struct TestLog {
    /// The text that each line in the span holds.
    marker: String,
    _entered: EnteredSpan,
}

/// Enters the span of the test `name` (`module::test`, unique in the binary), which keeps the lines of `INFO` and up.
/// Call it first in the test, before it starts a server, so that the work of the server runs in the span.
pub fn test_log(name: &str) -> TestLog {
    process_log();
    TestLog { marker: marker(name), _entered: tracing::info_span!(target: TARGET, "test", name = %name).entered() }
}

/// As [`test_log`], with the lines of each level, `TRACE` included (a check that a text is in no line at all).
pub fn test_log_all(name: &str) -> TestLog {
    process_log();
    TestLog { marker: marker(name), _entered: tracing::info_span!(target: TARGET_ALL, "test", name = %name).entered() }
}

fn marker(name: &str) -> String {
    format!("test{{name={name}}}")
}

impl TestLog {
    /// The lines of this test so far, each with its line end.
    pub fn text(&self) -> String {
        all_lines().lines().filter(|line| line.contains(&self.marker)).map(|line| format!("{line}\n")).collect()
    }

    /// All the lines of the process so far: those of the other tests, and those with no test span (a detached
    /// worker). A check that a secret is in no line reads these: no test ever logs a secret, so a hit in any line is a
    /// defect.
    pub fn all_text(&self) -> String {
        all_lines()
    }
}

fn all_lines() -> String {
    String::from_utf8_lossy(&process_log().1.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
}
