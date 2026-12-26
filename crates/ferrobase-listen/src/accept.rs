//! The source of connections of a listener: a TCP listener, or a source that gives streams of another kind (the listener
//! socket of a shard, plan 9-1, Task 8).
use std::any::Any;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// The stream of one connection: a TCP stream, a Unix stream, or any other byte stream.
///
/// `Any` lets the layer find a TCP stream in the box (its local address, and the probe of the tests); it adds no
/// condition, because each `'static` type is `Any`. `Sync` keeps a [`crate::Conn`] `Sync`, as it was over a TCP stream:
/// a handler can hold `&Conn` across an await in a task.
pub trait Stream: Any + AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static> Stream for T {}

/// TLS that a front ended before the connection came here (a shard behind its supervisor, plan 9-1, ruling 19).
/// [`crate::Conn::tls`] reports it with `terminated_in_front: true`, and with `started_in_front` equal to `started`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontTls {
    /// The server name that the client sent to the front, if any.
    pub server_name: Option<String>,
    /// True when the front ran STARTTLS for this connection (plan 9-3, ruling 33): the front sent the greeting and
    /// answered the commands before STARTTLS. False for implicit TLS.
    pub started: bool,
}

/// One connection of a source: its stream, the address of the client, and the TLS that a front ended, if any.
pub struct Accepted {
    /// The stream.
    pub stream: Box<dyn Stream>,
    /// The address of the client.
    pub peer: SocketAddr,
    /// The TLS that a front ended; `None` when the stream comes straight from the client.
    pub front_tls: Option<FrontTls>,
}

/// The future of one accept.
pub type Accepting<'a> = Pin<Box<dyn Future<Output = io::Result<Accepted>> + Send + 'a>>;

/// The source of connections: a TCP listener, or a source that gives the streams of a front.
pub trait Accept: Send + 'static {
    /// The next connection.
    fn accept(&mut self) -> Accepting<'_>;

    /// The local address of the source. A connection whose stream is not TCP has this address as its local address.
    ///
    /// # Errors
    /// The address of the socket cannot be read.
    fn local_addr(&self) -> io::Result<SocketAddr>;
}

impl Accept for tokio::net::TcpListener {
    fn accept(&mut self) -> Accepting<'_> {
        Box::pin(async move {
            let (stream, peer) = tokio::net::TcpListener::accept(self).await?;
            if let Err(error) = stream.set_nodelay(true) {
                tracing::debug!(%error, "cannot set TCP_NODELAY on a connection");
            }
            Ok(Accepted { stream: Box::new(stream), peer, front_tls: None })
        })
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        tokio::net::TcpListener::local_addr(self)
    }
}

/// A source whose connections come through a channel: a shard sends each connection of its listener socket to the
/// listener of its org (plan 9-1, ruling 19). When each sender is gone, the accept waits until the stop of the listener
/// ends it.
pub struct ChannelAccept {
    connections: tokio::sync::mpsc::Receiver<Accepted>,
    local: SocketAddr,
}

impl ChannelAccept {
    /// A source with the local address `local`, and the sender of its connections. At most `capacity` connections wait
    /// in the channel.
    #[must_use]
    pub fn channel(local: SocketAddr, capacity: usize) -> (tokio::sync::mpsc::Sender<Accepted>, ChannelAccept) {
        let (sender, connections) = tokio::sync::mpsc::channel(capacity.max(1));
        (sender, ChannelAccept { connections, local })
    }
}

impl Accept for ChannelAccept {
    fn accept(&mut self) -> Accepting<'_> {
        Box::pin(async move {
            match self.connections.recv().await {
                Some(accepted) => Ok(accepted),
                // No sender: no connection comes again, and an error would make the loop of the listener pause and try
                // again for ever.
                None => std::future::pending().await,
            }
        })
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }
}

/// The TCP stream in `stream`, when it is one.
pub(crate) fn tcp_of(stream: &dyn Stream) -> Option<&TcpStream> {
    let any: &dyn Any = stream;
    any.downcast_ref::<TcpStream>()
}
