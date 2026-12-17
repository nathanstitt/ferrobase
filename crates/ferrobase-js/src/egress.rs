//! The limits of `fetch` (plan 3b, ruling 18): which addresses server code may reach, and the HTTP client that obeys them.
//!
//! One function decides an address: [`Egress::allowed`]. The resolver of the client keeps only the addresses that it
//! allows, and the client connects to those addresses (no second lookup); `fetch.rs` checks an IP literal of a URL with
//! the same function before the request, because the resolver does not see a literal (fact F49).
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, LazyLock};

use ipnet::IpNet;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::sync::Semaphore;

use crate::pool::PoolError;

/// The code of a refused address in the `cause` of the `TypeError` of `fetch`.
pub(crate) const EGRESS_REFUSED: &str = "egress_refused";

/// The limits of `fetch` (ruling 18).
#[derive(Debug, Clone)]
pub struct EgressSettings {
    /// The ranges that are open though they are not public (`--fetch-allow-cidr`). Empty by default.
    pub allow: Vec<IpNet>,
    /// The fetches in flight for one call: 8.
    pub per_call: usize,
    /// The connections in the process: 256.
    pub connections: usize,
    /// Host names that the resolver answers with an address, with no lookup. The address still goes through the
    /// filter of the egress limits. Feature `test-support`.
    #[cfg(feature = "test-support")]
    pub hosts: Vec<(String, IpAddr)>,
}

impl EgressSettings {
    /// The limits of the flags `--fetch-allow-cidr`, `--fetch-calls` and `--fetch-connections`; no test host.
    #[must_use]
    pub fn new(allow: Vec<IpNet>, per_call: usize, connections: usize) -> EgressSettings {
        EgressSettings {
            allow,
            per_call,
            connections,
            #[cfg(feature = "test-support")]
            hosts: Vec::new(),
        }
    }
}

impl Default for EgressSettings {
    fn default() -> EgressSettings {
        EgressSettings {
            allow: Vec::new(),
            per_call: 8,
            connections: 256,
            #[cfg(feature = "test-support")]
            hosts: Vec::new(),
        }
    }
}

/// The ranges that are not public, as text (parsed one time). IPv4 first, then IPv6. An address in the IPv4-mapped,
/// IPv4-compatible or NAT64 form is read as its IPv4 address (`embedded_v4`) before this list is looked at.
const REFUSED: &[&str] = &[
    // IPv4: this network, private (RFC 1918), shared (RFC 6598), loopback, link-local (with 169.254.169.254), the
    // protocol assignments, documentation (three ranges), the 6to4 relay, benchmark, multicast, reserved and broadcast.
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
    // IPv6: unspecified, loopback, discard, the local-use NAT64 prefix, Teredo, benchmark, documentation (two ranges),
    // 6to4, unique-local, link-local, site-local and multicast.
    "::/128",
    "::1/128",
    // IPv4-translated (`::ffff:0:a.b.c.d`, RFC 2765): refused whole, as it is not an address of a host.
    "::ffff:0:0:0/96",
    "100::/64",
    "64:ff9b:1::/48",
    "2001::/32",
    "2001:2::/48",
    "2001:db8::/32",
    "2002::/16",
    "3fff::/20",
    "fc00::/7",
    "fe80::/10",
    "fec0::/10",
    "ff00::/8",
];

static REFUSED_RANGES: LazyLock<Vec<IpNet>> = LazyLock::new(|| REFUSED.iter().filter_map(|text| text.parse().ok()).collect());

/// The IPv4 address that `ip` carries: itself, or the address inside an IPv4-mapped (`::ffff:0:0/96`), IPv4-compatible
/// (`::/96`) or NAT64 (`64:ff9b::/96`) address. `None` for any other IPv6 address.
fn embedded_v4(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(address) => Some(address),
        IpAddr::V6(address) => {
            let segments = address.segments();
            if let Some(mapped) = address.to_ipv4_mapped() {
                return Some(mapped);
            }
            let compatible = segments[..6] == [0, 0, 0, 0, 0, 0] && address != Ipv6Addr::UNSPECIFIED && address != Ipv6Addr::LOCALHOST;
            let nat64 = segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0];
            (compatible || nat64).then(|| {
                let octets = address.octets();
                Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15])
            })
        }
    }
}

/// True when `ip` is public, or in `allow`. The IPv4 address that an IPv6 address carries is looked at too.
fn allows(allow: &[IpNet], ip: IpAddr) -> bool {
    let inner = embedded_v4(ip).map(IpAddr::V4);
    let effective = inner.unwrap_or(ip);
    if allow.iter().any(|range| range.contains(&ip) || range.contains(&effective)) {
        return true;
    }
    !REFUSED_RANGES.iter().any(|range| range.contains(&effective))
}

/// The addresses of `found` that the limits allow, in their order.
pub(crate) fn keep_allowed(allow: &[IpNet], found: Vec<SocketAddr>) -> Vec<SocketAddr> {
    found.into_iter().filter(|address| allows(allow, address.ip())).collect()
}

/// The error of the resolver for a host name with no address that server code may reach. It names the host, never an
/// address. `fetch.rs` and the npm client find it in the chain of the errors of their client.
#[derive(Debug)]
pub struct EgressRefused {
    pub(crate) host: String,
}

impl EgressRefused {
    /// The host that has no allowed address.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }
}

impl std::fmt::Display for EgressRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the host {} has no address that server code may reach", self.host)
    }
}

impl std::error::Error for EgressRefused {}

/// The failure of an [`EgressGuard`] lookup.
#[derive(Debug, thiserror::Error)]
pub enum EgressLookupError {
    /// The host has no address that the guard allows. The text names the host, never an address.
    #[error("the address of {0} is not public")]
    NotPublic(String),
    /// The lookup of the host failed.
    #[error("the host {host} was not found")]
    Lookup {
        /// The host.
        host: String,
        /// The error of the lookup.
        #[source]
        source: std::io::Error,
    },
}

/// The DNS guard of 3b for an owned HTTP client (plan 4g, pre-flight F3): a lookup keeps only the public addresses and
/// those of `allow` (`fetch.allowCidr`), and fails when none is left; the names of `open_hosts` keep each address (the
/// configured npm registries, which may be on a private network). The resolver does not see a port, so a guard with
/// open hosts belongs to a client that is used only for the origins (scheme, host, port) of those hosts; every other
/// URL goes through a client whose guard has no open host. The client connects to the addresses that it gives
/// (no second lookup). A client that uses it checks an IP literal of a URL with [`EgressGuard::allows`] before the
/// request, because the resolver does not see a literal (fact F49 of 3b).
#[derive(Clone)]
pub struct EgressGuard {
    allow: Arc<[IpNet]>,
    open_hosts: Arc<BTreeSet<String>>,
    #[cfg(feature = "test-support")]
    hosts: Vec<(String, IpAddr)>,
}

impl std::fmt::Debug for EgressGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("EgressGuard").field("allow", &self.allow).field("open_hosts", &self.open_hosts).finish_non_exhaustive()
    }
}

impl EgressGuard {
    /// A guard that allows the public addresses and those of `allow`, and each address of the names of `open_hosts`
    /// (compared in lower case).
    #[must_use]
    pub fn new(allow: Vec<IpNet>, open_hosts: BTreeSet<String>) -> EgressGuard {
        EgressGuard {
            allow: allow.into(),
            open_hosts: Arc::new(open_hosts.into_iter().map(|host| host.to_ascii_lowercase()).collect()),
            #[cfg(feature = "test-support")]
            hosts: Vec::new(),
        }
    }

    /// Host names that the guard answers with an address, with no lookup (the test map, as `EgressSettings.hosts`).
    /// The address still goes through the filter. Feature `test-support`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_hosts(mut self, hosts: Vec<(String, IpAddr)>) -> EgressGuard {
        self.hosts = hosts;
        self
    }

    /// True when `host` is one of the open hosts.
    #[must_use]
    pub fn is_open(&self, host: &str) -> bool {
        self.open_hosts.contains(&host.to_ascii_lowercase())
    }

    /// True when `ip`, the address of `host`, may be reached: `host` is open, or `ip` is public or in `allow`.
    #[must_use]
    pub fn allows(&self, host: &str, ip: IpAddr) -> bool {
        self.is_open(host) || allows(&self.allow, ip)
    }

    /// The addresses of `host` that the guard allows.
    ///
    /// # Errors
    ///
    /// The lookup fails, or no address is left.
    pub async fn lookup(&self, host: &str) -> Result<Vec<SocketAddr>, EgressLookupError> {
        // A test host has its address with no lookup; the filter below still decides it.
        #[cfg(feature = "test-support")]
        let fixed = self.hosts.iter().find(|(known, _)| *known == host).map(|(_, address)| *address);
        #[cfg(not(feature = "test-support"))]
        let fixed: Option<IpAddr> = None;
        let found: Vec<SocketAddr> = match fixed {
            Some(address) => vec![SocketAddr::new(address, 0)],
            None => tokio::net::lookup_host((host, 0))
                .await
                .map_err(|source| EgressLookupError::Lookup { host: host.to_string(), source })?
                .collect(),
        };
        if self.is_open(host) {
            return Ok(found);
        }
        let kept = keep_allowed(&self.allow, found);
        if kept.is_empty() {
            return Err(EgressLookupError::NotPublic(host.to_string()));
        }
        Ok(kept)
    }
}

impl Resolve for EgressGuard {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let guard = self.clone();
        Box::pin(async move {
            match guard.lookup(&host).await {
                Ok(kept) => {
                    let addresses: Addrs = Box::new(kept.into_iter());
                    Ok(addresses)
                }
                // `fetch.rs` finds `EgressRefused` in the chain of the errors of the client.
                Err(EgressLookupError::NotPublic(host)) => {
                    Err(Box::new(EgressRefused { host }) as Box<dyn std::error::Error + Send + Sync>)
                }
                Err(EgressLookupError::Lookup { source, .. }) => Err(Box::new(source) as Box<dyn std::error::Error + Send + Sync>),
            }
        })
    }
}

/// The HTTP client of server code, with its resolver and its limits; one for each pool.
pub(crate) struct Egress {
    client: reqwest::Client,
    allow: Arc<[IpNet]>,
    per_call: usize,
    connections: Arc<Semaphore>,
}

impl Egress {
    /// Builds the client and the permits of `settings`. The client reads no proxy from the environment (a proxy would
    /// get the name of the target and so bypass each check), follows no redirect (`fetch.rs` does, hop by hop), keeps
    /// no cookie, and has no time limit of its own: the request ends with its call.
    ///
    /// # Errors
    ///
    /// The client does not start.
    pub(crate) fn new(settings: &EgressSettings) -> Result<Egress, PoolError> {
        let allow: Arc<[IpNet]> = settings.allow.clone().into();
        // Server code has no open host: each name goes through the filter.
        let guard = EgressGuard::new(settings.allow.clone(), BTreeSet::new());
        #[cfg(feature = "test-support")]
        let guard = guard.with_hosts(settings.hosts.clone());
        let builder = reqwest::Client::builder()
            .no_proxy()
            // HTTP/1.1 only: the workspace turns on `http2` for push (1e-7 ruling 2).
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(guard));
        let client = ferrobase_client_tls::ring_tls(builder, &ferrobase_client_tls::Roots::System, ferrobase_client_tls::Alpn::Http1)
            .map_err(|error| PoolError::Settings(format!("the HTTP client of fetch did not start: {error}")))?
            .build()
            .map_err(|error| PoolError::Settings(format!("the HTTP client of fetch did not start: {error}")))?;
        Ok(Egress { client, allow, per_call: settings.per_call, connections: Arc::new(Semaphore::new(settings.connections)) })
    }

    /// True when `ip` may be reached: a public address, or one in `allow`.
    pub(crate) fn allowed(&self, ip: IpAddr) -> bool {
        allows(&self.allow, ip)
    }

    pub(crate) fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// The fetches in flight for one call.
    pub(crate) fn per_call(&self) -> usize {
        self.per_call
    }

    /// The permits of the connections of the process.
    pub(crate) fn connections(&self) -> &Arc<Semaphore> {
        &self.connections
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn egress(allow: &[&str]) -> Egress {
        let allow = allow.iter().map(|text| text.parse().unwrap()).collect();
        Egress::new(&EgressSettings { allow, ..EgressSettings::default() }).unwrap()
    }

    /// Part 1e-7, ruling 2: the workspace turns on `reqwest/http2` for push, and the client of fetch offers HTTP/1.1 only
    /// (no `h2` in the ALPN of its ClientHello).
    #[tokio::test]
    async fn the_client_of_fetch_offers_http1_only() {
        let hello = ferrobase_testlog::hello::HelloListener::start();
        let client = egress(&[]);
        // The host is an address, so the resolver is not asked. The listener closes the connection after the hello.
        assert!(client.client().get(format!("https://127.0.0.1:{}/", hello.port())).send().await.is_err());
        assert_eq!(hello.alpn(), ["http/1.1"]);
    }

    /// W1: each refused range with one address inside it and one just outside (a public address, or the next range).
    #[test]
    fn egress_allows_public_addresses_and_refuses_each_listed_range() {
        let refused = [
            "0.0.0.0",
            "0.255.255.255",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254",
            "169.254.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.7",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.9",
            "203.0.113.9",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "100::1",
            "64:ff9b:1::1",
            "2001::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "2001:2::1",
            "2001:db8::1",
            "2002::1",
            "2002:7f00:1::1",
            "3fff::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "febf::1",
            "fec0::1",
            "ff02::1",
            // The forms of an IPv4 address: mapped, compatible, NAT64.
            "::ffff:127.0.0.1",
            "::ffff:10.1.2.3",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "::10.0.0.1",
            "::ffff:0:808:808",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
        ];
        let allowed = [
            "1.1.1.1",
            "8.8.8.8",
            "9.255.255.255",
            "11.0.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "126.255.255.255",
            "128.0.0.1",
            "169.253.255.255",
            "169.255.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "192.0.1.1",
            "192.0.3.1",
            "192.88.98.1",
            "192.88.100.1",
            "192.167.255.255",
            "192.169.0.1",
            "198.17.255.255",
            "198.20.0.1",
            "198.51.99.1",
            "198.51.101.1",
            "203.0.112.1",
            "203.0.114.1",
            "223.255.255.255",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2001:1::1",
            "2001:3::1",
            "2001:db9::1",
            "2003::1",
            "2a00:1450::1",
            "fbff::1",
            "fe7f::1",
            // The forms of a public IPv4 address are public.
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
        ];
        let closed = egress(&[]);
        assert!(!refused.is_empty() && !allowed.is_empty() && refused.len() + allowed.len() >= 80);
        let wrongly_open: Vec<_> = refused.iter().filter(|text| closed.allowed(ip(text))).collect();
        let wrongly_closed: Vec<_> = allowed.iter().filter(|text| !closed.allowed(ip(text))).collect();
        assert_eq!((wrongly_open, wrongly_closed), (Vec::<&&str>::new(), Vec::<&&str>::new()));
        assert_eq!(REFUSED_RANGES.len(), REFUSED.len(), "each range of the list parses");
    }

    /// An open range opens its addresses, and the forms of an IPv4 address in it; nothing else.
    #[test]
    fn an_allowed_range_opens_only_its_own_addresses() {
        let open = egress(&["127.0.0.1/32", "10.1.0.0/16"]);
        assert!(open.allowed(ip("127.0.0.1")));
        assert!(open.allowed(ip("::ffff:127.0.0.1")));
        assert!(open.allowed(ip("10.1.2.3")));
        assert!(!open.allowed(ip("127.0.0.2")));
        assert!(!open.allowed(ip("::1")));
        assert!(!open.allowed(ip("10.2.0.1")));
        assert!(!open.allowed(ip("169.254.169.254")));
    }

    /// W1b: a DNS answer with a public and a private address keeps only the public one; one with no public address
    /// keeps nothing.
    #[test]
    fn a_dns_answer_with_a_public_and_a_private_address_keeps_only_the_public_one() {
        let socket = |text: &str| SocketAddr::new(ip(text), 0);
        let mixed = vec![socket("10.0.0.5"), socket("8.8.8.8"), socket("::1"), socket("2606:4700:4700::1111"), socket("169.254.169.254")];
        assert_eq!(keep_allowed(&[], mixed.clone()), [socket("8.8.8.8"), socket("2606:4700:4700::1111")]);
        let open: Vec<IpNet> = vec!["10.0.0.0/8".parse().unwrap()];
        assert_eq!(keep_allowed(&open, mixed), [socket("10.0.0.5"), socket("8.8.8.8"), socket("2606:4700:4700::1111")]);
        assert_eq!(keep_allowed(&[], vec![socket("127.0.0.1"), socket("::1")]), Vec::<SocketAddr>::new());
    }
}
