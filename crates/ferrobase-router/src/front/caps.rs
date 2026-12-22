//! The caps on open connections of the front (plan 9-2; checklist 26).
//!
//! Each connection counts in the total cap at its accept. A connection of a direct peer (loopback, or a peer that is
//! not a trusted proxy) also counts for the peer address at its accept: over a cap, it is closed at once. A trusted
//! proxy is not one client: its connections count in the total only, and each request through it (and each socket that
//! the request upgrades) counts for the client address that the proxy gives, for its time. An IPv6 address counts for
//! its /64.
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// The address that `ip` counts for: an IPv6 address counts for its /64, as one host usually holds a whole /64; an
/// IPv4 address counts alone.
fn counted_as(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => IpAddr::V6(std::net::Ipv6Addr::from(v6.to_bits() & !u128::from(u64::MAX))),
    }
}

/// The counts of the open connections.
#[derive(Debug, Default)]
struct Counts {
    total: usize,
    by_address: HashMap<IpAddr, usize>,
}

/// The caps and the counts. A clone shares them.
#[derive(Debug, Clone)]
pub struct Caps {
    total: usize,
    per_address: usize,
    counts: Arc<Mutex<Counts>>,
}

/// One count of a connection (and of its address, when it has one); its drop gives the count back.
#[derive(Debug)]
pub struct Counted {
    counts: Arc<Mutex<Counts>>,
    total: bool,
    address: Option<IpAddr>,
}

impl Drop for Counted {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if self.total {
            counts.total = counts.total.saturating_sub(1);
        }
        if let Some(address) = self.address
            && let Some(count) = counts.by_address.get_mut(&address)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.by_address.remove(&address);
            }
        }
    }
}

impl Caps {
    /// The caps `total` and `per_address`.
    #[must_use]
    pub fn new(total: usize, per_address: usize) -> Caps {
        Caps { total, per_address, counts: Arc::new(Mutex::new(Counts::default())) }
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The count of a new connection of `peer`; `address`: true when the peer is a client (not a trusted proxy), so
    /// that the connection also counts for its address. `None` over a cap: the connection is closed at its accept.
    #[must_use]
    pub fn connection(&self, peer: IpAddr, address: bool) -> Option<Counted> {
        let peer = counted_as(peer);
        let mut counts = self.counts();
        if counts.total >= self.total {
            return None;
        }
        if address && counts.by_address.get(&peer).is_some_and(|count| *count >= self.per_address) {
            return None;
        }
        counts.total += 1;
        if address {
            *counts.by_address.entry(peer).or_default() += 1;
        }
        Some(Counted { counts: Arc::clone(&self.counts), total: true, address: address.then_some(peer) })
    }

    /// The count of one request of the client `client` through a trusted proxy. `None` over the cap of its address.
    #[must_use]
    pub fn client(&self, client: IpAddr) -> Option<Counted> {
        let client = counted_as(client);
        let mut counts = self.counts();
        if counts.by_address.get(&client).is_some_and(|count| *count >= self.per_address) {
            return None;
        }
        *counts.by_address.entry(client).or_default() += 1;
        Some(Counted { counts: Arc::clone(&self.counts), total: false, address: Some(client) })
    }
}
