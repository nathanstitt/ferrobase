//! The source of connections of a listener.
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;

use tokio::net::TcpStream;

/// The future of one accept.
type Accepted<'a> = Pin<Box<dyn Future<Output = io::Result<(TcpStream, SocketAddr)>> + Send + 'a>>;

/// The source of connections: a TCP listener today; a shard front later.
pub trait Accept: Send + 'static {
    /// The next connection and its peer address.
    fn accept(&mut self) -> Accepted<'_>;

    /// The local address of the source.
    ///
    /// # Errors
    /// The address of the socket cannot be read.
    fn local_addr(&self) -> io::Result<SocketAddr>;
}

impl Accept for tokio::net::TcpListener {
    fn accept(&mut self) -> Accepted<'_> {
        Box::pin(tokio::net::TcpListener::accept(self))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        tokio::net::TcpListener::local_addr(self)
    }
}
