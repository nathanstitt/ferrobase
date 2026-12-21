//! The `tracing` context of a caller, carried into another thread (docs/specs/2026-12-06-js-runtime-3-design.md,
//! section 12.2, item 4; the way of omnidoc's `TraceContext`).
//!
//! A new thread starts with the global dispatcher and no span. A caller that sets a scoped subscriber (a test capture)
//! or that runs in a span (a `write`, a hook call) does not see the events of a worker thread (the writer, a runtime
//! thread, the blocking pool) unless the worker runs in the context of the caller. The caller captures its context and
//! the worker runs its work for that caller inside it.
use std::future::Future;

use tracing::instrument::{Instrument, WithSubscriber};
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

    /// `work`, whose each poll runs with the captured dispatcher and in the captured span.
    pub fn instrument<F: Future>(&self, work: F) -> impl Future<Output = F::Output> {
        let work = work.instrument(self.span.clone());
        let dispatch = self.dispatch.clone();
        async move {
            match dispatch {
                Some(dispatch) => work.with_subscriber(dispatch).await,
                None => work.await,
            }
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
    use super::TraceContext;

    #[test]
    fn a_thread_with_no_subscriber_gives_no_dispatcher() {
        let context = ferrobase_spawn::spawn_thread(TraceContext::capture).join().unwrap();
        assert!(context.dispatch.is_none(), "{:?}", context.dispatch);
    }
}
