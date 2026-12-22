//! The HTTP socket of a shard (plan 9-1, Task 7; rulings 18 and 21): HTTP/1.1 over a Unix socket, from the supervisor
//! only (the socket file has the mode 0600 in a directory of mode 0700, ruling 5).
//!
//! Each request names its org with exactly one [`ORG_HEADER`] (in any case of the name). The value must be the name of
//! an org of the table of the shard; else the answer is 421 `misdirected`, with a text that names no org. A request of
//! an org whose close started gets 503 `closing` with `Retry-After: 1` (`OrgApp::serve`). The header goes before the
//! router of the org sees the request, and each request has the peer [`PEER`]: each org of a shard has the one trusted
//! proxy [`TRUSTED_PROXY`], so its auth layer reads the client address from `X-Forwarded-For`, which the supervisor
//! always sets.
//!
//! The shard marks its own 421 and 503 with [`SHARD_ANSWER_HEADER`], and removes that header from each answer of an
//! app, so the router can tell them apart (plan 9-2, ruling R-7-1).
//!
//! A connection can carry the requests of more than one org: each request goes to the org of its own header, never to
//! the org of an earlier request of the connection. After the upgrade of a WebSocket, the connection carries the frames
//! of that org only.
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, OnceLock, Weak},
    task::{Context, Poll},
    time::Instant,
};

use axum::{
    Json, Router,
    extract::Request,
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use ferrobase_tls::public_serve::Limits;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::{
    OrgApp, Shard, ShardCode,
    protocol::{ErrorAnswer, ErrorBody, ORG_HEADER, SHARD_ANSWER_HEADER, SHARD_ANSWER_VALUE},
    slot::Served,
};

/// The peer address of each request of the HTTP socket (ruling 18).
pub const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

/// The one trusted proxy of each org of a shard (ruling 18): the range of [`PEER`].
pub const TRUSTED_PROXY: &str = "127.0.0.1/32";

/// The key of the trusted proxies of an org.
pub(super) const TRUSTED_PROXY_KEY: &str = "http.trustedProxy";

/// The limits of a connection: the limits of a public listener. The head limit is also the idle time of a keep-alive
/// connection; no limit runs on a WebSocket after its upgrade, other than the progress of its writes.
const LIMITS: Limits = Limits {
    head: ferrobase_sync::head_timeout::HEAD_TIMEOUT,
    progress: crate::tls_service::PROGRESS_TIMEOUT,
    linger: ferrobase_tls::linger::Linger::DEFAULT,
};

/// Accepts on the HTTP socket `listener` until the task ends, and serves each connection on a detached task of its own
/// (a connection is of the shard, not of one org: each request runs in the `org` span of its own org).
pub async fn serve(listener: tokio::net::UnixListener, shard: Arc<Shard>) {
    super::accept_each("http", listener, |stream| {
        ferrobase_log::spawn_detached(serve_connection(stream, Arc::clone(&shard)));
    })
    .await;
}

/// Serves one connection of the HTTP socket until it ends.
async fn serve_connection(stream: tokio::net::UnixStream, shard: Arc<Shard>) {
    let upgraded: Arc<OnceLock<Weak<OrgApp>>> = Arc::new(OnceLock::new());
    let io = ActivityIo { inner: stream, upgraded: Arc::clone(&upgraded) };
    let router = Router::new().fallback(move |request: Request| {
        let (shard, upgraded) = (Arc::clone(&shard), Arc::clone(&upgraded));
        async move { dispatch(&shard, &upgraded, request).await }
    });
    ferrobase_tls::public_serve::serve_connection(io, PEER, router, LIMITS).await;
}

/// Sends one request to the org of its header (ruling 18), and counts it (ruling 21). `upgraded` takes the org of the
/// connection after the upgrade of a WebSocket.
async fn dispatch(shard: &Shard, upgraded: &OnceLock<Weak<OrgApp>>, mut request: Request) -> Response {
    // An org whose close started keeps its slot until the close ends: its requests get 503 `closing` in `serve`.
    let Some(app) = super::config::org_of(request.headers()).ok().and_then(|org| shard.app(&org)) else {
        // A defect of the supervisor or a race with a close: one line of the shard, with the count of the headers and
        // the path. The value of a header is never in the line.
        tracing::warn!(
            event = "misdirected",
            headers = request.headers().get_all(ORG_HEADER).iter().count(),
            path = request.uri().path(),
            "a request of the HTTP socket names no open org"
        );
        return marked(misdirected());
    };
    // The request has the peer `PEER` already (`serve_connection`).
    request.headers_mut().remove(ORG_HEADER);
    let started = Instant::now();
    // The refusal of a closing org (503 `closing`) is no request of the org: it moves no counter (ruling 21).
    let mut response = match app.serve_admitted(request).await {
        Served::Admitted(response) => response,
        Served::Refused(refused) => return marked(refused),
    };
    // Only the shard marks its own answers: an app cannot (plan 9-2, ruling R-7-1).
    response.headers_mut().remove(SHARD_ANSWER_HEADER);
    app.note_activity();
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        // After the upgrade the connection carries no more requests: each byte that comes is a frame of this org. A
        // connection upgrades one time only, so the cell is empty here.
        let _ = upgraded.set(Arc::downgrade(&app));
    } else {
        app.note_request(started.elapsed());
    }
    response
}

/// `response` with the mark of an answer of the shard itself ([`SHARD_ANSWER_HEADER`]): the router sends a request
/// again only after a marked 421 `misdirected` or 503 `closing` (plan 9-2, ruling R-7-1).
fn marked(mut response: Response) -> Response {
    response.headers_mut().insert(SHARD_ANSWER_HEADER, axum::http::HeaderValue::from_static(SHARD_ANSWER_VALUE));
    response
}

/// The answer 421 `misdirected`: the same text for each cause, which names no org.
fn misdirected() -> Response {
    let body = ErrorAnswer {
        error: ErrorBody {
            code: ShardCode::Misdirected.as_str().to_string(),
            message: format!("the request must name one open org in one {ORG_HEADER} header"),
        },
    };
    (StatusCode::MISDIRECTED_REQUEST, Json(body)).into_response()
}

/// The stream of a connection: after the upgrade of a WebSocket, each byte that comes moves the activity of its org.
struct ActivityIo {
    inner: tokio::net::UnixStream,
    /// The org of the connection after an upgrade.
    upgraded: Arc<OnceLock<Weak<OrgApp>>>,
}

impl AsyncRead for ActivityIo {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let before = buf.filled().len();
        let poll = Pin::new(&mut this.inner).poll_read(context, buf);
        if buf.filled().len() > before
            && let Some(app) = this.upgraded.get().and_then(Weak::upgrade)
        {
            app.note_activity();
        }
        poll
    }
}

impl AsyncWrite for ActivityIo {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(context, buf)
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, context: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(context, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}
