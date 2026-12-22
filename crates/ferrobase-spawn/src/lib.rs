//! The spawn helpers of plan 9-1, ruling 16 (as the controller changed it in Task 4a): a task, a blocking task or a
//! thread that our code starts runs in the current span of the code that starts it. In a shard, the work of an org runs
//! in the `org` span of the org, so the routing layer (`ferrobase_log::route`) sends its lines, and its panics (ruling
//! 17), to the delivery of that org, never to another org. A future is also dropped in that span, so a line of its drop
//! keeps its org.
//!
//! Tokio and `std` start a task or a thread with no current span: its lines go to the delivery of the process. The lint
//! `clippy::disallowed_methods` (`clippy.toml`) refuses their spawn functions outside this crate.
//!
//! Rule for each caller (Task 4b): a process-wide worker (a thread or a task that a `OnceLock` or a `Lazy` starts, a
//! shared pool, a shared resolver, a signal task) starts with a detached helper ([`spawn_detached`],
//! [`spawn_detached_on`], [`ThreadBuilder::spawn_detached`]), never with a helper that keeps the span of its caller. A
//! helper keeps the span of its caller for the whole life of the work, so a process-wide worker that the work of org A
//! starts would give the lines of the later work of org B to A. `Span::none().in_scope(..)` does not help: `Span::none()`
//! has no id, so entering it does not change the current span, and the helper still takes the span of the caller.
//!
//! All helpers, the detached ones too, keep the default dispatch of the caller (not only its span). In a shard the
//! process has one subscriber, so that dispatch is the same one; a test that captures the lines of its own thread with a
//! scoped dispatch still sees the lines of the work that it starts. A caller that holds a scoped dispatch of its own
//! therefore gives it to the work for the whole life of the work.
//!
//! The work, its span and its future are also dropped in that dispatch (fix I). When the last handle of a span drops,
//! the registry of the span releases the parent of the span through the default dispatch of the thread, not through
//! itself. A drop under another default sends that release to a dispatch that does not know the id (a panic, or an
//! early close of an unrelated span with the same id), and the registry of the span never closes the parent.
//! [`dispatched`] is the future wrapper for this; `tracing`'s `with_subscriber` sets the default only in `poll`, so the
//! lint refuses it outside this crate.
//!
//! The crate is below every other crate of the workspace, so that each crate can use it; `ferrobase-log` exports the
//! helpers again (`ferrobase_log::spawn`, …).
//!
//! [`FileLock`] is the guard of a flock(2): its drop unlocks the file before the close, so that a child that another
//! thread spawns, which holds a copy of the descriptor until its exec, does not keep the lock.

mod file_lock;

pub use file_lock::FileLock;

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::thread::{Scope, ScopedJoinHandle};

use tokio::runtime::Handle;
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use tracing::{Dispatch, Instrument, Span};

/// The default dispatch of this thread, or none when no subscriber is set (the new work then keeps its own).
fn current() -> Option<Dispatch> {
    tracing::dispatcher::get_default(|dispatch| (!dispatch.is::<tracing::subscriber::NoSubscriber>()).then(|| dispatch.clone()))
}

/// Runs `work` in `span`, with `dispatch` as the default dispatch of this thread if one is given. The span is dropped in
/// that dispatch too: when it is the last handle, the registry releases the parent through the default of this thread.
fn within<T>(dispatch: Option<&Dispatch>, span: Span, work: impl FnOnce() -> T) -> T {
    let run = move || {
        let result = span.in_scope(work);
        drop(span);
        result
    };
    match dispatch {
        Some(dispatch) => tracing::dispatcher::with_default(dispatch, run),
        None => run(),
    }
}

/// `work` with the current span and the default dispatch of the caller: it runs in them on any thread.
fn carried<F, R>(work: F) -> impl FnOnce() -> R
where
    F: FnOnce() -> R,
{
    let (dispatch, span) = (current(), Span::current());
    move || within(dispatch.as_ref(), span, work)
}

/// A future that is polled and dropped with a dispatch as the default dispatch of its thread (see [`dispatched`]).
#[derive(Debug)]
#[must_use = "a future does nothing until it is polled"]
pub struct Dispatched<F> {
    dispatch: Option<Dispatch>,
    /// `None` only in `Drop`, which takes the future to drop it in the dispatch.
    future: Option<Pin<Box<F>>>,
}

/// `future` with `dispatch` as the default dispatch of the thread for each poll and for its drop (none: the future keeps
/// the default of the thread that polls or drops it). `tracing`'s `WithDispatch` sets the default only in `poll`, so a
/// future that a runtime drops outside its poll drops its spans under another default; the registry of a span then
/// releases the parent of the span through that other dispatch, which does not know the id.
pub fn dispatched<F: Future>(dispatch: Option<Dispatch>, future: F) -> Dispatched<F> {
    Dispatched { dispatch, future: Some(Box::pin(future)) }
}

impl<F: Future> Future for Dispatched<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.get_mut();
        // Only `Drop` takes the future, so a poll always finds it.
        let Some(future) = this.future.as_mut() else { return Poll::Pending };
        match &this.dispatch {
            Some(dispatch) => tracing::dispatcher::with_default(dispatch, || future.as_mut().poll(cx)),
            None => future.as_mut().poll(cx),
        }
    }
}

impl<F> Drop for Dispatched<F> {
    fn drop(&mut self) {
        if let (Some(dispatch), Some(future)) = (&self.dispatch, self.future.take()) {
            tracing::dispatcher::with_default(dispatch, || drop(future));
        }
    }
}

/// `work` with the default dispatch of the caller and no span of the caller (the detached helpers).
fn with_dispatch_only<F, R>(work: F) -> impl FnOnce() -> R
where
    F: FnOnce() -> R,
{
    let dispatch = current();
    move || match &dispatch {
        Some(dispatch) => tracing::dispatcher::with_default(dispatch, work),
        None => work(),
    }
}

/// `future` with the default dispatch of the caller and no span of the caller (the detached helpers).
fn future_with_dispatch_only<F>(future: F) -> Dispatched<F>
where
    F: Future,
{
    dispatched(current(), future)
}

/// `tokio::spawn` for a process-wide worker: the task gets the default dispatch of the caller but not its span, so its
/// lines go to the delivery of the process, never to the org whose work started it.
///
/// # Panics
///
/// Outside a Tokio runtime, as `tokio::spawn`.
#[expect(clippy::disallowed_methods, reason = "the helper that starts a process-wide worker with no span of its caller")]
pub fn spawn_detached<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(future_with_dispatch_only(future))
}

/// `Handle::spawn` for a process-wide worker: as [`spawn_detached`], on the runtime of `handle`.
#[expect(clippy::disallowed_methods, reason = "the helper that starts a process-wide worker with no span of its caller")]
pub fn spawn_detached_on<F>(handle: &Handle, future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    handle.spawn(future_with_dispatch_only(future))
}

/// `future` in the current span of the caller, with its default dispatch: each poll of the future, and its drop, run in
/// the span (`Instrumented` drops its inner future in the span). Use it for a future that a dependency spawns or polls
/// later, for example the callback of a WebSocket upgrade of `axum`, which `axum` starts with a plain `tokio::spawn`.
pub fn carry<F>(future: F) -> impl Future<Output = F::Output>
where
    F: Future,
{
    dispatched(current(), future.instrument(Span::current()))
}

/// `tokio::spawn` in the current span: each poll of `future`, and its drop, run in it, with the default dispatch of the
/// caller.
///
/// # Panics
///
/// Outside a Tokio runtime, as `tokio::spawn`.
#[expect(clippy::disallowed_methods, reason = "the helper that keeps the span of the caller")]
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(carry(future))
}

/// `Handle::spawn` in the current span: as [`spawn`], on the runtime of `handle`.
#[expect(clippy::disallowed_methods, reason = "the helper that keeps the span of the caller")]
pub fn spawn_on<F>(handle: &Handle, future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    handle.spawn(carry(future))
}

/// `JoinSet::spawn` in the current span: as [`spawn`], into `set`.
///
/// # Panics
///
/// Outside a Tokio runtime, as `JoinSet::spawn`.
#[expect(clippy::disallowed_methods, reason = "the helper that keeps the span of the caller")]
pub fn spawn_in<F>(set: &mut JoinSet<F::Output>, future: F) -> AbortHandle
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    set.spawn(carry(future))
}

/// `tokio::task::spawn_blocking` in the current span: `work` runs in it, with the default dispatch of the caller.
///
/// # Panics
///
/// Outside a Tokio runtime, as `tokio::task::spawn_blocking`.
#[expect(clippy::disallowed_methods, reason = "the helper that keeps the span of the caller")]
pub fn spawn_blocking<F, R>(work: F) -> JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    tokio::task::spawn_blocking(carried(work))
}

/// `Handle::spawn_blocking` in the current span: as [`spawn_blocking`], on the runtime of `handle`.
#[expect(clippy::disallowed_methods, reason = "the helper that keeps the span of the caller")]
pub fn spawn_blocking_on<F, R>(handle: &Handle, work: F) -> JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    handle.spawn_blocking(carried(work))
}

/// `std::thread::spawn` in the current span: the thread runs `work` in it, with the default dispatch of the caller.
///
/// # Panics
///
/// When the OS cannot start the thread, as `std::thread::spawn`.
#[expect(clippy::disallowed_methods, reason = "the helper that keeps the span of the caller")]
pub fn spawn_thread<F, T>(work: F) -> std::thread::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    std::thread::spawn(carried(work))
}

/// `Scope::spawn` in the current span: the scoped thread runs `work` in it, with the default dispatch of the caller.
///
/// # Panics
///
/// When the OS cannot start the thread, as `Scope::spawn`.
#[expect(clippy::disallowed_methods, reason = "the helper that keeps the span of the caller")]
pub fn spawn_scoped<'scope, 'env, F, T>(scope: &'scope Scope<'scope, 'env>, work: F) -> ScopedJoinHandle<'scope, T>
where
    F: FnOnce() -> T + Send + 'scope,
    T: Send + 'scope,
{
    scope.spawn(carried(work))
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
    #[expect(clippy::disallowed_methods, reason = "the helper that keeps the span of the caller")]
    pub fn spawn<F, T>(self, work: F) -> io::Result<std::thread::JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        self.builder.spawn(carried(work))
    }

    /// Starts the thread of a process-wide worker: `work` gets the default dispatch of the caller but not its span (see
    /// [`spawn_detached`]).
    ///
    /// # Errors
    ///
    /// The OS cannot start the thread, as `std::thread::Builder::spawn`.
    #[expect(clippy::disallowed_methods, reason = "the helper that starts a process-wide worker with no span of its caller")]
    pub fn spawn_detached<F, T>(self, work: F) -> io::Result<std::thread::JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        self.builder.spawn(with_dispatch_only(work))
    }

    /// Starts a scoped thread of `scope`; `work` runs in the current span of the caller, with its default dispatch.
    ///
    /// # Errors
    ///
    /// The OS cannot start the thread, as `std::thread::Builder::spawn_scoped`.
    #[expect(clippy::disallowed_methods, reason = "the helper that keeps the span of the caller")]
    pub fn spawn_scoped<'scope, 'env, F, T>(self, scope: &'scope Scope<'scope, 'env>, work: F) -> io::Result<ScopedJoinHandle<'scope, T>>
    where
        F: FnOnce() -> T + Send + 'scope,
        T: Send + 'scope,
    {
        self.builder.spawn_scoped(scope, carried(work))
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

    /// A dispatch that keeps the name of each span that it closes.
    fn closing() -> (tracing::Dispatch, Arc<Mutex<Vec<String>>>) {
        struct Closed(Arc<Mutex<Vec<String>>>);
        impl<S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>> tracing_subscriber::Layer<S> for Closed {
            fn on_close(&self, id: tracing::span::Id, ctx: tracing_subscriber::layer::Context<'_, S>) {
                let name = ctx.span(&id).map(|span| span.name().to_owned()).unwrap_or_default();
                self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(name);
            }
        }
        ferrobase_testlog::keep_call_sites_open();
        let closed = Arc::new(Mutex::new(Vec::new()));
        (tracing::Dispatch::new(tracing_subscriber::registry().with(Closed(Arc::clone(&closed)))), closed)
    }

    /// The names that `closed` holds, as a sorted list.
    fn sorted(closed: &Mutex<Vec<String>>) -> Vec<String> {
        let mut names = closed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        names.sort();
        names
    }

    /// Fix I: the thread holds the last handle of `inner`; when it closes `inner`, the registry releases `outer` through
    /// the default of the thread that drops the handle. The thread has no default of its own here, so `outer` closes in
    /// the dispatch of its maker only when the helper drops the span in that dispatch.
    #[test]
    fn a_thread_closes_the_parent_of_its_span_in_the_callers_dispatch() {
        let (dispatch, closed) = closing();
        let (send, receive) = std::sync::mpsc::channel::<()>();
        let thread = tracing::dispatcher::with_default(&dispatch, || {
            let outer = tracing::info_span!("outer");
            let inner = outer.in_scope(|| tracing::info_span!("inner"));
            let thread = inner.in_scope(|| super::spawn_thread(move || receive.recv()));
            drop(inner);
            drop(outer);
            thread
        });
        send.send(()).expect("the thread waits");
        thread.join().expect("the thread ends").expect("a message");
        assert_eq!(sorted(&closed), ["inner", "outer"], "the dispatch of the caller closes the span and its parent");
    }

    /// Fix I: as the thread above, for a task: tokio drops a finished task outside its poll, under the default of the
    /// thread that runs the runtime (none here).
    #[test]
    fn a_task_closes_the_parent_of_its_span_in_the_callers_dispatch() {
        let (dispatch, closed) = closing();
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
        let _context = runtime.enter();
        let (send, receive) = tokio::sync::oneshot::channel::<()>();
        let task = tracing::dispatcher::with_default(&dispatch, || {
            let outer = tracing::info_span!("outer");
            let inner = outer.in_scope(|| tracing::info_span!("inner"));
            let task = inner.in_scope(|| super::spawn(receive));
            drop(inner);
            drop(outer);
            task
        });
        send.send(()).expect("the task waits");
        runtime.block_on(task).expect("the task ends").expect("a message");
        assert_eq!(sorted(&closed), ["inner", "outer"], "the dispatch of the caller closes the span and its parent");
    }

    #[test]
    fn a_thread_runs_in_the_span_of_its_caller() {
        let (dispatch, seen) = recording();
        let (named, plain) = tracing::dispatcher::with_default(&dispatch, || {
            tracing::info_span!("caller").in_scope(|| {
                (
                    super::thread("spawn-test").spawn(|| tracing::warn!("from the thread")).expect("a thread"),
                    super::spawn_thread(|| tracing::warn!("from the plain thread")),
                )
            })
        });
        named.join().expect("the thread ends");
        plain.join().expect("the plain thread ends");
        assert_eq!(*seen.lock().unwrap(), ["caller", "caller"], "the lines of the threads are in the span of their caller");
    }

    #[test]
    fn a_scoped_thread_runs_in_the_span_of_its_caller() {
        let (dispatch, seen) = recording();
        tracing::dispatcher::with_default(&dispatch, || {
            tracing::info_span!("caller").in_scope(|| {
                std::thread::scope(|scope| {
                    super::spawn_scoped(scope, || tracing::warn!("from the scoped thread"));
                    super::thread("spawn-test")
                        .spawn_scoped(scope, || tracing::warn!("from the named scoped thread"))
                        .expect("a scoped thread");
                });
            });
        });
        assert_eq!(*seen.lock().unwrap(), ["caller", "caller"], "the lines of the scoped threads are in the span of their caller");
    }

    #[test]
    fn a_task_and_a_blocking_task_run_in_the_span_of_their_caller() {
        let (dispatch, seen) = recording();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().expect("a runtime");
        let handle = runtime.handle().clone();
        runtime.block_on(async {
            let mut set = tokio::task::JoinSet::new();
            let tasks = tracing::dispatcher::with_default(&dispatch, || {
                tracing::info_span!("caller").in_scope(|| {
                    super::spawn_in(&mut set, async { tracing::warn!("from the task of the set") });
                    [
                        super::spawn(async { tracing::warn!("from the task") }),
                        super::spawn_on(&handle, async { tracing::warn!("from the task of the handle") }),
                        super::spawn_blocking(|| tracing::warn!("from the blocking task")),
                        super::spawn_blocking_on(&handle, || tracing::warn!("from the blocking task of the handle")),
                    ]
                })
            });
            for task in tasks {
                task.await.expect("the task ends");
            }
            set.join_next().await.expect("a task of the set").expect("the task of the set ends");
        });
        assert_eq!(*seen.lock().unwrap(), ["caller"; 5], "each line is in the span of its caller");
    }

    /// Review C1 of Task 4b: work that a detached helper starts in an `org` span has no span; its twin that a plain helper
    /// starts has `org`. The tasks run on a worker thread of the runtime, which has no span of its own.
    #[test]
    fn a_detached_worker_has_no_span_of_its_caller() {
        let (dispatch, seen) = recording();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().expect("a runtime");
        let handle = runtime.handle().clone();
        // `tokio::spawn` needs a runtime context; the tasks still run on the worker thread.
        let _context = runtime.enter();
        // Runs `start` in an `org` span under the recording dispatch.
        let in_org = |start: &dyn Fn()| {
            tracing::dispatcher::with_default(&dispatch, || tracing::info_span!("org").in_scope(start));
        };
        let take = || std::mem::take(&mut *seen.lock().unwrap());
        let wait = |task: tokio::task::JoinHandle<()>| runtime.block_on(task).expect("the task ends");

        let task = std::cell::RefCell::new(None);
        in_org(&|| *task.borrow_mut() = Some(super::spawn_detached(async { tracing::warn!("detached task") })));
        wait(task.take().expect("a task"));
        assert_eq!(take(), [""], "the task of spawn_detached has no span");
        in_org(&|| *task.borrow_mut() = Some(super::spawn_detached_on(&handle, async { tracing::warn!("detached task") })));
        wait(task.take().expect("a task"));
        assert_eq!(take(), [""], "the task of spawn_detached_on has no span");
        in_org(&|| *task.borrow_mut() = Some(super::spawn_on(&handle, async { tracing::warn!("plain task") })));
        wait(task.take().expect("a task"));
        assert_eq!(take(), ["org"], "the task of spawn_on has the span of its caller");

        let thread = std::cell::RefCell::new(None);
        in_org(&|| *thread.borrow_mut() = Some(super::thread("detached").spawn_detached(|| tracing::warn!("x")).expect("a thread")));
        thread.take().expect("a thread").join().expect("the thread ends");
        assert_eq!(take(), [""], "the thread of spawn_detached has no span");
        in_org(&|| *thread.borrow_mut() = Some(super::thread("plain").spawn(|| tracing::warn!("x")).expect("a thread")));
        thread.take().expect("a thread").join().expect("the thread ends");
        assert_eq!(take(), ["org"], "the thread of spawn has the span of its caller");
    }

    #[test]
    fn a_carried_future_runs_in_the_span_of_its_maker() {
        let (dispatch, seen) = recording();
        let future = tracing::dispatcher::with_default(&dispatch, || {
            tracing::info_span!("maker").in_scope(|| super::carry(async { tracing::warn!("from the future") }))
        });
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
        runtime.block_on(future);
        assert_eq!(*seen.lock().unwrap(), ["maker"], "the line of the future is in the span of its maker");
    }
}
