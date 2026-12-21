//! The HTTP/1.1 loop of a public listener (the TLS listener and port 80). `axum::serve` gives hyper no timer, so its
//! `header_read_timeout` cannot run; this loop gives each connection a timer. hyper arms that limit for each head, from
//! the moment that it waits for one: so it cuts a later head that is slow, and a keep-alive connection that is idle.
use std::future::Future as _;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use axum::serve::Listener;
use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Sleep;
use tower::ServiceExt as _;

use crate::linger::{Linger, LingerService};

/// The limits of a public connection.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The time that each request head has to come, from the end of the answer before it (or from the start for the
    /// first one). It is also the idle time of a keep-alive connection.
    pub head: Duration,
    /// The time with no progress: no byte of an answer that the peer takes, and no byte of a request body that comes.
    pub progress: Duration,
    /// The bounds of the read of an unread request body after the answer ([`crate::linger`]).
    pub linger: Linger,
}

/// True while the handler of a request may still read its body.
type BodyActive = Arc<AtomicBool>;

/// A request body that tells the io when it is being read, so that the io can limit the time with no body byte. A read
/// that waits while no body is read (an idle keep-alive connection, an upgraded socket) is not limited here.
struct TrackedBody {
    inner: Incoming,
    active: BodyActive,
}

impl TrackedBody {
    fn new(inner: Incoming, active: BodyActive) -> TrackedBody {
        active.store(!inner.is_end_stream(), Ordering::SeqCst);
        TrackedBody { inner, active }
    }
}

impl Body for TrackedBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        let poll = Pin::new(&mut self.inner).poll_frame(context);
        if matches!(poll, Poll::Ready(None | Some(Err(_)))) || self.inner.is_end_stream() {
            self.active.store(false, Ordering::SeqCst);
        }
        poll
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for TrackedBody {
    fn drop(&mut self) {
        self.active.store(false, Ordering::SeqCst);
    }
}

/// The io of a connection with the two progress limits. A write that is blocked for `limit` with no byte taken fails with
/// `TimedOut`, and so does a read of a request body that waits for `limit` with no byte. The timers run on tokio's clock.
struct ProgressIo<T> {
    inner: T,
    limit: Duration,
    body_active: BodyActive,
    write_timer: Option<Pin<Box<Sleep>>>,
    read_timer: Option<Pin<Box<Sleep>>>,
}

/// True when the wait that `timer` times has lasted for `limit`; starts the timer at the first call of a wait.
fn expired(timer: &mut Option<Pin<Box<Sleep>>>, limit: Duration, context: &mut Context<'_>) -> bool {
    timer.get_or_insert_with(|| Box::pin(tokio::time::sleep(limit))).as_mut().poll(context).is_ready()
}

fn stalled() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the peer made no progress within the limit")
}

impl<T: AsyncRead + Unpin> AsyncRead for ProgressIo<T> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let read = Pin::new(&mut this.inner).poll_read(context, buf);
        if read.is_pending() && this.body_active.load(Ordering::SeqCst) {
            if expired(&mut this.read_timer, this.limit, context) {
                return Poll::Ready(Err(stalled()));
            }
        } else {
            this.read_timer = None;
        }
        read
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for ProgressIo<T> {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let write = Pin::new(&mut this.inner).poll_write(context, buf);
        this.after_write(&write, context)?;
        write
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let flush = Pin::new(&mut this.inner).poll_flush(context);
        this.after_write(&flush, context)?;
        flush
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}

impl<T> ProgressIo<T> {
    /// The write timer: a write that is pending starts it, a write that made progress ends it.
    fn after_write<R>(&mut self, write: &Poll<R>, context: &mut Context<'_>) -> io::Result<()> {
        if write.is_pending() {
            if expired(&mut self.write_timer, self.limit, context) {
                return Err(stalled());
            }
        } else {
            self.write_timer = None;
        }
        Ok(())
    }
}

/// Serves one connection until it ends. Each request gets `ConnectInfo<SocketAddr>` (the peer). An upgrade (the sync
/// socket) is served; no timer of `limits.head` runs after it. A request body that the router did not read is read
/// after the answer, in the bounds of `limits.linger` ([`crate::linger`]).
pub async fn serve_connection<I>(io: I, peer: SocketAddr, router: Router, limits: Limits)
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let body_active = Arc::new(AtomicBool::new(false));
    let tracking = body_active.clone();
    let router = LingerService::new(router, limits.linger);
    let service = hyper::service::service_fn(move |mut request: hyper::Request<Incoming>| {
        request.extensions_mut().insert(ConnectInfo(peer));
        let router = router.clone();
        let request = request.map(|body| axum::body::Body::new(TrackedBody::new(body, tracking.clone())));
        async move { router.oneshot(request).await }
    });
    let mut builder = http1::Builder::new();
    builder.timer(TokioTimer::new()).header_read_timeout(limits.head);
    let io = ProgressIo { inner: io, limit: limits.progress, body_active, write_timer: None, read_timer: None };
    let connection = builder.serve_connection(TokioIo::new(io), service).with_upgrades();
    if let Err(error) = connection.await {
        tracing::debug!(%peer, %error, "a public connection ended with an error");
    }
}

/// Accepts from `listener` for ever and serves each connection in its own task.
///
/// # Errors
/// Never returns an error; the type is that of `axum::serve`, so a caller treats each listener alike.
pub async fn serve_public<L>(mut listener: L, router: Router, limits: Limits) -> io::Result<()>
where
    L: Listener<Addr = SocketAddr>,
    L::Io: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    loop {
        let (io, peer) = listener.accept().await;
        ferrobase_spawn::spawn(serve_connection(io, peer, router.clone(), limits));
    }
}

#[cfg(test)]
mod tests {
    //! The clock of these tests is the paused clock of tokio, and the connection is in memory: no test waits for real time.
    use axum::body::Bytes;
    use axum::routing::{get, post};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};

    use super::*;
    use crate::linger::LINGER_BYTES;

    /// Not the 30 s that hyper uses with no setting: a limit that is not applied fails the tests.
    const LIMIT: Duration = Duration::from_secs(10);
    const HOUR: Duration = Duration::from_secs(3600);
    const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: a.test\r\n\r\n";
    /// The answer of `/big`: much more than the buffer of the connection, so the server waits for the client to read.
    const BIG: usize = 1 << 20;

    fn started(head: Duration, progress: Duration) -> DuplexStream {
        started_with(head, progress, Linger::DEFAULT)
    }

    /// As [`started`], with the bounds `linger` of an unread body. `/refuse` answers 401 `no` and reads no body.
    fn started_with(head: Duration, progress: Duration, linger: Linger) -> DuplexStream {
        let (client, server) = tokio::io::duplex(4096);
        let router = Router::new()
            .route("/", get(|| async { "ok" }))
            .route("/big", get(|| async { vec![b'a'; BIG] }))
            .route("/len", post(|body: Bytes| async move { body.len().to_string() }))
            .route("/refuse", post(|| async { (axum::http::StatusCode::UNAUTHORIZED, "no") }));
        ferrobase_spawn::spawn(serve_connection(server, "192.0.2.9:40000".parse().unwrap(), router, Limits { head, progress, linger }));
        client
    }

    /// Reads one answer (the head and a body of two bytes) and returns its text.
    async fn answer(client: &mut DuplexStream) -> String {
        reply(client, b"\r\n\r\nok").await
    }

    /// Reads one answer that ends with `end` and returns its text.
    async fn reply(client: &mut DuplexStream, end: &[u8]) -> String {
        let mut text = Vec::new();
        let mut buffer = [0_u8; 256];
        while !text.ends_with(end) {
            let count = client.read(&mut buffer).await.expect("an answer");
            assert_ne!(count, 0, "the connection ended before the answer: {}", String::from_utf8_lossy(&text));
            text.extend_from_slice(&buffer[..count]);
        }
        String::from_utf8(text).unwrap()
    }

    /// True when the server ended the connection before `span` passed.
    async fn ended_within(client: &mut DuplexStream, span: Duration) -> bool {
        let mut buffer = [0_u8; 16];
        matches!(tokio::time::timeout(span, client.read(&mut buffer)).await, Ok(Ok(0) | Err(_)))
    }

    /// Reads to the end of the connection; `None` when it does not end within two hours of the paused clock.
    async fn read_to_end(client: &mut DuplexStream) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let ended = tokio::time::timeout(HOUR * 2, client.read_to_end(&mut out)).await;
        ended.ok().map(|_| out)
    }

    /// A second head that is not complete in the limit is cut, as the first is; the twin that sends it at once is served.
    #[tokio::test(start_paused = true)]
    async fn a_later_head_that_is_slow_is_cut() {
        let mut client = started(LIMIT, HOUR);
        client.write_all(REQUEST).await.unwrap();
        assert!(answer(&mut client).await.starts_with("HTTP/1.1 200"));
        client.write_all(b"GET / HT").await.unwrap();
        assert!(ended_within(&mut client, LIMIT * 2).await, "a head that does not end is cut at the limit");

        let mut twin = started(LIMIT, HOUR);
        twin.write_all(REQUEST).await.unwrap();
        answer(&mut twin).await;
        twin.write_all(REQUEST).await.unwrap();
        assert!(answer(&mut twin).await.starts_with("HTTP/1.1 200"), "the twin gets its second answer");
    }

    /// A keep-alive connection with no request is closed at the limit; before it, it stays open and serves.
    #[tokio::test(start_paused = true)]
    async fn an_idle_keep_alive_connection_is_closed_at_the_limit() {
        let mut client = started(LIMIT, HOUR);
        client.write_all(REQUEST).await.unwrap();
        answer(&mut client).await;
        assert!(!ended_within(&mut client, LIMIT / 2).await, "the connection is open before the limit");
        client.write_all(REQUEST).await.unwrap();
        answer(&mut client).await;
        assert!(ended_within(&mut client, LIMIT * 2).await, "an idle connection is closed at the limit");
    }

    /// A peer that takes no byte of the answer for the progress limit is cut; the twin that takes it in time gets all.
    #[tokio::test(start_paused = true)]
    async fn a_peer_that_takes_no_byte_of_the_answer_is_cut() {
        let request = b"GET /big HTTP/1.1\r\nHost: a.test\r\nConnection: close\r\n\r\n";
        let mut stalled = started(HOUR, LIMIT);
        stalled.write_all(request).await.unwrap();
        tokio::time::sleep(LIMIT * 2).await;
        let got = read_to_end(&mut stalled).await.expect("the server ended the connection");
        assert!(got.len() < BIG, "a cut answer is short: {} bytes", got.len());

        let mut twin = started(HOUR, LIMIT);
        twin.write_all(request).await.unwrap();
        tokio::time::sleep(LIMIT / 2).await;
        let got = read_to_end(&mut twin).await.expect("the answer ends");
        assert!(got.len() > BIG, "the twin gets the whole answer: {} bytes", got.len());
    }

    /// A request body that stops for the progress limit cuts the connection; the twin that goes on in time is answered.
    #[tokio::test(start_paused = true)]
    async fn a_request_body_that_stops_is_cut() {
        let head = b"POST /len HTTP/1.1\r\nHost: a.test\r\nContent-Length: 100\r\nConnection: close\r\n\r\n";
        let mut stalled = started(HOUR, LIMIT);
        stalled.write_all(head).await.unwrap();
        stalled.write_all(&[b'x'; 10]).await.unwrap();
        let got = read_to_end(&mut stalled).await.expect("the server ended the connection");
        // The handler sees the read error and axum answers 400 before the close: the connection ends, and no handler ran.
        assert!(!got.starts_with(b"HTTP/1.1 200"), "no answer of the handler to a body that stops: {}", String::from_utf8_lossy(&got));

        let mut twin = started(HOUR, LIMIT);
        twin.write_all(head).await.unwrap();
        twin.write_all(&[b'x'; 10]).await.unwrap();
        tokio::time::sleep(LIMIT / 2).await;
        twin.write_all(&[b'x'; 90]).await.unwrap();
        let got = String::from_utf8(read_to_end(&mut twin).await.expect("the answer ends")).unwrap();
        assert!(got.starts_with("HTTP/1.1 200") && got.ends_with("100"), "the twin is answered: {got}");
    }

    /// The progress limit of the body is not an idle limit: a connection with no request in flight (a sync socket after
    /// its upgrade is the same to the io) is not cut by it.
    #[tokio::test(start_paused = true)]
    async fn a_quiet_connection_with_no_body_is_not_cut_by_the_progress_limit() {
        let mut client = started(HOUR, LIMIT);
        client.write_all(REQUEST).await.unwrap();
        answer(&mut client).await;
        tokio::time::sleep(LIMIT * 3).await;
        client.write_all(REQUEST).await.unwrap();
        assert!(answer(&mut client).await.starts_with("HTTP/1.1 200"));
    }

    /// The head of a POST to `/refuse` with `Expect: 100-continue` and a body of `length` bytes, or a chunked body.
    fn refused_head(length: Option<usize>) -> String {
        let framing = length.map_or_else(|| "Transfer-Encoding: chunked".to_string(), |length| format!("Content-Length: {length}"));
        format!("POST /refuse HTTP/1.1\r\nHost: a.test\r\nExpect: 100-continue\r\n{framing}\r\n\r\n")
    }

    /// Sends the head of a refused request, reads the whole answer (401), and only then writes `body`. A write to a
    /// closed connection is not an error here: the test reads what the server does next.
    async fn refused_then_late(client: &mut DuplexStream, length: Option<usize>, body: &[u8]) {
        client.write_all(refused_head(length).as_bytes()).await.unwrap();
        let refusal = reply(client, b"\r\n\r\nno").await;
        assert!(refusal.starts_with("HTTP/1.1 401"), "the refusal comes before the body, with no 100: {refusal}");
        let _ = client.write_all(body).await;
    }

    /// A body that the handler did not read and that comes after the answer is read and dropped: the connection stays
    /// open and serves the next request.
    #[tokio::test(start_paused = true)]
    async fn an_unread_body_that_comes_after_the_answer_keeps_the_connection() {
        let mut client = started(HOUR, HOUR);
        refused_then_late(&mut client, Some(10), &[b'x'; 10]).await;
        let _ = client.write_all(REQUEST).await;
        assert!(answer(&mut client).await.starts_with("HTTP/1.1 200"), "the next request on the connection is served");

        let mut chunked = started(HOUR, HOUR);
        refused_then_late(&mut chunked, None, b"a\r\nxxxxxxxxxx\r\n0\r\n\r\n").await;
        let _ = chunked.write_all(REQUEST).await;
        assert!(answer(&mut chunked).await.starts_with("HTTP/1.1 200"), "the next request after a chunked body is served");
    }

    /// A body that the handler read keeps the connection open too.
    #[tokio::test(start_paused = true)]
    async fn a_body_that_the_handler_read_keeps_the_connection() {
        let mut client = started(HOUR, HOUR);
        for _ in 0..2 {
            client.write_all(b"POST /len HTTP/1.1\r\nHost: a.test\r\nContent-Length: 3\r\n\r\nabc").await.unwrap();
            assert!(reply(&mut client, b"\r\n\r\n3").await.starts_with("HTTP/1.1 200"));
        }
    }

    /// An unread body over the byte bound closes the connection after the answer, by its length or by the bytes that
    /// come; the twin at the bound keeps it.
    #[tokio::test(start_paused = true)]
    async fn an_unread_body_over_the_byte_bound_closes_the_connection() {
        // The time bound is far past the wait of the test: only the byte bound can close.
        let linger = Linger { bytes: 100, wait: HOUR * 4 };
        let mut long = started_with(HOUR, HOUR, linger);
        refused_then_late(&mut long, Some(101), &[b'x'; 101]).await;
        assert!(ended_within(&mut long, HOUR).await, "a length over the bound closes the connection");

        let mut chunked = started_with(HOUR, HOUR, linger);
        // No last chunk: a body that ends in the bytes that are read is complete, and keeps the connection.
        refused_then_late(&mut chunked, None, format!("c8\r\n{}\r\n", "x".repeat(200)).as_bytes()).await;
        assert!(ended_within(&mut chunked, HOUR).await, "chunked bytes over the bound close the connection");

        let mut twin = started_with(HOUR, HOUR, linger);
        refused_then_late(&mut twin, Some(100), &[b'x'; 100]).await;
        let _ = twin.write_all(REQUEST).await;
        assert!(answer(&mut twin).await.starts_with("HTTP/1.1 200"), "a body at the bound keeps the connection");
    }

    /// An unread body that does not end within the time bound closes the connection at the bound, not before it.
    #[tokio::test(start_paused = true)]
    async fn an_unread_body_that_does_not_end_closes_at_the_time_bound() {
        let mut client = started_with(HOUR, HOUR, Linger { bytes: LINGER_BYTES, wait: LIMIT });
        refused_then_late(&mut client, Some(10), &[b'x'; 5]).await;
        // The paused clock does not move while the client reads the answer: the drain starts at the time of the answer.
        let millisecond = Duration::from_millis(1);
        assert!(!ended_within(&mut client, LIMIT - millisecond).await, "the connection is open 1 ms before the bound");
        assert!(ended_within(&mut client, millisecond * 2).await, "the connection closes just after the bound");
    }
}
