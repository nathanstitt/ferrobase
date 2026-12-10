//! Test hooks of the binary (feature `test-support`). A test of the binary turns each on with an environment
//! variable, so that it can wait on events in place of time. Each hook does nothing when its variable is not set.

/// The variable of [`hold_schema_evaluation`].
const HOLD_SCHEMA_EVALUATION: &str = "FERROBASE_TEST_HOLD_SCHEMA_EVALUATION";

/// The variable of [`time_limit_on_stdin`].
const TIME_LIMIT_ON_STDIN: &str = "FERROBASE_TEST_TIME_LIMIT_ON_STDIN";

/// Holds the evaluation of a `schema.ts` on its blocking thread, after its bundle, until the process ends. It logs
/// `test hook: the schema evaluation is held` first.
pub(crate) fn hold_schema_evaluation() {
    if std::env::var_os(HOLD_SCHEMA_EVALUATION).is_none() {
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
