//! HTTP/1.1 only on the sockets of a server (part 1e-7, ruling 2). The workspace turns on `hyper/http2` for the push
//! client, and axum's connection builder then sniffs the preface of HTTP/2 and serves it. The limits of the server (the
//! head limit, the answers `408`, the drain of an unread body) are designs of HTTP/1, so a socket whose first bytes are
//! the preface of HTTP/2 is cut here, before hyper reads them.
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::serve::Listener;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The request line of the preface of HTTP/2 (RFC 9113, section 3.4).
const PREFACE_LINE: &[u8] = b"PRI * HTTP/2.0";

/// Looks at the first bytes of a connection. They are not changed: the check only tells when they are the preface.
#[derive(Default)]
pub(crate) struct PrefaceCheck {
    seen: Vec<u8>,
    clear: bool,
}

impl PrefaceCheck {
    /// Feeds the bytes that were read.
    ///
    /// # Errors
    /// `InvalidData` when the connection starts with the request line of the preface of HTTP/2.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.clear {
            return Ok(());
        }
        let room = PREFACE_LINE.len() - self.seen.len();
        self.seen.extend_from_slice(&bytes[..bytes.len().min(room)]);
        if !PREFACE_LINE.starts_with(&self.seen) {
            self.clear = true;
            self.seen = Vec::new();
            return Ok(());
        }
        if self.seen.len() == PREFACE_LINE.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "HTTP/2 is not served: this server speaks HTTP/1.1"));
        }
        Ok(())
    }
}

/// A socket that is cut when its first bytes are the preface of HTTP/2.
pub struct Http1Io<T> {
    inner: T,
    check: PrefaceCheck,
}

impl<T> Http1Io<T> {
    /// The socket `inner` with the check.
    pub fn new(inner: T) -> Http1Io<T> {
        Http1Io { inner, check: PrefaceCheck::default() }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Http1Io<T> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let before = buf.filled().len();
        let read = Pin::new(&mut this.inner).poll_read(context, buf);
        if let Poll::Ready(Ok(())) = read {
            this.check.feed(&buf.filled()[before..])?;
        }
        read
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Http1Io<T> {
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

/// A listener whose sockets are [`Http1Io`].
pub struct Http1Listener<L> {
    inner: L,
}

impl<L> Http1Listener<L> {
    /// The listener `inner` with the check on each socket.
    pub fn new(inner: L) -> Http1Listener<L> {
        Http1Listener { inner }
    }
}

impl<L: Listener> Listener for Http1Listener<L> {
    type Io = Http1Io<L::Io>;
    type Addr = L::Addr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, addr) = self.inner.accept().await;
        (Http1Io::new(io), addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}
