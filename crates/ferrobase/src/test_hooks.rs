//! Test hooks of the binary (feature `test-support`). A test of the binary turns each on with an environment
//! variable, so that it can wait on events in place of time. Each hook does nothing when its variable is not set.
use std::pin::Pin;

use crate::dev::change::{ChangeSource, Waiting};
use crate::dev::session::BackendHooks;

/// The variable of [`hold_schema_evaluation`].
const HOLD_SCHEMA_EVALUATION: &str = "FERROBASE_TEST_HOLD_SCHEMA_EVALUATION";

/// The variable of [`time_limit_on_stdin`].
const TIME_LIMIT_ON_STDIN: &str = "FERROBASE_TEST_TIME_LIMIT_ON_STDIN";

/// The variable of [`dev_end_on_stdin`].
const DEV_END_ON_STDIN: &str = "FERROBASE_TEST_DEV_END_ON_STDIN";

/// The variable of [`dev_hold_write_on_stdin`].
const DEV_HOLD_WRITE_ON_STDIN: &str = "FERROBASE_TEST_DEV_HOLD_WRITE_ON_STDIN";

/// The text that a `schema.ts` holds to be held when the variable of [`hold_schema_evaluation`] is `marked`.
const HOLD_MARK: &str = "ferrobase_test_hold";

/// A change source that ends when the test hook of [`dev_end_on_stdin`] fires.
struct EndingSource {
    inner: Box<dyn ChangeSource>,
    end: tokio::sync::oneshot::Receiver<()>,
    ended: bool,
}

impl ChangeSource for EndingSource {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<Waiting>> + Send + '_>> {
        Box::pin(async move {
            if self.ended {
                return None;
            }
            tokio::select! {
                biased;
                _ = &mut self.end => {
                    self.ended = true;
                    None
                }
                waiting = self.inner.next() => waiting,
            }
        })
    }

    fn waiting(&self) -> bool {
        self.inner.waiting()
    }
}

/// With the variable set: `source` ends when a line comes on stdin (or stdin ends), after the hook held a write of the
/// running database and fired the limit of each stop. So the loop of `ferrobase dev` ends and its stop of the backend
/// fails at once, with a thread that still waits for the held write. The caller gives the hook the session's
/// [`BackendHooks`] through the returned sender. Without the variable: `source` as it is, and no sender.
pub(crate) fn dev_end_on_stdin(source: Box<dyn ChangeSource>) -> (Box<dyn ChangeSource>, Option<std::sync::mpsc::Sender<BackendHooks>>) {
    if std::env::var_os(DEV_END_ON_STDIN).is_none() {
        return (source, None);
    }
    let (hooks_sender, hooks) = std::sync::mpsc::channel::<BackendHooks>();
    let (end_sender, end) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let Ok(hooks) = hooks.recv() else { return };
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let release = hooks.hold_write();
        hooks.fire_stop_limit();
        tracing::info!("test hook: a write is held and the stop limit fired; the change source ends");
        let _ = end_sender.send(());
        // The write stays held until the process ends.
        let _release = release;
        loop {
            std::thread::park();
        }
    });
    (Box::new(EndingSource { inner: source, end, ended: false }), Some(hooks_sender))
}

/// With the variable set: at a line on stdin, the hook holds a write of the running database until the process ends, and
/// logs `test hook: a write is held`. A stop of the backend then waits for the write (up to its limit). The caller
/// gives the hook the session's [`BackendHooks`] through the returned sender. Without the variable: no sender.
pub(crate) fn dev_hold_write_on_stdin() -> Option<std::sync::mpsc::Sender<BackendHooks>> {
    std::env::var_os(DEV_HOLD_WRITE_ON_STDIN)?;
    let (hooks_sender, hooks) = std::sync::mpsc::channel::<BackendHooks>();
    std::thread::spawn(move || {
        let Ok(hooks) = hooks.recv() else { return };
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let release = hooks.hold_write();
        tracing::info!("test hook: a write is held");
        // The write stays held until the process ends.
        let _release = release;
        loop {
            std::thread::park();
        }
    });
    Some(hooks_sender)
}

/// Holds the evaluation of a `schema.ts` on its blocking thread, after its bundle `bundle`, until the process ends. It
/// logs `test hook: the schema evaluation is held` first. With the value `marked`, only a bundle with the text
/// `ferrobase_test_hold` is held (the schema of a batch after the start); with any other value, each one.
pub(crate) fn hold_schema_evaluation(bundle: &str) {
    let Some(value) = std::env::var_os(HOLD_SCHEMA_EVALUATION) else { return };
    if value == "marked" && !bundle.contains(HOLD_MARK) {
        return;
    }
    tracing::info!("test hook: the schema evaluation is held");
    loop {
        // `park` can return with no `unpark`; the hold has no end.
        std::thread::park();
    }
}

/// With the variable set: a future that ends when a line comes on stdin (or stdin ends), which the time limit waits
/// for in place of its time.
pub(crate) fn time_limit_on_stdin() -> Option<impl Future<Output = ()>> {
    std::env::var_os(TIME_LIMIT_ON_STDIN)?;
    let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let _ = sender.send(());
    });
    Some(async move {
        let _ = receiver.await;
    })
}
