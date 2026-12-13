//! A time limit for the head of the first request of a connection (slow-loris): a client that sends no complete head
//! in the limit is cut. hyper's own `header_read_timeout` is not reachable through `axum::serve`, so the limit is in the
//! socket that the listener gives.
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener, ListenerExt, TapIo};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Sleep;

/// The limit of the first head on a connection of the server.
pub const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

/// The end of a head: an empty line.
const HEAD_END: &[u8] = b"\r\n\r\n";

enum State {
    /// No complete head yet: the limit runs, and `tail` holds the last bytes that were read (a `\r\n\r\n` can cross two reads).
    Waiting { limit: Pin<Box<Sleep>>, tail: Vec<u8> },
    /// The first head came: later requests of a connection are not limited here.
    Done,
}

/// A socket whose first head must be complete in a time limit; after it the socket is passed through.
pub struct HeadTimeoutIo<T> {
    inner: T,
    state: State,
}

impl<T> HeadTimeoutIo<T> {
    /// A socket with the limit `limit` from now. It must be made in the tokio runtime.
    pub fn new(inner: T, limit: Duration) -> HeadTimeoutIo<T> {
        HeadTimeoutIo { inner, state: State::Waiting { limit: Box::pin(tokio::time::sleep(limit)), tail: Vec::new() } }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for HeadTimeoutIo<T> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let before = buf.filled().len();
        let read = Pin::new(&mut this.inner).poll_read(context, buf);
        let State::Waiting { limit, tail } = &mut this.state else { return read };
        match read {
            Poll::Ready(Ok(())) => {
                let mut window = std::mem::take(tail);
                window.extend_from_slice(&buf.filled()[before..]);
                if window.windows(HEAD_END.len()).any(|part| part == HEAD_END) {
                    this.state = State::Done;
                } else {
                    let keep = window.len().saturating_sub(HEAD_END.len() - 1);
                    *tail = window.split_off(keep);
                }
                Poll::Ready(Ok(()))
            }
            Poll::Pending => match limit.as_mut().poll(context) {
                Poll::Ready(()) => {
                    Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "the head of the request did not come in time")))
                }
                Poll::Pending => Poll::Pending,
            },
            other => other,
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for HeadTimeoutIo<T> {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(context, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}

/// The address of the peer of a connection (`ConnectInfo<Peer>`): the throttle of routes reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer(pub SocketAddr);

/// The listener of the server: `TCP_NODELAY` on each socket, and the limit of the first head.
pub struct HeadTimeoutListener {
    inner: TapIo<TcpListener, fn(&mut TcpStream)>,
    limit: Duration,
}

impl HeadTimeoutListener {
    /// The listener over `inner`, with the limit `limit`.
    pub fn new(inner: TapIo<TcpListener, fn(&mut TcpStream)>, limit: Duration) -> HeadTimeoutListener {
        HeadTimeoutListener { inner, limit }
    }
}

impl Listener for HeadTimeoutListener {
    type Io = HeadTimeoutIo<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, addr) = self.inner.accept().await;
        (HeadTimeoutIo::new(io, self.limit), addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

impl Connected<IncomingStream<'_, HeadTimeoutListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, HeadTimeoutListener>) -> Peer {
        Peer(*stream.remote_addr())
    }
}

/// `tap_io` for the socket option of the listener.
pub(crate) fn nodelay(tcp: TcpListener) -> TapIo<TcpListener, fn(&mut TcpStream)> {
    fn no_delay(socket: &mut TcpStream) {
        if let Err(error) = socket.set_nodelay(true) {
            tracing::warn!(%error, "cannot set TCP_NODELAY on an accepted socket: its frames can wait for an acknowledgement");
        }
    }
    tcp.tap_io(no_delay as fn(&mut TcpStream))
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::HeadTimeoutIo;

    const LIMIT: Duration = Duration::from_secs(30);

    /// The clock of these tests is the paused clock of tokio: it moves when each task waits, so no test waits for real time.
    #[tokio::test(start_paused = true)]
    async fn a_partial_head_is_cut_at_the_limit() {
        let (mut client, server) = tokio::io::duplex(1024);
        let mut io = HeadTimeoutIo::new(server, LIMIT);
        client.write_all(b"GET / HT").await.unwrap();
        let mut buf = [0_u8; 64];
        assert_eq!(io.read(&mut buf).await.unwrap(), 8);
        let error = io.read(&mut buf).await.expect_err("the head never ends: the limit cuts the read");
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_sends_nothing_is_cut_at_the_limit() {
        let (_client, server) = tokio::io::duplex(1024);
        let mut io = HeadTimeoutIo::new(server, LIMIT);
        let error = io.read(&mut [0_u8; 8]).await.expect_err("no byte: the limit cuts the read");
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }

    /// The end of the head can cross two reads; after the head the connection has no limit here (a body, a later request,
    /// a socket that is upgraded).
    #[tokio::test(start_paused = true)]
    async fn a_complete_head_ends_the_limit_also_when_its_end_crosses_two_reads() {
        let (mut client, server) = tokio::io::duplex(1024);
        let mut io = HeadTimeoutIo::new(server, LIMIT);
        let mut buf = [0_u8; 64];
        let first = b"GET / HTTP/1.1\r\nHost: x\r\n\r";
        client.write_all(first).await.unwrap();
        io.read_exact(&mut buf[..first.len()]).await.unwrap();
        client.write_all(b"\n").await.unwrap();
        io.read_exact(&mut buf[..1]).await.unwrap();
        let idle = tokio::time::timeout(LIMIT * 2, io.read(&mut buf)).await;
        assert!(idle.is_err(), "no limit after the head: the read stays pending, it does not fail: {idle:?}");
    }
}
