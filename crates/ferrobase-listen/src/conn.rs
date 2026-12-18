//! One connection of a listener: its stream, its read buffer, its idle limit and its stop watch.
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use ferrobase_tls::conn_cap::ConnPermit;
use ferrobase_tls::mail::{MailTls, TlsInfo};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::Sleep;

use crate::counts::Counters;
use crate::{ListenError, TlsMode};

/// The most bytes of one read from the socket.
const CHUNK: usize = 4096;

/// The stream of a connection. The TLS stream is added with the TLS paths (Task 5).
enum Stream {
    Plain(TcpStream),
}

impl Stream {
    fn poll_read(&mut self, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self {
            Stream::Plain(stream) => Pin::new(stream).poll_read(context, buf),
        }
    }

    fn poll_write(&mut self, context: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match self {
            Stream::Plain(stream) => Pin::new(stream).poll_write(context, buf),
        }
    }

    fn poll_flush(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self {
            Stream::Plain(stream) => Pin::new(stream).poll_flush(context),
        }
    }

    fn poll_shutdown(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self {
            Stream::Plain(stream) => Pin::new(stream).poll_shutdown(context),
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
    pub(crate) stream: TcpStream,
    pub(crate) peer: SocketAddr,
    pub(crate) local: SocketAddr,
    pub(crate) mode: TlsMode,
    pub(crate) tls: Option<MailTls>,
    pub(crate) stopping: watch::Receiver<bool>,
    pub(crate) counters: Arc<Counters>,
    pub(crate) permit: ConnPermit,
}

/// One connection that a listener admitted. It holds its place of the caps until it drops.
pub struct Conn {
    stream: Stream,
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
    _permit: ConnPermit,
}

impl Conn {
    pub(crate) fn plain(parts: Parts) -> Conn {
        Conn {
            stream: Stream::Plain(parts.stream),
            buffer: Vec::new(),
            peer: parts.peer,
            local: parts.local,
            info: None,
            mode: parts.mode,
            tls: parts.tls,
            idle: Idle::default(),
            stopping: parts.stopping,
            counters: parts.counters,
            _permit: parts.permit,
        }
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
    #[must_use]
    pub fn tls(&self) -> Option<&TlsInfo> {
        self.info.as_ref()
    }

    /// True when the handler may offer STARTTLS: a plain connection of a `StartTls` listener that has a TLS
    /// configuration (ruling 6).
    #[must_use]
    pub fn can_start_tls(&self) -> bool {
        self.mode == TlsMode::StartTls && self.tls.is_some() && self.info.is_none()
    }

    /// Starts TLS on the connection and gives the TLS connection (ruling 6).
    ///
    /// # Errors
    /// `NotStartTls` when the listener is not a `StartTls` listener, `AlreadyTls` on a TLS connection, `NoTls` when the
    /// listener has no TLS configuration. The handshake itself comes with the TLS paths (Task 5): until then a
    /// connection that could start TLS also gives `NoTls`.
    pub async fn start_tls(self) -> Result<Conn, ListenError> {
        if self.info.is_some() {
            return Err(ListenError::AlreadyTls);
        }
        if self.mode != TlsMode::StartTls {
            return Err(ListenError::NotStartTls);
        }
        Err(ListenError::NoTls)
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
