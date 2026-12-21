//! The log lines of the test process: one `tracing` subscriber for the whole process, set at the first call, so that
//! the lines of the blocking threads and of the worker threads of the server are in it too. The tests of the binary
//! share it, and they run at the same time: a test finds its own lines by a value that only it uses.
//!
//! No time on a line: a time is a run of digits that could hold a code of 6 digits by chance.
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// The text of the log so far.
#[derive(Clone, Default)]
pub struct Lines(pub Arc<Mutex<Vec<u8>>>);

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
pub fn log_lines() -> &'static Lines {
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
