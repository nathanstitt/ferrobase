//! The TLS handshakes of a listener (rulings 5 and 7): the handshake places, the handshake limit, and the drop of the
//! bytes that a client sent before a STARTTLS handshake.
use std::io;
use std::net::SocketAddr;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_tls::mail::MailTls;
use tokio::net::TcpStream;
#[cfg(feature = "test-support")]
use tokio::sync::watch;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_rustls::server::TlsStream;

use crate::counts::Counters;

/// The most bytes that `start_tls` reads from the socket to drop them. A client that sends more before the handshake
/// is not a STARTTLS client: the rest goes to the handshake, which fails on it. A byte that goes to the TLS layer never
/// reaches the handler as plain text.
const MAX_DROP: usize = 64 * 1024;

/// The handshake places and the handshake limit of one listener (ruling 7): one set for all its sockets and for each
/// STARTTLS of its connections.
pub(crate) struct Handshakes {
    places: Arc<Semaphore>,
    limit: Duration,
    #[cfg(feature = "test-support")]
    probes: Probes,
}

/// What the tests watch (feature `test-support`, ruling 24): no counter of the production build runs for them.
#[cfg(feature = "test-support")]
pub(crate) struct Probes {
    /// The handshakes that started.
    pub(crate) started: watch::Sender<usize>,
    /// The waits for a handshake place that have not ended.
    pub(crate) waiting: watch::Sender<usize>,
}

/// Takes one off the count of waits when a wait ends or is cancelled.
#[cfg(feature = "test-support")]
struct Waiting<'a>(&'a watch::Sender<usize>);

#[cfg(feature = "test-support")]
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count = count.saturating_sub(1));
    }
}

impl Handshakes {
    /// `pending` places (at least one, so a handshake can start) and the limit `limit` of each handshake.
    pub(crate) fn new(pending: usize, limit: Duration) -> Handshakes {
        Handshakes {
            places: Arc::new(Semaphore::new(pending.max(1))),
            limit,
            #[cfg(feature = "test-support")]
            probes: Probes { started: watch::channel(0).0, waiting: watch::channel(0).0 },
        }
    }

    /// The probes of the tests.
    #[cfg(feature = "test-support")]
    pub(crate) fn probes(&self) -> &Probes {
        &self.probes
    }

    /// A handshake place; it waits while each place is taken. `None` only when the places are closed, which they never
    /// are.
    pub(crate) async fn place(&self) -> Option<OwnedSemaphorePermit> {
        #[cfg(feature = "test-support")]
        {
            match self.places.clone().try_acquire_owned() {
                Ok(place) => Some(place),
                Err(tokio::sync::TryAcquireError::Closed) => None,
                Err(tokio::sync::TryAcquireError::NoPermits) => {
                    self.probes.waiting.send_modify(|count| *count += 1);
                    let _waiting = Waiting(&self.probes.waiting);
                    self.places.clone().acquire_owned().await.ok()
                }
            }
        }
        #[cfg(not(feature = "test-support"))]
        {
            self.places.clone().acquire_owned().await.ok()
        }
    }

    /// The TLS handshake of `stream` with the limit. The caller holds a place. A handshake that fails or takes too long
    /// counts in `closed_handshake` and writes one `debug` line with no byte of the client; its stream closes after the
    /// count.
    pub(crate) async fn handshake(
        &self,
        tls: &MailTls,
        stream: TcpStream,
        peer: SocketAddr,
        counters: &Counters,
    ) -> Option<TlsStream<TcpStream>> {
        #[cfg(feature = "test-support")]
        self.probes.started.send_modify(|count| *count += 1);
        // The socket stays open until the count is done, so a client that sees the close also sees the count: after a
        // timeout the pinned future holds the stream until the end of this function, and after an error `failed`
        // holds it.
        let mut handshake = pin!(tokio::time::timeout(self.limit, tls.acceptor().accept(stream).into_fallible()));
        let (reason, failed) = match handshake.as_mut().await {
            Ok(Ok(stream)) => return Some(stream),
            Ok(Err((error, stream))) => (failure(&error), Some(stream)),
            Err(_) => ("timeout", None),
        };
        Counters::add(&counters.closed_handshake);
        // The error text of rustls can name a value that the client sent (a server name); the line holds the reason
        // only.
        tracing::debug!(event = "listen_handshake_failed", %peer, reason, "a TLS handshake failed");
        drop(failed);
        None
    }
}

/// The reason of a failed handshake, with no text of the client.
fn failure(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::UnexpectedEof => "closed",
        io::ErrorKind::InvalidData => "refused",
        _ => "socket",
    }
}

/// Drops the bytes that the socket has ready, at most `MAX_DROP`, with no wait (fact B3), and gives their count.
pub(crate) fn drop_ready(stream: &TcpStream) -> Result<usize, io::Error> {
    let mut chunk = [0_u8; 4096];
    let mut dropped = 0;
    while dropped < MAX_DROP {
        match stream.try_read(&mut chunk) {
            // The end of the stream: the handshake fails on it.
            Ok(0) => break,
            Ok(read) => dropped += read,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(dropped)
}
