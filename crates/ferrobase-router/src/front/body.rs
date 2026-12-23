//! The bodies of the proxy (plan 9-2, ruling 14): each one streams, with no buffer of the whole body.
//!
//! [`Outbound`] is the client's request body on its way to a shard: it drops each trailer frame, and it records whether
//! a byte of it was read, so the router knows when it can send the request again (ruling 14). [`Inbound`] is the
//! answer of a shard on its way to the client: data frames only; it gives the connection back to the pool only at the
//! end of a whole answer to a request whose whole body was sent, and it holds the request in flight (and the count of
//! its client) until its end or its drop.
use std::{
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use axum::body::Body;
use bytes::Bytes;
use hyper::body::{Body as _, Frame, Incoming, SizeHint};

use super::pool::{Pool, Pooled};

/// The client's request body, which a retry can take back when no byte of it was read.
#[derive(Clone)]
pub struct Shared {
    slot: Arc<Mutex<Option<Body>>>,
    read: Arc<AtomicBool>,
    /// Set when the whole body went to the shard: only then can the connection carry another request.
    sent: Arc<AtomicBool>,
    hint: SizeHint,
    empty: bool,
}

impl Shared {
    /// The shared slot of `body`.
    #[must_use]
    pub fn new(body: Body) -> Shared {
        let empty = body.is_end_stream() || body.size_hint().exact() == Some(0);
        let hint = body.size_hint();
        Shared::with(Some(body), hint, empty)
    }

    fn with(body: Option<Body>, hint: SizeHint, empty: bool) -> Shared {
        let (read, sent) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(empty)));
        Shared { slot: Arc::new(Mutex::new(body)), read, sent, hint, empty }
    }

    /// The body for a second send, when the request has no body or no byte of it was read from the client (ruling 14).
    /// The body leaves this slot under its lock, so the first send can read no more of it: it ends there.
    #[must_use]
    pub fn again(&self) -> Option<Shared> {
        let mut slot = self.slot();
        if !self.empty && self.read.load(Ordering::SeqCst) {
            return None;
        }
        Some(Shared::with(slot.take(), self.hint, self.empty))
    }

    /// The flag that is set when the whole body went to the shard (at once for an empty body).
    #[must_use]
    pub fn sent(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.sent)
    }

    /// A new body over the same slot, for one send.
    #[must_use]
    pub fn outbound(&self) -> Outbound {
        Outbound { shared: self.clone() }
    }

    fn slot(&self) -> MutexGuard<'_, Option<Body>> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The client's request body on its way to a shard: data frames only; the trailers of a request never pass.
pub struct Outbound {
    shared: Shared,
}

impl hyper::body::Body for Outbound {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let shared = self.shared.clone();
        let mut slot = shared.slot();
        // A body that a second send took: this send ends here, and its connection is not used again.
        let Some(body) = slot.as_mut() else { return Poll::Ready(None) };
        loop {
            match Pin::new(&mut *body).poll_frame(context) {
                Poll::Ready(Some(Ok(frame))) => {
                    let Ok(data) = frame.into_data() else { continue };
                    if !data.is_empty() {
                        shared.read.store(true, Ordering::SeqCst);
                    }
                    if body.is_end_stream() {
                        shared.sent.store(true, Ordering::SeqCst);
                    }
                    return Poll::Ready(Some(Ok(Frame::data(data))));
                }
                Poll::Ready(None) => {
                    shared.sent.store(true, Ordering::SeqCst);
                    return Poll::Ready(None);
                }
                other => return other,
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        let slot = self.shared.slot();
        let Some(body) = slot.as_ref() else { return true };
        let ended = body.is_end_stream();
        if ended {
            self.shared.sent.store(true, Ordering::SeqCst);
        }
        ended
    }

    fn size_hint(&self) -> SizeHint {
        self.shared.hint
    }
}

/// What an answer holds until its end: the request in flight and the count of its client.
pub type Held = Box<dyn std::any::Any + Send>;

/// The answer of a shard on its way to the client.
pub struct Inbound {
    prefix: Option<Bytes>,
    inner: Incoming,
    /// The connection and its pool, until the end of a whole answer.
    back: Option<(Pool, Pooled)>,
    /// Set when the whole request body went to the shard ([`Shared::sent`]).
    sent: Arc<AtomicBool>,
    _held: Vec<Held>,
}

impl Inbound {
    /// The answer body `inner`, with the bytes `prefix` that the router read from it first. `back`: the connection to
    /// give back at the end; `sent`: set when the whole request body went to the shard. When the answer is already at
    /// its end, its end is at once.
    #[must_use]
    pub fn new(
        prefix: Option<Bytes>,
        inner: Incoming,
        ended: bool,
        back: Option<(Pool, Pooled)>,
        held: Vec<Held>,
        sent: Arc<AtomicBool>,
    ) -> Inbound {
        let mut body = Inbound { prefix: prefix.filter(|bytes| !bytes.is_empty()), inner, back, sent, _held: held };
        if ended || body.inner.is_end_stream() {
            body.finish(true);
        }
        body
    }

    /// The end of the answer. The connection goes back to the pool only after a whole answer to a request whose whole
    /// body went to the shard; else it is dropped (closed): a connection that still sends a body cannot carry another
    /// request.
    fn finish(&mut self, whole: bool) {
        if let Some((pool, pooled)) = self.back.take()
            && whole
            && self.sent.load(Ordering::SeqCst)
        {
            pool.give_back(pooled);
        }
    }
}

impl hyper::body::Body for Inbound {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        if let Some(prefix) = self.prefix.take() {
            return Poll::Ready(Some(Ok(Frame::data(prefix))));
        }
        if self.back.is_none() && self.inner.is_end_stream() {
            return Poll::Ready(None);
        }
        loop {
            let polled = Pin::new(&mut self.inner).poll_frame(context);
            match &polled {
                Poll::Ready(None) => self.finish(true),
                Poll::Ready(Some(Err(_))) => self.finish(false),
                Poll::Ready(Some(Ok(_))) if self.inner.is_end_stream() => self.finish(true),
                _ => {}
            }
            // The trailers of an answer never pass (ruling 14): they could carry `Ferrobase-Org` or a hop-by-hop name.
            if let Poll::Ready(Some(Ok(frame))) = &polled
                && !frame.is_data()
            {
                if self.inner.is_end_stream() {
                    return Poll::Ready(None);
                }
                continue;
            }
            return polled;
        }
    }

    fn is_end_stream(&self) -> bool {
        self.prefix.is_none() && self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let inner = self.inner.size_hint();
        let Some(prefix) = &self.prefix else { return inner };
        let length = u64::try_from(prefix.len()).unwrap_or(u64::MAX);
        // A new hint: the lower bound first, with no upper bound, so no bound is ever below the other.
        let mut hint = SizeHint::new();
        hint.set_lower(inner.lower().saturating_add(length));
        if let Some(upper) = inner.upper() {
            hint.set_upper(upper.saturating_add(length));
        }
        hint
    }
}
