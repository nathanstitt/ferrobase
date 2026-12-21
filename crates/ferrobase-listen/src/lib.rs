//! The listen layer of the package protocols (spec 8.1, rulings 3-9 of plan mail-1a): the sockets of one listener name,
//! the caps of open connections, the throttle of new connections, the idle limit of a read, and the stop.
//!
//! The order of the checks of one accepted connection is: the caps (`ConnCap`), then the throttle (ruling 9). A
//! connection that a check refuses is closed with no byte, with one `debug` line that tells the reason. No log line
//! holds a byte of a connection; a peer address is in `debug` lines only.
//!
//! TLS (rulings 5-7): a listener has `pending_handshakes` handshake places for all its sockets. An `Implicit` listener
//! takes a place before each accept, and its handler gets only a connection whose handshake passed. A STARTTLS
//! handshake ([`Conn::start_tls`]) drops the bytes that the client sent before the reply of the handler, writes the
//! reply, then waits for a place. Each
//! handshake has the limit `handshake`; a handshake that fails or takes too long counts in `closed_handshake` and writes
//! one `debug` line with no text of the client.
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::Duration;

mod accept;
mod conn;
mod counts;
pub mod framed;
mod framer;
mod listener;
mod tls;

pub use accept::{Accept, Accepted, Accepting, ChannelAccept, FrontTls, Stream};
pub use conn::Conn;
pub use counts::ListenerCounts;
pub use ferrobase_tls::mail::{MailTls, TlsInfo};
pub use framer::{FrameEvent, FrameLimits, Framer, NextFrame};
pub use listener::Listener;

/// How a listener uses TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsMode {
    /// Each connection starts with a TLS handshake.
    Implicit,
    /// A connection starts plain; the handler can start TLS on it ([`Conn::start_tls`]).
    StartTls,
    /// No TLS.
    Plain,
}

/// The limits of one listener.
#[derive(Debug, Clone, Copy)]
pub struct ListenLimits {
    /// The open connections of the listener, on all its sockets.
    pub max_open: usize,
    /// The open connections of one peer address (an IPv4 address, or the /64 of an IPv6 address).
    pub max_per_peer: usize,
    /// The TLS handshakes that can run at one time (the handshake places).
    pub pending_handshakes: usize,
    /// The longest time of one TLS handshake.
    pub handshake: Duration,
    /// The time that the handlers get to end at a stop by the stop watch of the owner (spec 8.1), before the layer
    /// aborts them.
    pub grace: Duration,
}

/// The grace time of a stop (spec 8.1).
pub const DEFAULT_GRACE: Duration = Duration::from_secs(5);

impl ListenLimits {
    /// The limits of a mail listener (spec 25.4, ruling 8). A package that reads its own settings gives its own values.
    #[must_use]
    pub fn mail() -> ListenLimits {
        ListenLimits { max_open: 1024, max_per_peer: 32, pending_handshakes: 256, handshake: Duration::from_secs(10), grace: DEFAULT_GRACE }
    }
}

/// The throttle of new connections (ruling 9). The listener calls it after the caps, for each connection that the caps
/// admit.
pub trait ConnThrottle: Send + Sync + 'static {
    /// True when a new connection from `peer` may go on.
    fn admit(&self, peer: SocketAddr) -> bool;
}

/// The protocol of a listener. It gets each connection that the checks admit, on its own task.
pub trait Handler: Send + Sync + 'static {
    /// Serves one connection. The connection closes when the returned future ends and drops it.
    fn serve(&self, conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
}

/// An error of the listen layer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ListenError {
    /// `start_tls` on a connection of a listener that is not a `StartTls` listener.
    #[error("the listener is not a STARTTLS listener")]
    NotStartTls,
    /// `start_tls` on a connection that is TLS already.
    #[error("the connection is TLS already")]
    AlreadyTls,
    /// The listener has no TLS configuration.
    #[error("the listener has no TLS")]
    NoTls,
    /// The TLS handshake failed or took too long.
    #[error("the TLS handshake failed")]
    Handshake,
    /// A read waited longer than the idle limit; the layer wrote the close text and closed the connection.
    #[error("the connection was idle too long")]
    Idle,
    /// A line is longer than its limit.
    #[error("the line is too long")]
    LineTooLong,
    /// The peer closed the connection in a line.
    #[error("the connection closed in a line")]
    Closed,
    /// An error of the socket.
    #[error("a socket error: {0:?}")]
    Io(std::io::ErrorKind),
    /// A listening socket cannot be used (no runtime, or the socket cannot be made non-blocking).
    #[error("the listening socket cannot be used")]
    Socket,
    /// The caller runs outside a Tokio runtime: a listener and its tasks need one.
    #[error("there is no Tokio runtime to run the listener")]
    NoRuntime,
}
