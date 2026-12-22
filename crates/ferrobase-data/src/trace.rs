//! The `tracing` context of a caller, carried into another thread (docs/specs/2026-12-06-js-runtime-3-design.md,
//! section 12.2, item 4; the way of omnidoc's `TraceContext`).
//!
//! A new thread starts with the global dispatcher and no span. A caller that sets a scoped subscriber (a test capture)
//! or that runs in a span (a `write`, a hook call) does not see the events of a worker thread (the writer, a runtime
//! thread, the blocking pool) unless the worker runs in the context of the caller. The caller captures its context and
//! the worker runs its work for that caller inside it.
//!
//! A context, and the future of [`TraceContext::instrument`], also drop their span in the captured dispatcher (fix I).
//! When the last handle of a span drops, the registry of the span releases the parent of the span through the default
//! dispatcher of the thread, not through itself. A context dropped on a worker with another default would send that
//! release to a dispatcher that does not know the id (a panic, or an early close of an unrelated span with the same
//! id), and the registry of the span would never close the parent.
use std::future::Future;

use tracing::instrument::{Instrument, Instrumented};
use tracing::{Dispatch, Span};

/// The dispatcher and the span of the thread that captures it.
#[derive(Debug, Clone)]
pub struct TraceContext {
    /// `None` when the caller had no subscriber: the worker then keeps its own (in the binary both are the global
    /// subscriber).
    dispatch: Option<Dispatch>,
    span: Span,
}

impl TraceContext {
    /// The dispatcher and the current span of this thread.
    #[must_use]
    pub fn capture() -> TraceContext {
        let dispatch =
            tracing::dispatcher::get_default(|dispatch| (!dispatch.is::<tracing::subscriber::NoSubscriber>()).then(|| dispatch.clone()));
        TraceContext { dispatch, span: Span::current() }
    }

    /// A context with no subscriber and no span: the worker keeps its own.
    #[must_use]
    pub fn none() -> TraceContext {
        TraceContext { dispatch: None, span: Span::none() }
    }

    /// The span of the context.
    #[must_use]
    pub fn span(&self) -> &Span {
        &self.span
    }

    /// Runs `work` with the captured dispatcher as the default and in the captured span.
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> T {
        match &self.dispatch {
            Some(dispatch) => tracing::dispatcher::with_default(dispatch, || self.span.in_scope(work)),
            None => self.span.in_scope(work),
        }
    }

    /// Enters the context until the drop of the guard.
    #[must_use]
    pub fn enter(&self) -> Entered<'_> {
        let default = self.dispatch.as_ref().map(tracing::dispatcher::set_default);
        Entered { _span: self.span.enter(), _default: default }
    }

    /// `work`, whose each poll and whose drop run with the captured dispatcher and in the captured span.
    pub fn instrument<F: Future>(&self, work: F) -> ferrobase_spawn::Dispatched<Instrumented<F>> {
        ferrobase_spawn::dispatched(self.dispatch.clone(), work.instrument(self.span.clone()))
    }
}

impl Drop for TraceContext {
    /// Drops the span in the captured dispatcher: see the module doc.
    fn drop(&mut self) {
        if let Some(dispatch) = &self.dispatch {
            let span = std::mem::replace(&mut self.span, Span::none());
            tracing::dispatcher::with_default(dispatch, || drop(span));
        }
    }
}

/// A context entered by [`TraceContext::enter`]. The span is left first, then the dispatcher of the thread comes back.
pub struct Entered<'a> {
    _span: tracing::span::Entered<'a>,
    _default: Option<tracing::dispatcher::DefaultGuard>,
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use tracing_subscriber::layer::SubscriberExt as _;

    use super::TraceContext;

    /// A dispatch that keeps the name of each span that it closes.
    fn closing() -> (tracing::Dispatch, Arc<Mutex<Vec<String>>>) {
        struct Closed(Arc<Mutex<Vec<String>>>);
        impl<S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>> tracing_subscriber::Layer<S> for Closed {
            fn on_close(&self, id: tracing::span::Id, ctx: tracing_subscriber::layer::Context<'_, S>) {
                let name = ctx.span(&id).map(|span| span.name().to_owned()).unwrap_or_default();
                self.0.lock().unwrap_or_else(PoisonError::into_inner).push(name);
            }
        }
        ferrobase_testlog::keep_call_sites_open();
        let closed = Arc::new(Mutex::new(Vec::new()));
        (tracing::Dispatch::new(tracing_subscriber::registry().with(Closed(Arc::clone(&closed)))), closed)
    }

    /// Under `dispatch`: an `outer` span, an `inner` child, and `carry` called in `inner`. Both spans are dropped, so the
    /// result of `carry` holds the last handle of `inner`.
    fn in_inner<T>(dispatch: &tracing::Dispatch, carry: impl FnOnce() -> T) -> T {
        tracing::dispatcher::with_default(dispatch, || {
            let outer = tracing::info_span!("outer");
            let inner = outer.in_scope(|| tracing::info_span!("inner"));
            inner.in_scope(carry)
        })
    }

    /// The names that `closed` holds, as a sorted list.
    fn sorted(closed: &Mutex<Vec<String>>) -> Vec<String> {
        let mut names = closed.lock().unwrap_or_else(PoisonError::into_inner).clone();
        names.sort();
        names
    }

    /// Fix I: a context dropped on a thread with another default (none here) closes `inner`; the registry releases
    /// `outer` through the default of that thread unless the context drops its span in its own dispatch.
    #[test]
    fn a_context_dropped_on_another_thread_closes_its_parent_in_its_dispatch() {
        let (dispatch, closed) = closing();
        let context = in_inner(&dispatch, TraceContext::capture);
        ferrobase_spawn::spawn_thread(move || drop(context)).join().expect("the thread ends");
        assert_eq!(sorted(&closed), ["inner", "outer"], "the dispatch of the context closes the span and its parent");
    }

    /// Fix I: as above, for the future of `instrument`, polled to its end and dropped by a runtime outside the dispatch.
    #[test]
    fn an_instrumented_future_dropped_on_another_thread_closes_its_parent_in_its_dispatch() {
        let (dispatch, closed) = closing();
        let future = in_inner(&dispatch, || TraceContext::capture().instrument(async {}));
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
        runtime.block_on(future);
        assert_eq!(sorted(&closed), ["inner", "outer"], "the dispatch of the context closes the span and its parent");
    }

    #[test]
    fn a_thread_with_no_subscriber_gives_no_dispatcher() {
        let context = ferrobase_spawn::spawn_thread(TraceContext::capture).join().unwrap();
        assert!(context.dispatch.is_none(), "{:?}", context.dispatch);
    }
}
