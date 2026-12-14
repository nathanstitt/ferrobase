//! A time limit for the head of the first request of a connection (slow-loris): a client that sends no complete head
//! in the limit is cut. hyper's own `header_read_timeout` is not reachable through `axum::serve`, so the limit is in the
//! socket that the listener gives.
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::serve::{Listener, ListenerExt, TapIo};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Sleep;

use crate::http1_only::PrefaceCheck;

/// The limit of the first head on a connection of the server.
pub const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

/// The end of a head: an empty line.
const HEAD_END: &[u8] = b"\r\n\r\n";

enum State {
    /// No complete head yet: the limit runs, and `tail` holds the last bytes that were read (a `\r\n\r\n` can cross two reads).
    Waiting { limit: Pin<Box<Sleep>>, tail: Vec<u8>, started: bool },
    /// The first head came: later requests of a connection are not limited here.
    Done,
}

/// A socket whose first head must be complete in a time limit; after it the socket is passed through.
pub struct HeadTimeoutIo<T> {
    inner: T,
    state: State,
    /// The server speaks HTTP/1.1 only (part 1e-7, ruling 2): the preface of HTTP/2 cuts the socket.
    preface: PrefaceCheck,
}

impl<T> HeadTimeoutIo<T> {
    /// A socket with the limit `limit` from now. It must be made in the tokio runtime.
    pub fn new(inner: T, limit: Duration) -> HeadTimeoutIo<T> {
        HeadTimeoutIo {
            inner,
            state: State::Waiting { limit: Box::pin(tokio::time::sleep(limit)), tail: Vec::new(), started: false },
            preface: PrefaceCheck::default(),
        }
    }
}

/// True when `window` has the empty line that ends a head: `\r\n\r\n`, or a bare `\n\n` (hyper accepts it).
fn ends_head(window: &[u8]) -> bool {
    window.windows(2).any(|part| part == b"\n\n") || window.windows(3).any(|part| part == b"\n\r\n")
}

impl<T: AsyncRead + Unpin> AsyncRead for HeadTimeoutIo<T> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let before = buf.filled().len();
        let read = Pin::new(&mut this.inner).poll_read(context, buf);
        if let Poll::Ready(Ok(())) = read {
            this.preface.feed(&buf.filled()[before..])?;
        }
        let State::Waiting { limit, tail, started } = &mut this.state else { return read };
        match read {
            Poll::Ready(Ok(())) => {
                let mut window = std::mem::take(tail);
                window.extend_from_slice(&buf.filled()[before..]);
                // Empty lines before the request line are allowed and are no head: the window starts at the first other byte.
                if !*started {
                    let start = window.iter().position(|byte| !matches!(byte, b'\r' | b'\n')).unwrap_or(window.len());
                    window.drain(..start);
                    *started = !window.is_empty();
                }
                if ends_head(&window) {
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

/// `tap_io` for the socket option of the listener.
pub(crate) fn nodelay(tcp: TcpListener) -> TapIo<TcpListener, fn(&mut TcpStream)> {
    fn no_delay(socket: &mut TcpStream) {
        if let Err(error) = socket.set_nodelay(true) {
            tracing::warn!(%error, "cannot set TCP_NODELAY on an accepted socket: its frames can wait for an acknowledgement");
        }
    }
    tcp.tap_io(no_delay as fn(&mut TcpStream))
}

/// A listener over in-memory connections, each with the limit of the first head (feature `test-support`). A test that
/// runs on tokio's paused clock must use it, not a socket: the paused clock moves when every task waits, and a task that
/// waits for the kernel to deliver a socket's bytes looks the same, so the clock can pass the limit before the server has
/// read the bytes. An in-memory connection has no kernel step: its wake-ups are tasks of the test.
#[cfg(feature = "test-support")]
pub mod memory {
    use std::io;
    use std::net::SocketAddr;

    use axum::serve::Listener;
    use tokio::io::DuplexStream;
    use tokio::sync::mpsc;

    use super::{HEAD_TIMEOUT, HeadTimeoutIo};

    /// Makes the client ends of the connections of a [`MemoryListener`].
    #[derive(Clone)]
    pub struct MemoryConnector {
        sender: mpsc::UnboundedSender<HeadTimeoutIo<DuplexStream>>,
    }

    impl MemoryConnector {
        /// A new connection: the client end is returned, the server end goes to the listener.
        #[must_use]
        pub fn connect(&self) -> DuplexStream {
            let (client, server) = tokio::io::duplex(64 * 1024);
            // A listener that was dropped has nothing to serve: the client end then reads the end of the stream.
            let _ = self.sender.send(HeadTimeoutIo::new(server, HEAD_TIMEOUT));
            client
        }
    }

    /// The listener of the in-memory connections.
    pub struct MemoryListener {
        connections: mpsc::UnboundedReceiver<HeadTimeoutIo<DuplexStream>>,
    }

    /// A listener with the connector that feeds it.
    #[must_use]
    pub fn listener() -> (MemoryConnector, MemoryListener) {
        let (sender, connections) = mpsc::unbounded_channel();
        (MemoryConnector { sender }, MemoryListener { connections })
    }

    impl Listener for MemoryListener {
        type Io = HeadTimeoutIo<DuplexStream>;
        type Addr = SocketAddr;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            match self.connections.recv().await {
                Some(io) => (io, SocketAddr::from(([127, 0, 0, 1], 0))),
                None => std::future::pending().await,
            }
        }

        fn local_addr(&self) -> io::Result<Self::Addr> {
            Ok(SocketAddr::from(([127, 0, 0, 1], 0)))
        }
    }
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
        assert_cut(&mut io).await;
    }

    /// The read must fail with `TimedOut` by the limit. The guard is longer than the limit, so a limit that is gone fails
    /// this assertion; without it the paused clock would wait for ever.
    async fn assert_cut(io: &mut HeadTimeoutIo<tokio::io::DuplexStream>) {
        let read = tokio::time::timeout(LIMIT * 2, io.read(&mut [0_u8; 8])).await;
        let error = read.expect("the limit cut the read before the guard").expect_err("the head never ends: the read fails");
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_sends_nothing_is_cut_at_the_limit() {
        let (_client, server) = tokio::io::duplex(1024);
        let mut io = HeadTimeoutIo::new(server, LIMIT);
        assert_cut(&mut io).await;
    }

    /// Leading empty lines are allowed before a request line, so they do not end the limit.
    #[tokio::test(start_paused = true)]
    async fn leading_empty_lines_do_not_end_the_limit() {
        for lead in [&b"\r\n\r\n"[..], b"\n\n", b"\r\n\r\n\r\n\r\n"] {
            let (mut client, server) = tokio::io::duplex(1024);
            let mut io = HeadTimeoutIo::new(server, LIMIT);
            client.write_all(lead).await.unwrap();
            client.write_all(b"GET / HT").await.unwrap();
            let mut buf = [0_u8; 64];
            let mut got = 0;
            while got < lead.len() + 8 {
                got += io.read(&mut buf).await.unwrap();
            }
            assert_cut(&mut io).await;
        }
    }

    /// A head that ends with a bare line feed (`\n\n`) is a head too.
    #[tokio::test(start_paused = true)]
    async fn a_head_that_ends_with_bare_line_feeds_ends_the_limit() {
        let (mut client, server) = tokio::io::duplex(1024);
        let mut io = HeadTimeoutIo::new(server, LIMIT);
        let head = b"GET / HTTP/1.1\nHost: x\n\n";
        client.write_all(head).await.unwrap();
        io.read_exact(&mut [0_u8; 24]).await.unwrap();
        let idle = tokio::time::timeout(LIMIT * 2, io.read(&mut [0_u8; 8])).await;
        assert!(idle.is_err(), "no limit after the head: {idle:?}");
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
