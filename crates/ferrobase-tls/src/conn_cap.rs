//! A cap of open connections for a public listener: for the listener, and for each peer address (an IPv4 address, or the
//! /64 of an IPv6 address). A connection over the cap is closed at once, with no byte, and counted.
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use axum::serve::Listener;
use ferrobase_data::{Clock, SystemClock};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The most open connections of the TLS listener.
pub const TLS_MAX_OPEN: usize = 4096;
/// The most open connections of the listener of port 80.
pub const PORT_80_MAX_OPEN: usize = 1024;
/// The most open connections of one peer address, for each public listener. It is below the 256 places of the handshake
/// queue, so one address cannot fill them.
pub const MAX_PER_PEER: usize = 32;

/// The group of a peer: an IPv4 address, or the first 64 bits of an IPv6 address (a host with an IPv6 prefix has the /64
/// to itself, so one address of it is no way round the cap).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Group {
    V4([u8; 4]),
    V6([u8; 8]),
}

fn group_of(peer: SocketAddr) -> Group {
    match peer.ip().to_canonical() {
        IpAddr::V4(address) => Group::V4(address.octets()),
        IpAddr::V6(address) => {
            let octets = address.octets();
            Group::V6([octets[0], octets[1], octets[2], octets[3], octets[4], octets[5], octets[6], octets[7]])
        }
    }
}

/// The time between two `warn` lines of one listener.
const LINE_SPACING_MS: i64 = 60_000;

/// Which cap refused a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapRefusal {
    /// The cap of open connections of the listener.
    Open = 0,
    /// The cap of one peer address.
    Peer = 1,
}

impl CapRefusal {
    fn name(self) -> &'static str {
        match self {
            CapRefusal::Open => "open",
            CapRefusal::Peer => "peer",
        }
    }
}

#[derive(Default)]
struct Counts {
    open: usize,
    groups: HashMap<Group, usize>,
    /// The refusals since the last `warn` line, for each kind.
    pending: [usize; 2],
    last_line_ms: Option<i64>,
}

struct Inner {
    listener: &'static str,
    /// Spaces the `warn` lines.
    clock: Arc<dyn Clock>,
    max_open: usize,
    max_per_peer: usize,
    counts: Mutex<Counts>,
    refused: AtomicUsize,
}

/// The cap of one listener. Cloning gives the same cap.
#[derive(Clone)]
pub struct ConnCap {
    inner: Arc<Inner>,
}

impl ConnCap {
    /// A cap of `max_open` connections, and `max_per_peer` for each peer group. Its log lines name the listener `public`
    /// and read the system clock.
    #[must_use]
    pub fn new(max_open: usize, max_per_peer: usize) -> ConnCap {
        ConnCap::logged("public", Arc::new(SystemClock), max_open, max_per_peer)
    }

    /// As [`ConnCap::new`], with the listener name of the log lines and the clock that spaces them.
    #[must_use]
    pub fn logged(listener: &'static str, clock: Arc<dyn Clock>, max_open: usize, max_per_peer: usize) -> ConnCap {
        ConnCap {
            inner: Arc::new(Inner { listener, clock, max_open, max_per_peer, counts: Mutex::default(), refused: AtomicUsize::new(0) }),
        }
    }

    /// A place for a connection from `peer`, held until the permit drops. `None` (counted) when the listener or the peer
    /// group is at its cap.
    #[must_use]
    pub fn admit(&self, peer: SocketAddr) -> Option<ConnPermit> {
        self.try_admit(peer).ok()
    }

    /// As [`ConnCap::admit`], and a refusal tells which cap refused the connection.
    ///
    /// # Errors
    /// The cap that refused the connection (counted and logged as in [`ConnCap::admit`]).
    pub fn try_admit(&self, peer: SocketAddr) -> Result<ConnPermit, CapRefusal> {
        let group = group_of(peer);
        let mut counts = self.inner.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let in_group = counts.groups.get(&group).copied().unwrap_or(0);
        let kind = if counts.open >= self.inner.max_open {
            Some(CapRefusal::Open)
        } else if in_group >= self.inner.max_per_peer {
            Some(CapRefusal::Peer)
        } else {
            None
        };
        if let Some(kind) = kind {
            let due = self.note_refusal(&mut counts, kind);
            drop(counts);
            self.inner.refused.fetch_add(1, Ordering::Relaxed);
            // The address is at `debug` only: at `warn` it would reach Sentry and the log database for each flood.
            tracing::debug!(event = "public_conn_refused", listener = self.inner.listener, kind = kind.name(), %peer, "a connection is over a cap");
            if let Some(counted) = due {
                for (kind, count) in counted.into_iter().filter(|(_, count)| *count > 0) {
                    tracing::warn!(
                        event = "public_conn_refused",
                        listener = self.inner.listener,
                        kind = kind.name(),
                        count,
                        "connections were refused over a cap since the last line"
                    );
                }
            }
            return Err(kind);
        }
        counts.open += 1;
        counts.groups.insert(group, in_group + 1);
        Ok(ConnPermit { inner: self.inner.clone(), group })
    }

    /// Adds one refusal of `kind` to the count since the last line. When the last line is a minute old (or there is none),
    /// gives the counts of that line and starts a new count.
    fn note_refusal(&self, counts: &mut Counts, kind: CapRefusal) -> Option<[(CapRefusal, usize); 2]> {
        counts.pending[kind as usize] += 1;
        let now = self.inner.clock.now_ms();
        if counts.last_line_ms.is_some_and(|last| now.saturating_sub(last) < LINE_SPACING_MS) {
            return None;
        }
        counts.last_line_ms = Some(now);
        let taken = std::mem::take(&mut counts.pending);
        Some([(CapRefusal::Open, taken[CapRefusal::Open as usize]), (CapRefusal::Peer, taken[CapRefusal::Peer as usize])])
    }

    /// The connections that were refused so far.
    #[must_use]
    pub fn refused(&self) -> usize {
        self.inner.refused.load(Ordering::Relaxed)
    }

    /// The open connections now.
    #[must_use]
    pub fn open(&self) -> usize {
        self.inner.counts.lock().unwrap_or_else(PoisonError::into_inner).open
    }
}

/// A place of a [`ConnCap`]; the drop gives it back.
pub struct ConnPermit {
    inner: Arc<Inner>,
    group: Group,
}

impl Drop for ConnPermit {
    fn drop(&mut self) {
        let mut counts = self.inner.counts.lock().unwrap_or_else(PoisonError::into_inner);
        counts.open = counts.open.saturating_sub(1);
        if let Some(count) = counts.groups.get_mut(&self.group) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.groups.remove(&self.group);
            }
        }
    }
}

/// A socket that holds a place of the cap until it drops.
pub struct Held<T> {
    inner: T,
    _permit: ConnPermit,
}

impl<T> Held<T> {
    /// `inner` with its place.
    pub fn new(inner: T, permit: ConnPermit) -> Held<T> {
        Held { inner, _permit: permit }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Held<T> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(context, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Held<T> {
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

/// A listener that closes each connection over the cap, with no byte, and gives the others with their place.
pub struct CappedListener<L> {
    inner: L,
    cap: ConnCap,
}

impl<L> CappedListener<L> {
    /// `inner` under `cap`.
    pub fn new(inner: L, cap: ConnCap) -> CappedListener<L> {
        CappedListener { inner, cap }
    }
}

impl<L: Listener<Addr = SocketAddr>> Listener for CappedListener<L>
where
    L::Io: Unpin,
{
    type Io = Held<L::Io>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (io, peer) = self.inner.accept().await;
            match self.cap.admit(peer) {
                Some(permit) => return (Held::new(io, permit), peer),
                None => drop(io),
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn an_ipv4_address_is_its_own_group_and_a_place_comes_back_on_drop() {
        let cap = ConnCap::new(10, 2);
        let first = cap.admit(peer("192.0.2.1:1000")).expect("first");
        let _second = cap.admit(peer("192.0.2.1:1001")).expect("second");
        assert!(cap.admit(peer("192.0.2.1:1002")).is_none(), "the peer is at its cap");
        assert!(cap.admit(peer("192.0.2.2:1000")).is_some(), "another address is another group");
        assert_eq!(cap.refused(), 1);
        drop(first);
        assert!(cap.admit(peer("192.0.2.1:1003")).is_some(), "a place came back");
    }

    #[test]
    fn an_ipv6_peer_is_grouped_by_its_64_bits_and_a_mapped_ipv4_address_is_the_ipv4_peer() {
        let cap = ConnCap::new(10, 1);
        let _held = cap.admit(peer("[2001:db8:0:1::1]:1000")).expect("first");
        assert!(cap.admit(peer("[2001:db8:0:1:ffff::2]:1000")).is_none(), "the same /64");
        assert!(cap.admit(peer("[2001:db8:0:2::1]:1000")).is_some(), "another /64");
        let _v4 = cap.admit(peer("192.0.2.5:1000")).expect("an IPv4 peer");
        assert!(cap.admit(peer("[::ffff:192.0.2.5]:1000")).is_none(), "the mapped form is the same peer");
    }

    #[test]
    fn the_cap_of_the_listener_counts_each_group() {
        let cap = ConnCap::new(2, 5);
        let _a = cap.admit(peer("192.0.2.1:1")).expect("a");
        let _b = cap.admit(peer("192.0.2.2:1")).expect("b");
        assert!(cap.admit(peer("192.0.2.3:1")).is_none());
        assert_eq!((cap.open(), cap.refused()), (2, 1));
    }
}
