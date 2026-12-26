//! The headers that the proxy removes and sets (plan 9-2, ruling 14; checklist 11, 13, 19, 21).
use std::net::IpAddr;

use hyper::{
    HeaderMap,
    header::{CONNECTION, HOST, HeaderName, HeaderValue, UPGRADE},
};
use ipnet::IpNet;

/// The hop-by-hop headers: never passed on, in either direction. `Upgrade` and `Connection` are set again for an
/// upgrade.
const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "proxy-authenticate",
    "proxy-authorization",
];

/// The names of the forwarding headers that a client can send: each one is removed (`X-Forwarded-*` by its start).
const FORWARDED: &str = "forwarded";

/// The start of the name of each `X-Forwarded-*` header.
const X_FORWARDED: &str = "x-forwarded-";

/// The name of the org header of a shard ([`ferrobase_shard_protocol::ORG_HEADER`], in lower case).
pub const ORG: HeaderName = HeaderName::from_static("ferrobase-org");

/// The name of the mark of an answer of the shard itself ([`ferrobase_shard_protocol::SHARD_ANSWER_HEADER`], in lower
/// case; ruling R-7-1).
pub const SHARD_ANSWER: HeaderName = HeaderName::from_static("ferrobase-shard-answer");

/// True when `headers` has the mark of an answer of the shard itself, with its one value (ruling R-7-1).
#[must_use]
pub fn shard_answer(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(SHARD_ANSWER).iter();
    let first = values.next().is_some_and(|value| value.as_bytes() == ferrobase_shard_protocol::SHARD_ANSWER_VALUE.as_bytes());
    first && values.next().is_none()
}

/// The name of `X-Forwarded-For`.
pub const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");

/// The name of `X-Forwarded-Proto`.
pub const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

/// The name of `X-Forwarded-Host`.
pub const X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");

/// The canonical form of `ip`: an IPv4 address mapped into IPv6 is the IPv4 address.
#[must_use]
pub fn canonical(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

/// True when a range of `trusted` holds `ip`.
#[must_use]
pub fn trusted(ip: IpAddr, ranges: &[IpNet]) -> bool {
    let ip = canonical(ip);
    ranges.iter().any(|range| range.contains(&ip))
}

/// The client address of a request (ruling 14): the peer, or, when the peer is a trusted proxy, the right-most address
/// of `X-Forwarded-For` past the trusted proxies (the lines of the header in order, each a list). The walk stops at a
/// value that is not an address: then the last address that it reached is the client.
#[must_use]
pub fn client_address(peer: IpAddr, headers: &HeaderMap, ranges: &[IpNet]) -> IpAddr {
    let mut client = canonical(peer);
    if !trusted(client, ranges) {
        return client;
    }
    let mut entries: Vec<&str> = Vec::new();
    for value in headers.get_all(&X_FORWARDED_FOR) {
        let Ok(text) = value.to_str() else { return client };
        entries.extend(text.split(','));
    }
    for entry in entries.iter().rev() {
        if !trusted(client, ranges) {
            break;
        }
        match parse_address(entry.trim()) {
            Some(address) => client = canonical(address),
            None => break,
        }
    }
    client
}

/// The transport of a connection of the front (9-3 ruling 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Plain HTTP behind a proxy: the forwarding of a trusted proxy counts, and the scheme is `router.publicScheme`.
    Plain,
    /// TLS that the router ends: the transport is the truth.
    Tls,
}

/// The client address of a request on `transport` (9-3 ruling 7): on TLS the TCP peer, with no walk of
/// `X-Forwarded-For` (`trustedProxy` applies to plain connections only); on plain HTTP [`client_address`].
#[must_use]
pub fn client_of(transport: Transport, peer: IpAddr, headers: &HeaderMap, ranges: &[IpNet]) -> IpAddr {
    match transport {
        Transport::Tls => canonical(peer),
        Transport::Plain => client_address(peer, headers, ranges),
    }
}

/// `X-Forwarded-Proto` of a request on `transport` (9-3 ruling 7): `https` on TLS, else `public` (the scheme of
/// `router.publicScheme`).
#[must_use]
pub fn proto_of(transport: Transport, public: &'static str) -> &'static str {
    match transport {
        Transport::Tls => "https",
        Transport::Plain => public,
    }
}

/// An address of `X-Forwarded-For`: an IP address, a bracketed IPv6 address, or either with a port.
fn parse_address(text: &str) -> Option<IpAddr> {
    text.parse::<IpAddr>()
        .ok()
        .or_else(|| text.parse::<std::net::SocketAddr>().ok().map(|address| address.ip()))
        .or_else(|| text.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).and_then(|inside| inside.parse().ok()))
}

/// The names that the `Connection` headers of `headers` list, in lower case.
fn connection_names(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|text| text.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

/// True when the request asks for an upgrade: an `Upgrade` header and `upgrade` in `Connection`.
#[must_use]
pub fn wants_upgrade(headers: &HeaderMap) -> bool {
    headers.contains_key(UPGRADE) && connection_names(headers).iter().any(|name| name == "upgrade")
}

/// Removes the names that `Connection` lists, then each hop-by-hop header. The value of `Upgrade` is kept for an
/// upgrade.
fn remove_hop_by_hop(headers: &mut HeaderMap, upgrade: bool) -> Option<HeaderValue> {
    let kept = if upgrade { headers.get(UPGRADE).cloned() } else { None };
    for name in connection_names(headers) {
        if let Ok(name) = HeaderName::from_bytes(name.as_bytes()) {
            headers.remove(name);
        }
    }
    for name in HOP_BY_HOP {
        headers.remove(name);
    }
    kept
}

/// What the router sets on each request that it sends to a shard.
#[derive(Debug, Clone)]
pub struct Forwarding<'a> {
    /// The org of the host.
    pub org: &'a str,
    /// The client address.
    pub client: IpAddr,
    /// `X-Forwarded-Proto`: the scheme of the public URL.
    pub proto: &'static str,
    /// `X-Forwarded-Host`: the normal host.
    pub host: &'a str,
}

/// The headers of a request to a shard, made from the client's `headers` (ruling 14): the names that `Connection` lists
/// and each hop-by-hop header go (in that order, so that `Connection` cannot remove what the router sets after), then
/// each client copy of `Ferrobase-Org` (in any case), of `Forwarded` and of each `X-Forwarded-*`, and `Content-Length`
/// (the body gives its own length). Then the router sets its own `Ferrobase-Org`, `X-Forwarded-For` (one address),
/// `X-Forwarded-Proto` and `X-Forwarded-Host`, and the client's one `Host`. For an upgrade it sets `Connection:
/// upgrade` and the client's `Upgrade`. The trailers of a request never pass: the body drops them.
#[must_use]
pub fn request_headers(mut headers: HeaderMap, forwarding: &Forwarding<'_>) -> HeaderMap {
    let upgrade = wants_upgrade(&headers);
    let host = headers.get(HOST).cloned();
    let kept_upgrade = remove_hop_by_hop(&mut headers, upgrade);
    let client_named: Vec<HeaderName> =
        headers.keys().filter(|name| name.as_str() == FORWARDED || name.as_str().starts_with(X_FORWARDED)).cloned().collect();
    for name in client_named {
        headers.remove(name);
    }
    headers.remove(ORG);
    headers.remove(hyper::header::CONTENT_LENGTH);
    headers.remove(HOST);
    if let Some(host) = host {
        headers.insert(HOST, host);
    }
    let set = [
        (ORG, forwarding.org.to_string()),
        (X_FORWARDED_FOR, forwarding.client.to_string()),
        (X_FORWARDED_PROTO, forwarding.proto.to_string()),
        (X_FORWARDED_HOST, forwarding.host.to_string()),
    ];
    for (name, value) in set {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
    }
    if let Some(value) = kept_upgrade {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, value);
    }
    headers
}

/// The headers of an answer of a shard that the client gets (ruling 14): the names that `Connection` lists, each
/// hop-by-hop header, each `Ferrobase-Org` and each `Ferrobase-Shard-Answer` (ruling R-7-1) go. For a switch of
/// protocols (101) the router sets `Connection: upgrade` and the shard's `Upgrade`.
#[must_use]
pub fn answer_headers(mut headers: HeaderMap, switching: bool) -> HeaderMap {
    let kept_upgrade = remove_hop_by_hop(&mut headers, switching);
    headers.remove(ORG);
    headers.remove(SHARD_ANSWER);
    if let Some(value) = kept_upgrade {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, value);
    }
    headers
}

#[cfg(test)]
mod tests {
    use hyper::{HeaderMap, header::HeaderValue};

    use super::{SHARD_ANSWER, shard_answer};

    /// A header map with the values `values` of the mark.
    fn marked(values: &[&'static str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(SHARD_ANSWER, HeaderValue::from_static(value));
        }
        headers
    }

    /// C7 (ruling R-7-1): only exactly one value `1` is the mark of an answer of the shard itself.
    #[test]
    fn only_one_value_1_is_the_mark() {
        assert!(!shard_answer(&marked(&[])), "no value");
        assert!(shard_answer(&marked(&["1"])), "one value 1");
        assert!(!shard_answer(&marked(&["1", "1"])), "two values 1");
        assert!(!shard_answer(&marked(&["2"])), "one value 2");
    }
}
