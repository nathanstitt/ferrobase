//! The lingering close of each HTTP connection that we serve (as nginx does): a request body that the handler did not
//! read is read and dropped after the answer, in bounds of bytes and of time.
//!
//! A route that refuses before it reads the body (a 404 for a missing resource, a 401 of Basic, a 405) drops the body.
//! hyper then reads only the body bytes that are ready, and closes the connection after the answer. A client that writes
//! its body late writes it to a closed socket; the kernel of the server resets the connection, and the client often
//! loses the answer (on macOS a socket option call then fails with EINVAL). With this layer, the body stays alive after
//! the handler. When hyper drops the body of the answer (the answer is written or in the write buffer), a task reads the
//! rest of the request body: the connection then stays open for the next request. Past [`Linger::bytes`] or
//! [`Linger::wait`] the task drops the body, and hyper closes the connection as before.
//!
//! Each serve path applies it: [`crate::public_serve::serve_connection`] (the TLS listener, port 80 and the HTTP
//! socket of a shard) wraps its router in [`LingerService`]. Each `axum::serve` of the binary (the loopback listener,
//! the dev server and its test hooks, the config socket of a shard) gives its router through [`lingering`].
//!
//! The route drains of `ferrobase` (`routes_http::drain_later`, `drain_with`, and the file routes) stay. They drain a
//! body that the route service refused or stopped reading part way, with the limits of its settings and on its `Clock`
//! (the clock of the tests of those routes). A task of the route holds that body, so this layer sees a live reader and
//! does nothing. This layer covers each body that no code holds after the answer. The cost is two mechanisms, each for
//! its own case.
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use bytes::Bytes;
use http_body_util::BodyExt as _;
use hyper::body::{Body as HttpBody, Frame, SizeHint};

/// The most bytes of an unread request body that the server reads after the answer. A body that is longer closes the
/// connection.
pub const LINGER_BYTES: u64 = 64 * 1024;

/// The most time that the server waits for the rest of an unread request body after the answer.
pub const LINGER_WAIT: Duration = Duration::from_secs(5);

/// The bounds of the read of an unread request body after the answer.
#[derive(Debug, Clone, Copy)]
pub struct Linger {
    /// The most bytes that are read.
    pub bytes: u64,
    /// The most time of the read, on the clock of tokio.
    pub wait: Duration,
}

impl Linger {
    /// The bounds of each serve path: [`LINGER_BYTES`] and [`LINGER_WAIT`].
    pub const DEFAULT: Linger = Linger { bytes: LINGER_BYTES, wait: LINGER_WAIT };
}

impl Default for Linger {
    fn default() -> Linger {
        Linger::DEFAULT
    }
}

/// `router` with [`LingerLayer`] and [`Linger::DEFAULT`]: the router that each `axum::serve` of the binary serves.
pub fn lingering(router: axum::Router) -> axum::Router {
    router.layer(LingerLayer(Linger::DEFAULT))
}

/// The layer that wraps each route of a router in [`LingerService`].
#[derive(Debug, Clone, Copy, Default)]
pub struct LingerLayer(pub Linger);

impl<S> tower::Layer<S> for LingerLayer {
    type Service = LingerService<S>;

    fn layer(&self, inner: S) -> LingerService<S> {
        LingerService { inner, limits: self.0 }
    }
}

/// A service that keeps the request body of each call alive after the handler, and reads its rest after the answer.
#[derive(Debug, Clone)]
pub struct LingerService<S> {
    inner: S,
    limits: Linger,
}

impl<S> LingerService<S> {
    /// `inner` with the bounds `limits`.
    pub fn new(inner: S, limits: Linger) -> LingerService<S> {
        LingerService { inner, limits }
    }
}

impl<S> tower::Service<Request> for LingerService<S>
where
    S: tower::Service<Request, Response = Response, Error = Infallible>,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let (parts, body) = request.into_parts();
        if body.is_end_stream() {
            return Box::pin(self.inner.call(Request::from_parts(parts, body)));
        }
        let unread = Arc::new(Mutex::new(body));
        let future = self.inner.call(Request::from_parts(parts, Body::new(SharedBody(Arc::clone(&unread)))));
        let limits = self.limits;
        Box::pin(async move {
            let response = future.await?;
            Ok(response.map(|inner| Body::new(LingeringBody { inner, unread: Some(unread), limits })))
        })
    }
}

/// The request body that the handler gets: it reads the body that the layer keeps.
struct SharedBody(Arc<Mutex<Body>>);

impl HttpBody for SharedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let mut body = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Pin::new(&mut *body).poll_frame(context)
    }

    fn is_end_stream(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).size_hint()
    }
}

/// The body of an answer. When hyper drops it, a task reads the rest of the request body.
struct LingeringBody {
    inner: Body,
    unread: Option<Arc<Mutex<Body>>>,
    limits: Linger,
}

impl HttpBody for LingeringBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.inner).poll_frame(context)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for LingeringBody {
    fn drop(&mut self) {
        // An answer that streams the request body holds a reader of it: drop it first.
        drop(std::mem::take(&mut self.inner));
        let Some(unread) = self.unread.take() else { return };
        // A reader that is still alive (a task of the handler) reads the body itself: the layer does not touch it.
        let Ok(unread) = Arc::try_unwrap(unread) else { return };
        let body = unread.into_inner().unwrap_or_else(PoisonError::into_inner);
        if body.is_end_stream() {
            return;
        }
        // hyper drops the body of the answer in its connection task, which runs on a runtime. With no runtime (a body
        // that a test drops) the body drops at once, as with no layer.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            ferrobase_spawn::spawn_on(&runtime, drain(body, self.limits));
        }
    }
}

/// Reads and drops `body` until it ends, or until it passes `limits.bytes` or `limits.wait`. A body whose length is
/// known to pass `limits.bytes` is not read.
async fn drain(mut body: Body, limits: Linger) {
    if body.size_hint().lower() > limits.bytes {
        return;
    }
    let reading = async {
        let mut seen = 0_u64;
        while let Some(Ok(frame)) = body.frame().await {
            let length = frame.data_ref().map_or(0, Bytes::len);
            seen = seen.saturating_add(u64::try_from(length).unwrap_or(u64::MAX));
            if seen > limits.bytes {
                return;
            }
        }
    };
    let _ = tokio::time::timeout(limits.wait, reading).await;
}
