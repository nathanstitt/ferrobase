//! The spawn helpers of plan 9-1, ruling 16: a task, a blocking task or a thread that our code starts runs with the
//! default `tracing` dispatch of the code that starts it. In a shard, the work of an org then logs to the dispatch of the
//! org (its log database and its Sentry client), never to the dispatch of the process or of another org. A panic of the
//! work goes there too (ruling 17): the panic hook writes to the default dispatch of the thread that panics.
//!
//! Tokio and `std` start a task or a thread with no default dispatch of its own: its lines go to the global dispatch.

use std::future::Future;
use std::io;

use tracing::Dispatch;
use tracing::instrument::WithSubscriber;

/// The default dispatch of this thread, or none when no subscriber is set (the new work then keeps its own).
fn current() -> Option<Dispatch> {
    tracing::dispatcher::get_default(|dispatch| (!dispatch.is::<tracing::subscriber::NoSubscriber>()).then(|| dispatch.clone()))
}

/// Runs `work` with `dispatch` as the default dispatch of this thread, if one is given.
fn within<T>(dispatch: Option<&Dispatch>, work: impl FnOnce() -> T) -> T {
    match dispatch {
        Some(dispatch) => tracing::dispatcher::with_default(dispatch, work),
        None => work(),
    }
}

/// `tokio::spawn` with the current default dispatch: each poll of `future` runs with it.
///
/// # Panics
///
/// Outside a Tokio runtime, as `tokio::spawn`.
pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match current() {
        Some(dispatch) => tokio::spawn(future.with_subscriber(dispatch)),
        None => tokio::spawn(future),
    }
}

/// `tokio::task::spawn_blocking` with the current default dispatch: `work` runs with it.
///
/// # Panics
///
/// Outside a Tokio runtime, as `tokio::task::spawn_blocking`.
pub fn spawn_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let dispatch = current();
    tokio::task::spawn_blocking(move || within(dispatch.as_ref(), work))
}

/// A `std::thread::Builder` with the name `name`. The thread that it starts runs with the default dispatch of the
/// thread that calls [`ThreadBuilder::spawn`].
#[must_use]
pub fn thread(name: &str) -> ThreadBuilder {
    ThreadBuilder { builder: std::thread::Builder::new().name(name.to_owned()) }
}

/// The builder of [`thread`].
#[derive(Debug)]
pub struct ThreadBuilder {
    builder: std::thread::Builder,
}

impl ThreadBuilder {
    /// The size of the stack of the thread, in bytes.
    #[must_use]
    pub fn stack_size(self, size: usize) -> ThreadBuilder {
        ThreadBuilder { builder: self.builder.stack_size(size) }
    }

    /// Starts the thread; `work` runs with the default dispatch of the caller.
    ///
    /// # Errors
    ///
    /// The OS cannot start the thread, as `std::thread::Builder::spawn`.
    pub fn spawn<F, T>(self, work: F) -> io::Result<std::thread::JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let dispatch = current();
        self.builder.spawn(move || within(dispatch.as_ref(), work))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::layer::SubscriberExt as _;

    /// A dispatch that keeps the message of each event, and the messages.
    fn recording() -> (tracing::Dispatch, Arc<Mutex<Vec<String>>>) {
        struct Keep(Arc<Mutex<Vec<String>>>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Keep {
            fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
                self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event.metadata().name().to_owned());
            }
        }
        ferrobase_testlog::keep_call_sites_open();
        let seen = Arc::new(Mutex::new(Vec::new()));
        (tracing::Dispatch::new(tracing_subscriber::registry().with(Keep(Arc::clone(&seen)))), seen)
    }

    #[test]
    fn a_thread_runs_with_the_dispatch_of_its_caller() {
        let (dispatch, seen) = recording();
        let thread = tracing::dispatcher::with_default(&dispatch, || {
            super::thread("spawn-test").spawn(|| tracing::warn!("from the thread")).expect("a thread")
        });
        thread.join().expect("the thread ends");
        assert_eq!(seen.lock().unwrap().len(), 1, "the line of the thread reached the dispatch of its caller");
    }

    #[test]
    fn a_task_and_a_blocking_task_run_with_the_dispatch_of_their_caller() {
        let (dispatch, seen) = recording();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().expect("a runtime");
        runtime.block_on(async {
            let (task, blocking) = tracing::dispatcher::with_default(&dispatch, || {
                (
                    super::spawn(async { tracing::warn!("from the task") }),
                    super::spawn_blocking(|| tracing::warn!("from the blocking task")),
                )
            });
            task.await.expect("the task ends");
            blocking.await.expect("the blocking task ends");
        });
        assert_eq!(seen.lock().unwrap().len(), 2, "both lines reached the dispatch of their caller");
    }
}
