//! The spawn helpers of plan 9-1, ruling 16 (as the controller changed it in Task 4a): a task, a blocking task or a
//! thread that our code starts runs in the current span of the code that starts it. In a shard, the work of an org runs
//! in the `org` span of the org, so the routing layer ([`crate::route`]) sends its lines, and its panics (ruling 17), to
//! the delivery of that org, never to another org. A future is also dropped in that span, so a line of its drop keeps
//! its org.
//!
//! Tokio and `std` start a task or a thread with no current span: its lines go to the delivery of the process.
//!
//! Rule for each caller (Task 4b): a worker of the whole process (a thread or a task that a `OnceLock` or a `Lazy`
//! starts, a shared pool, a shared resolver) must start with no span: `Span::none().in_scope(|| ferrobase_log::thread(..)
//! .spawn(..))`, never in the span of its caller. A helper keeps the span of its caller for the whole life of the work,
//! so a process-wide worker that the work of org A starts would give the lines of the later work of org B to A.
//!
//! The helpers also keep the default dispatch of the caller. In a shard the process has one subscriber, so that dispatch
//! is the same one; a test that captures the lines of its own thread with a scoped dispatch still sees the lines of the
//! work that it starts.

use std::future::Future;
use std::io;

use tracing::instrument::WithSubscriber;
use tracing::{Dispatch, Instrument, Span};

/// The default dispatch of this thread, or none when no subscriber is set (the new work then keeps its own).
fn current() -> Option<Dispatch> {
    tracing::dispatcher::get_default(|dispatch| (!dispatch.is::<tracing::subscriber::NoSubscriber>()).then(|| dispatch.clone()))
}

/// Runs `work` in `span`, with `dispatch` as the default dispatch of this thread if one is given.
fn within<T>(dispatch: Option<&Dispatch>, span: &Span, work: impl FnOnce() -> T) -> T {
    match dispatch {
        Some(dispatch) => tracing::dispatcher::with_default(dispatch, || span.in_scope(work)),
        None => span.in_scope(work),
    }
}

/// `tokio::spawn` in the current span: each poll of `future`, and its drop, run in it (`Instrumented` drops its inner
/// future in the span), with the default dispatch of the caller.
///
/// # Panics
///
/// Outside a Tokio runtime, as `tokio::spawn`.
pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let future = future.instrument(Span::current());
    match current() {
        Some(dispatch) => tokio::spawn(future.with_subscriber(dispatch)),
        None => tokio::spawn(future),
    }
}

/// `tokio::task::spawn_blocking` in the current span: `work` runs in it, with the default dispatch of the caller.
///
/// # Panics
///
/// Outside a Tokio runtime, as `tokio::task::spawn_blocking`.
pub fn spawn_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let (dispatch, span) = (current(), Span::current());
    tokio::task::spawn_blocking(move || within(dispatch.as_ref(), &span, work))
}

/// A `std::thread::Builder` with the name `name`. The thread that it starts runs in the current span of the thread that
/// calls [`ThreadBuilder::spawn`], with its default dispatch.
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

    /// Starts the thread; `work` runs in the current span of the caller, with its default dispatch.
    ///
    /// # Errors
    ///
    /// The OS cannot start the thread, as `std::thread::Builder::spawn`.
    pub fn spawn<F, T>(self, work: F) -> io::Result<std::thread::JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let (dispatch, span) = (current(), Span::current());
        self.builder.spawn(move || within(dispatch.as_ref(), &span, work))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::layer::SubscriberExt as _;

    /// A dispatch that keeps, for each event, the name of its innermost span ("" for none).
    fn recording() -> (tracing::Dispatch, Arc<Mutex<Vec<String>>>) {
        struct Keep(Arc<Mutex<Vec<String>>>);
        impl<S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>> tracing_subscriber::Layer<S> for Keep {
            fn on_event(&self, event: &tracing::Event<'_>, ctx: tracing_subscriber::layer::Context<'_, S>) {
                let span = ctx.event_span(event).map(|span| span.name().to_owned()).unwrap_or_default();
                self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(span);
            }
        }
        ferrobase_testlog::keep_call_sites_open();
        let seen = Arc::new(Mutex::new(Vec::new()));
        (tracing::Dispatch::new(tracing_subscriber::registry().with(Keep(Arc::clone(&seen)))), seen)
    }

    #[test]
    fn a_thread_runs_in_the_span_of_its_caller() {
        let (dispatch, seen) = recording();
        let thread = tracing::dispatcher::with_default(&dispatch, || {
            tracing::info_span!("caller")
                .in_scope(|| super::thread("spawn-test").spawn(|| tracing::warn!("from the thread")).expect("a thread"))
        });
        thread.join().expect("the thread ends");
        assert_eq!(*seen.lock().unwrap(), ["caller"], "the line of the thread is in the span of its caller");
    }

    #[test]
    fn a_task_and_a_blocking_task_run_in_the_span_of_their_caller() {
        let (dispatch, seen) = recording();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().expect("a runtime");
        runtime.block_on(async {
            let (task, blocking) = tracing::dispatcher::with_default(&dispatch, || {
                tracing::info_span!("caller").in_scope(|| {
                    (
                        super::spawn(async { tracing::warn!("from the task") }),
                        super::spawn_blocking(|| tracing::warn!("from the blocking task")),
                    )
                })
            });
            task.await.expect("the task ends");
            blocking.await.expect("the blocking task ends");
        });
        assert_eq!(*seen.lock().unwrap(), ["caller", "caller"], "both lines are in the span of their caller");
    }
}
