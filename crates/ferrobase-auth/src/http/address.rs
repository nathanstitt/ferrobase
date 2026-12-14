//! The client address of a request (spec 4, D2): the peer of the socket, or, behind a trusted proxy, the right-most
//! address of `X-Forwarded-For` that is not in a trusted range. The forms of an address for the limits and for storage.
use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use ipnet::{IpNet, Ipv4Net, Ipv6Net};

/// True when `address` is in one of the `trusted` ranges. An IPv4 address in IPv6 form (`::ffff:a.b.c.d`) counts as the
/// IPv4 address. The one test of a trusted proxy: the client address and the rule of plain HTTP use it.
#[must_use]
pub fn is_trusted(address: IpAddr, trusted: &[IpNet]) -> bool {
    let address = address.to_canonical();
    trusted.iter().any(|range| range.contains(&address))
}

/// The address of the client. With no trusted proxy, or a peer that is not in a trusted range, it is the peer, and
/// `X-Forwarded-For` is not read. Else the header is read from right to left, and the first address that is not in a
/// trusted range is the client. An entry that is not an address stops the walk: the client is then the last trusted
/// hop, because only a trusted hop is known to have written what is right of it. When every entry is trusted, the
/// client is the left-most one.
///
/// An IPv4 address in IPv6 form (`::ffff:a.b.c.d`) counts as the IPv4 address. An entry can have a port
/// (`a.b.c.d:p`, `[v6]:p`) and an IPv6 zone (`fe80::1%eth0`); both are dropped.
#[must_use]
pub fn client_address(peer: IpAddr, forwarded_for: Option<&str>, trusted: &[IpNet]) -> IpAddr {
    let peer = peer.to_canonical();
    let trusted_hop = |address: IpAddr| is_trusted(address, trusted);
    if !trusted_hop(peer) {
        return peer;
    }
    let Some(header) = forwarded_for else { return peer };
    let mut last_trusted = peer;
    for entry in header.rsplit(',') {
        let Some(address) = parse_entry(entry.trim()) else { return last_trusted };
        if !trusted_hop(address) {
            return address;
        }
        last_trusted = address;
    }
    last_trusted
}

/// One entry of `X-Forwarded-For`: an address, with an optional port and IPv6 zone.
fn parse_entry(entry: &str) -> Option<IpAddr> {
    if entry.is_empty() {
        return None;
    }
    if let Ok(address) = entry.parse::<IpAddr>() {
        return Some(address.to_canonical());
    }
    if let Ok(socket) = entry.parse::<SocketAddr>() {
        return Some(socket.ip().to_canonical());
    }
    // `[v6%zone]:port`, `[v6%zone]` or `v6%zone`.
    let inner = match entry.strip_prefix('[') {
        Some(rest) => rest.split_once(']').map(|(inside, _)| inside)?,
        None => entry,
    };
    let (address, zone) = inner.split_once('%')?;
    if zone.is_empty() || !zone.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
        return None;
    }
    address.parse::<Ipv6Addr>().ok().map(|address| IpAddr::V6(address).to_canonical())
}

/// The key of an address for the limits (spec 4, D17): an IPv4 address is itself (/32), an IPv6 address is its /64.
#[must_use]
pub fn limit_key(ip: IpAddr) -> IpNet {
    prefix(ip, 32, 64)
}

/// The form of an address that is stored (spec 4, D8): its /24 (IPv4) or its /48 (IPv6), as `a.b.c.0/24`.
#[must_use]
pub fn stored(ip: IpAddr) -> String {
    prefix(ip, 24, 48).to_string()
}

/// The range of `ip` with `v4` or `v6` bits. The lengths are constants of this module and are valid; a length that
/// is not would give the whole address.
fn prefix(ip: IpAddr, v4: u8, v6: u8) -> IpNet {
    match ip.to_canonical() {
        IpAddr::V4(address) => Ipv4Net::new(address, v4).map_or_else(|_| IpNet::from(IpAddr::V4(address)), |net| IpNet::V4(net.trunc())),
        IpAddr::V6(address) => Ipv6Net::new(address, v6).map_or_else(|_| IpNet::from(IpAddr::V6(address)), |net| IpNet::V6(net.trunc())),
    }
}
