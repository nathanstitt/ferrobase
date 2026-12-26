//! One connection of a listener: its stream, its read buffer, its idle limit and its stop watch.
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use ferrobase_tls::conn_cap::ConnPermit;
use ferrobase_tls::mail::{MailTls, TlsInfo};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, watch};
use tokio::time::Sleep;
use tokio_rustls::server::TlsStream;

use crate::accept::{FrontTls, Stream};
use crate::counts::Counters;
use crate::tls::{Handshakes, drop_ready};
use crate::{ListenError, TlsMode};

/// The most bytes of one read from the socket.
const CHUNK: usize = 4096;

/// The stream of a connection.
enum ConnStream {
    Plain(Box<dyn Stream>),
    Tls(Box<TlsStream<Box<dyn Stream>>>),
}

impl ConnStream {
    fn poll_read(&mut self, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self {
            ConnStream::Plain(stream) => Pin::new(stream).poll_read(context, buf),
            ConnStream::Tls(stream) => Pin::new(stream.as_mut()).poll_read(context, buf),
        }
    }

    fn poll_write(&mut self, context: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match self {
            ConnStream::Plain(stream) => Pin::new(stream).poll_write(context, buf),
            ConnStream::Tls(stream) => Pin::new(stream.as_mut()).poll_write(context, buf),
        }
    }

    fn poll_flush(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self {
            ConnStream::Plain(stream) => Pin::new(stream).poll_flush(context),
            ConnStream::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(context),
        }
    }

    fn poll_shutdown(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self {
            ConnStream::Plain(stream) => Pin::new(stream).poll_shutdown(context),
            ConnStream::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(context),
        }
    }
}

/// The state of the idle limit of a connection.
#[derive(Default)]
struct Idle {
    /// The longest wait of one read; `None`: no limit.
    limit: Option<Duration>,
    /// The text that the layer writes before it closes an idle connection.
    close: &'static [u8],
    /// The end of the current wait (of a read, or of the write of the close text).
    timer: Option<Pin<Box<Sleep>>>,
    /// The bytes of the close text written so far, after the limit was reached.
    closing: Option<usize>,
    /// The close is done: each later read gives `ListenError::Idle`.
    closed: bool,
}

/// What a listener gives a connection.
pub(crate) struct Parts {
    pub(crate) stream: Box<dyn Stream>,
    pub(crate) peer: SocketAddr,
    pub(crate) local: SocketAddr,
    /// The TLS that a front ended, if any.
    pub(crate) front_tls: Option<FrontTls>,
    pub(crate) mode: TlsMode,
    pub(crate) tls: Option<MailTls>,
    pub(crate) stopping: watch::Receiver<bool>,
    pub(crate) counters: Arc<Counters>,
    pub(crate) handshakes: Arc<Handshakes>,
    pub(crate) permit: ConnPermit,
}

/// One connection that a listener admitted. It holds its place of the caps until it drops.
pub struct Conn {
    stream: ConnStream,
    /// The bytes read from the socket that the handler has not read yet.
    buffer: Vec<u8>,
    peer: SocketAddr,
    local: SocketAddr,
    /// The TLS facts, when the connection is TLS.
    info: Option<TlsInfo>,
    mode: TlsMode,
    /// The TLS of the listener, for `start_tls`.
    tls: Option<MailTls>,
    idle: Idle,
    stopping: watch::Receiver<bool>,
    counters: Arc<Counters>,
    /// The handshake places and the handshake limit of the listener, for `start_tls`.
    handshakes: Arc<Handshakes>,
    _permit: ConnPermit,
}

impl Conn {
    pub(crate) fn plain(parts: Parts) -> Conn {
        Conn {
            stream: ConnStream::Plain(parts.stream),
            buffer: Vec::new(),
            peer: parts.peer,
            local: parts.local,
            // A connection whose TLS a front ended (or started with STARTTLS) is TLS for the handler: no STARTTLS, and
            // the name of the front.
            info: parts.front_tls.map(|front| TlsInfo::in_front(front.server_name, front.started)),
            mode: parts.mode,
            tls: parts.tls,
            idle: Idle::default(),
            stopping: parts.stopping,
            counters: parts.counters,
            handshakes: parts.handshakes,
            _permit: parts.permit,
        }
    }

    /// The TLS handshake of a plain connection with `tls`, in the handshake `place` that the caller took. The place
    /// comes back when the handshake ends. The read buffer and a timer of the idle limit do not go to the TLS
    /// connection; the idle limit does.
    pub(crate) async fn upgrade(self, tls: &MailTls, place: OwnedSemaphorePermit) -> Result<Conn, ListenError> {
        let Conn { stream, peer, local, info, mode, tls: listener_tls, idle, stopping, counters, handshakes, _permit, .. } = self;
        let (ConnStream::Plain(plain), None) = (stream, info) else { return Err(ListenError::AlreadyTls) };
        let secure = handshakes.handshake(tls, plain, peer, &counters).await;
        drop(place);
        let secure = secure.ok_or(ListenError::Handshake)?;
        let info = TlsInfo::of(secure.get_ref().1);
        Ok(Conn {
            stream: ConnStream::Tls(Box::new(secure)),
            buffer: Vec::new(),
            peer,
            local,
            info: Some(info),
            mode,
            tls: listener_tls,
            idle: Idle { limit: idle.limit, close: idle.close, ..Idle::default() },
            stopping,
            counters,
            handshakes,
            _permit,
        })
    }

    /// The address of the client.
    #[must_use]
    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    /// The address of the server end.
    #[must_use]
    pub fn local(&self) -> SocketAddr {
        self.local
    }

    /// The TLS facts of the connection; `None` for a plain connection.
    ///
    /// When `started_in_front` is true, the front ran STARTTLS for this connection (plan 9-3, ruling 33): it sent the
    /// greeting and answered the commands before STARTTLS. The handler then sends no greeting (RFC 3207: the client
    /// sends `EHLO` again, and the server sends no new greeting), offers no STARTTLS ([`Conn::can_start_tls`] is false),
    /// and treats the session as TLS. A handler that greets anyway breaks the client.
    #[must_use]
    pub fn tls(&self) -> Option<&TlsInfo> {
        self.info.as_ref()
    }

    /// True when the handler may offer STARTTLS: a plain connection of a `StartTls` listener that has a TLS
    /// configuration (ruling 6). False for each connection with TLS facts, also TLS that a front ended or started.
    #[must_use]
    pub fn can_start_tls(&self) -> bool {
        self.mode == TlsMode::StartTls && self.tls.is_some() && self.info.is_none()
    }

    /// Starts TLS on the connection and gives the TLS connection (rulings 5, 6 and 7).
    ///
    /// The handler gives `reply`, the protocol's answer to the STARTTLS command (for example `b"220 go\r\n"`), and does
    /// not write it itself. The layer drops each byte that the client sent before the reply: the bytes in the read
    /// buffer of the connection and the bytes that the socket has ready (CVE-2011-0411). It counts them in
    /// `dropped_before_tls`. Then it writes and flushes `reply`. A byte that the client sends after it reads the reply
    /// (its ClientHello) is never dropped. A handler that reads with its own buffer must drop that buffer itself. Then
    /// the layer waits for a handshake place and runs the handshake with the handshake limit.
    ///
    /// # Errors
    /// `NotStartTls` when the listener is not a `StartTls` listener (an `Implicit` connection too), `AlreadyTls` on a
    /// connection after STARTTLS, `NoTls` when the listener has no TLS configuration: each of the three writes nothing.
    /// `Handshake` when the handshake fails or takes too long, and when the write and flush of `reply` and the wait for
    /// a handshake place together take longer than the handshake limit. `Io` for an error of the socket. After an error
    /// the connection is closed.
    pub async fn start_tls(mut self, reply: &[u8]) -> Result<Conn, ListenError> {
        if self.mode != TlsMode::StartTls {
            return Err(ListenError::NotStartTls);
        }
        let (ConnStream::Plain(plain), None) = (&mut self.stream, &self.info) else { return Err(ListenError::AlreadyTls) };
        let Some(tls) = self.tls.clone() else { return Err(ListenError::NoTls) };
        let ready = drop_ready(plain.as_mut()).await.map_err(|error| ListenError::Io(error.kind()))?;
        let dropped = self.buffer.len() + ready;
        self.buffer.clear();
        if dropped > 0 {
            Counters::add_many(&self.counters.dropped_before_tls, dropped);
            tracing::debug!(event = "listen_dropped_before_tls", peer = %self.peer, bytes = dropped, "the bytes before a STARTTLS handshake were dropped");
        }
        // One limit for the reply and the wait for a place: a client that does not read the reply, or a flood that takes
        // each place, cannot hold the connection open with no limit. The handshake then has its own limit.
        // `tokio::time::timeout` does not overflow on a very large limit (`Duration::MAX`), as `Instant + limit` would.
        let limit = self.handshakes.limit();
        let mut reason = "reply_timeout";
        let ready = tokio::time::timeout(limit, async {
            // The drop comes before the reply: a client sends its ClientHello only after it reads the reply.
            self.write_all(reply).await.map_err(|error| ListenError::Io(error.kind()))?;
            self.flush().await.map_err(|error| ListenError::Io(error.kind()))?;
            reason = "place_timeout";
            // A cancelled wait takes no place: the place stays free for the next connection.
            self.handshakes.place().await.ok_or(ListenError::Handshake)
        })
        .await;
        let place = match ready {
            Ok(place) => place?,
            Err(_) => return Err(self.handshake_timeout(reason)),
        };
        self.upgrade(&tls, place).await
    }

    /// The end of a STARTTLS whose reply or wait for a place passed the handshake limit: it counts in
    /// `closed_handshake` and writes one `debug` line with no byte of the client, then the connection closes.
    fn handshake_timeout(self, reason: &'static str) -> ListenError {
        Counters::add(&self.counters.closed_handshake);
        tracing::debug!(event = "listen_handshake_failed", peer = %self.peer, reason, "a TLS handshake failed");
        drop(self);
        ListenError::Handshake
    }

    /// Waits until the socket has bytes that the connection has not read (feature `test-support`): a test knows then
    /// that the bytes are in the socket and not in the buffer of the connection.
    ///
    /// # Errors
    /// `Io` for an error of the socket; `Socket` for a stream that is not TCP.
    #[cfg(feature = "test-support")]
    pub async fn wait_socket_bytes(&self) -> Result<(), ListenError> {
        let stream = match &self.stream {
            ConnStream::Plain(stream) => crate::accept::tcp_of(stream.as_ref()),
            ConnStream::Tls(stream) => crate::accept::tcp_of(stream.get_ref().0.as_ref()),
        };
        let Some(stream) = stream else { return Err(ListenError::Socket) };
        stream.peek(&mut [0_u8; 1]).await.map(drop).map_err(|error| ListenError::Io(error.kind()))
    }

    /// Sets the idle limit of each later read: a read that waits longer than `limit` writes `close`, closes the
    /// connection and gives `ListenError::Idle` (ruling 4).
    pub fn read_idle(&mut self, limit: Duration, close: &'static [u8]) {
        self.idle.limit = Some(limit);
        self.idle.close = close;
        self.idle.timer = None;
    }

    /// The next line, with its `\n`, of at most `max` bytes. `None` when the client closed the connection between two
    /// lines.
    ///
    /// # Errors
    /// `LineTooLong` when `max` bytes hold no `\n` (the bytes stay in the buffer: close the connection), `Closed` when
    /// the client closed the connection in a line, `Idle` past the idle limit, `Io` for an error of the socket.
    pub async fn read_line(&mut self, max: usize) -> Result<Option<Vec<u8>>, ListenError> {
        // Each line gets the full idle limit: a read that the caller cancelled (`select!`, its own timeout) leaves its
        // timer, which must not shorten this read.
        if self.idle.closing.is_none() {
            self.idle.timer = None;
        }
        loop {
            let window = &self.buffer[..self.buffer.len().min(max)];
            if let Some(end) = window.iter().position(|byte| *byte == b'\n') {
                return Ok(Some(self.buffer.drain(..=end).collect()));
            }
            if self.buffer.len() >= max {
                return Err(ListenError::LineTooLong);
            }
            let read = std::future::poll_fn(|context| self.poll_fill(context)).await?;
            if read == 0 {
                return if self.buffer.is_empty() { Ok(None) } else { Err(ListenError::Closed) };
            }
        }
    }

    /// A watch that turns true when the listener stops: the handler ends its work and closes the connection.
    #[must_use]
    pub fn stopping(&self) -> watch::Receiver<bool> {
        self.stopping.clone()
    }

    /// Reads more bytes into the buffer, with the idle limit. `Ok(0)` at the end of the stream.
    fn poll_fill(&mut self, context: &mut Context<'_>) -> Poll<Result<usize, ListenError>> {
        if self.idle.closed {
            return Poll::Ready(Err(ListenError::Idle));
        }
        if self.idle.closing.is_some() {
            return self.poll_close_idle(context);
        }
        let mut chunk = [0_u8; CHUNK];
        let mut read = ReadBuf::new(&mut chunk);
        match self.stream.poll_read(context, &mut read) {
            Poll::Ready(result) => {
                self.idle.timer = None;
                result.map_err(|error| ListenError::Io(error.kind()))?;
                self.buffer.extend_from_slice(read.filled());
                Poll::Ready(Ok(read.filled().len()))
            }
            Poll::Pending => {
                let Some(limit) = self.idle.limit else { return Poll::Pending };
                let timer = self.idle.timer.get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
                ready!(timer.as_mut().poll(context));
                self.idle.timer = None;
                self.idle.closing = Some(0);
                Counters::add(&self.counters.closed_idle);
                tracing::debug!(event = "listen_conn_idle", peer = %self.peer, "a connection was idle too long");
                self.poll_close_idle(context)
            }
        }
    }

    /// Writes the close text and closes the stream. The write and the close have the idle limit too: a client that does
    /// not read cannot hold the connection open.
    fn poll_close_idle(&mut self, context: &mut Context<'_>) -> Poll<Result<usize, ListenError>> {
        let limit = self.idle.limit.unwrap_or_default();
        let done = loop {
            let written = self.idle.closing.unwrap_or(0);
            let step = if written < self.idle.close.len() {
                self.stream.poll_write(context, &self.idle.close[written..]).map_ok(Some)
            } else {
                self.stream.poll_shutdown(context).map_ok(|()| None)
            };
            match step {
                Poll::Ready(Ok(Some(count))) if count > 0 => self.idle.closing = Some(written + count),
                // Done, or the socket failed or wrote nothing: the connection is closed either way.
                Poll::Ready(_) => break true,
                Poll::Pending => {
                    let timer = self.idle.timer.get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
                    break timer.as_mut().poll(context).is_ready();
                }
            }
        };
        if !done {
            return Poll::Pending;
        }
        self.idle.timer = None;
        self.idle.closing = None;
        self.idle.closed = true;
        Poll::Ready(Err(ListenError::Idle))
    }
}

/// The `io::Error` of a `ListenError` of a read.
fn io_error(error: ListenError) -> io::Error {
    let kind = match error {
        ListenError::Io(kind) => kind,
        ListenError::Idle => io::ErrorKind::TimedOut,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}

/// A raw read has the idle limit too. `AsyncRead` has no start of a read: a raw read that the caller cancels and calls
/// again keeps the timer of the first call. A read that ended gives the next read a full limit.
impl AsyncRead for Conn {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.buffer.is_empty() {
            match ready!(this.poll_fill(context)) {
                Ok(0) => return Poll::Ready(Ok(())),
                Ok(_) => {}
                Err(error) => return Poll::Ready(Err(io_error(error))),
            }
        }
        let count = buf.remaining().min(this.buffer.len());
        buf.put_slice(&this.buffer[..count]);
        this.buffer.drain(..count);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Conn {
    fn poll_write(self: Pin<&mut Self>, context: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.get_mut().stream.poll_write(context, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().stream.poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().stream.poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use ferrobase_tls::conn_cap::ConnCap;
    use tokio::io::AsyncWriteExt;

    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(3600);

    /// A connection over a loopback pair; the client end stays with the test and sends nothing.
    fn pair() -> (Conn, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, peer) = listener.accept().unwrap();
        server.set_nonblocking(true).unwrap();
        let stream = tokio::net::TcpStream::from_std(server).unwrap();
        let local = stream.local_addr().unwrap();
        let permit = ConnCap::new(1, 1).admit(peer).unwrap();
        let parts = Parts {
            stream: Box::new(stream),
            peer,
            local,
            front_tls: None,
            mode: TlsMode::Plain,
            tls: None,
            stopping: watch::channel(false).1,
            counters: Arc::new(Counters::default()),
            handshakes: Arc::new(Handshakes::new(1, HOUR)),
            permit,
        };
        (Conn::plain(parts), client)
    }

    /// One poll of `future`.
    async fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
        std::future::poll_fn(|context| Poll::Ready(future.as_mut().poll(context))).await
    }

    /// The clock is paused and moves only by `advance`: the test waits for no real time.
    #[tokio::test(start_paused = true)]
    async fn a_cancelled_read_does_not_shorten_the_next_read() {
        let (mut conn, _client) = pair();
        // The write waits until the socket is writable, so the close text later needs no turn of the IO driver.
        conn.write_all(b"ready\r\n").await.unwrap();
        conn.read_idle(HOUR, b"421 idle\r\n");
        {
            let cancelled = pin!(conn.read_line(64));
            assert!(poll_once(cancelled).await.is_pending());
        }
        tokio::time::advance(59 * MINUTE).await;
        let mut read = pin!(conn.read_line(64));
        assert!(poll_once(read.as_mut()).await.is_pending());
        // Past the end of the cancelled read's hour, inside the hour of this read.
        tokio::time::advance(2 * MINUTE).await;
        assert!(poll_once(read.as_mut()).await.is_pending(), "the timer of the cancelled read closed the next read");
        // The twin: past the hour of this read, the limit closes it.
        tokio::time::advance(HOUR).await;
        assert_eq!(poll_once(read.as_mut()).await, Poll::Ready(Err(ListenError::Idle)));
    }
}
