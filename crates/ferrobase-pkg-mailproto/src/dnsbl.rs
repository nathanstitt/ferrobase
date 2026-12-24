//! The DNSBL lookups of the client address of an SMTP session (spec 12.3; plan mail-3 ruling 11).
//!
//! The session starts the lookups at the first accepted `MAIL FROM` of the connection, all zones at once
//! ([`Dnsbl::start`]), and waits for them before its first `RCPT` reply ([`DnsblLookup::finish_with`]). The lookup of a
//! zone is `Dns::a` of the query name ([`Dnsbl::query_name`]). An answer with an address in `127.0.0.0/8` is "listed",
//! except `127.255.255.0/24`: that answer means that the zone refused the query, and it gives one `warn` line
//! `mail_dnsbl_refused` with the zone (controller ruling of 2026-12-23). A zone that refuses each query writes at most
//! one such line in [`REFUSED_LOG_INTERVAL`] for each instance (`MailInstance::dnsbl_finish`). Another answer, an
//! NXDOMAIN, a failure and a time-out are "not listed": the check is fail-open, as spec 12.3 says.
//!
//! Each zone lookup has the time limit of the `Dns` resolver. All the zones of a session also have one bound together,
//! [`WAIT`] from the start of the lookups (pre-flight F2). A zone with no answer in that bound is "not listed", and its
//! task stops.
//!
//! A failure, a time-out and the end of the bound write one `debug` line `mail_dnsbl_failed` with the zone and a code.
//! No log line holds the client address or an address of an answer (spec 25.3).

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::dns::{Dns, DnsError, normal_name};

/// The bound of the wait for all the zones of one session together (ruling 11, pre-flight F2).
pub const WAIT: Duration = Duration::from_secs(10);

/// The shortest time on the package clock between two `mail_dnsbl_refused` lines of one zone of an instance
/// (coordinator ruling): a zone that refuses each query does not fill the log.
pub const REFUSED_LOG_INTERVAL: Duration = Duration::from_secs(600);

/// The DNSBL answer for one client.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DnsblResult {
    /// The zones that list the client, in the order of `dnsbl.zones`.
    pub listed: Vec<String>,
}

/// The DNSBL client of an instance: the resolver and the zones of `dnsbl.zones`.
pub struct Dnsbl {
    dns: Arc<dyn Dns>,
    zones: Vec<String>,
}

impl std::fmt::Debug for Dnsbl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dnsbl").field("zones", &self.zones).finish_non_exhaustive()
    }
}

/// What the lookup of one zone gave.
enum Outcome {
    /// An address in `127.0.0.0/8`.
    Listed,
    /// An answer outside `127.0.0.0/8`, an NXDOMAIN, or a name with no A record.
    NotListed,
    /// An answer in `127.255.255.0/24` only: the zone refused the query.
    Refused,
    /// A failure or a time-out of the resolver, with its code.
    Failed(String),
}

/// The lookups of one client, from [`Dnsbl::start`]. A drop stops the lookups that did not end.
pub struct DnsblLookup {
    tasks: JoinSet<(usize, Outcome)>,
    zones: Vec<String>,
    deadline: Instant,
}

impl std::fmt::Debug for DnsblLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DnsblLookup").field("zones", &self.zones).finish_non_exhaustive()
    }
}

impl Dnsbl {
    /// The client of `zones` on `dns`.
    #[must_use]
    pub fn new(dns: Arc<dyn Dns>, zones: Vec<String>) -> Dnsbl {
        Dnsbl { dns, zones }
    }

    /// True when `dnsbl.zones` has a zone.
    #[must_use]
    pub fn has_zones(&self) -> bool {
        !self.zones.is_empty()
    }

    /// The query name of `ip` below `zone`: the four octets in reverse order, or for IPv6 the 32 nibbles in reverse order
    /// (RFC 5782, sections 2.1 and 2.4). An IPv4 address in the IPv6 form `::ffff:a.b.c.d` is looked up as IPv4.
    #[must_use]
    pub fn query_name(ip: IpAddr, zone: &str) -> String {
        let zone = normal_name(zone);
        match ip.to_canonical() {
            IpAddr::V4(ip) => {
                let [a, b, c, d] = ip.octets();
                format!("{d}.{c}.{b}.{a}.{zone}")
            }
            IpAddr::V6(ip) => {
                let mut name = String::with_capacity(64 + zone.len());
                for byte in ip.octets().iter().rev() {
                    // A write to a `String` cannot fail.
                    let _ = write!(name, "{:x}.{:x}.", byte & 0x0f, byte >> 4);
                }
                name.push_str(&zone);
                name
            }
        }
    }

    /// Starts the lookups of `ip` in each zone at once. All of them together have the bound `wait` from this call.
    #[must_use]
    pub fn start(&self, ip: IpAddr, wait: Duration) -> DnsblLookup {
        let deadline = Instant::now().checked_add(wait).unwrap_or_else(far_future);
        let mut tasks = JoinSet::new();
        for (index, zone) in self.zones.iter().enumerate() {
            let dns = Arc::clone(&self.dns);
            let name = Dnsbl::query_name(ip, zone);
            ferrobase_spawn::spawn_in(&mut tasks, async move { (index, outcome(dns.a(&name).await)) });
        }
        DnsblLookup { tasks, zones: self.zones.clone(), deadline }
    }

    /// The zones that list `ip`, with the bound [`WAIT`].
    pub async fn check(&self, ip: IpAddr) -> DnsblResult {
        self.start(ip, WAIT).finish().await
    }
}

/// A time that a session never reaches, for a bound that does not fit in an `Instant`.
fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400 * 365)
}

/// True for an answer in `127.255.255.0/24`: the zone refused the query (Spamhaus gives `127.255.255.252`, `.254` and
/// `.255` for a query through a public resolver or over its limit). It is not a listing.
fn is_refusal(ip: Ipv4Addr) -> bool {
    matches!(ip.octets(), [127, 255, 255, _])
}

/// True for an answer that lists the client: in `127.0.0.0/8` (`is_loopback`), and not a refusal.
fn is_listing(ip: Ipv4Addr) -> bool {
    ip.is_loopback() && !is_refusal(ip)
}

/// The outcome of the answer of one zone.
fn outcome(answer: Result<Vec<Ipv4Addr>, DnsError>) -> Outcome {
    match answer {
        Ok(found) if found.iter().any(|ip| is_listing(*ip)) => Outcome::Listed,
        Ok(found) if found.iter().any(|ip| is_refusal(*ip)) => Outcome::Refused,
        Ok(_) | Err(DnsError::NxDomain | DnsError::NoRecords) => Outcome::NotListed,
        Err(error) => Outcome::Failed(error.to_string()),
    }
}

impl DnsblLookup {
    /// Waits for the lookups, until each ended or the bound ends. A zone that did not answer in the bound is "not
    /// listed", and its lookup stops. Each refusal writes its `mail_dnsbl_refused` line.
    pub async fn finish(self) -> DnsblResult {
        self.finish_with(|_| true).await
    }

    /// [`DnsblLookup::finish`], where a refusal of a zone writes its `mail_dnsbl_refused` line only when `due` gives
    /// `true` for the zone.
    pub async fn finish_with(mut self, due: impl Fn(&str) -> bool) -> DnsblResult {
        let mut listed = vec![false; self.zones.len()];
        let mut ended = vec![false; self.zones.len()];
        loop {
            match tokio::time::timeout_at(self.deadline, self.tasks.join_next()).await {
                Ok(None) => break,
                Ok(Some(Ok((index, outcome)))) => {
                    if let Some(flag) = ended.get_mut(index) {
                        *flag = true;
                    }
                    match outcome {
                        Outcome::Listed => {
                            if let Some(flag) = listed.get_mut(index) {
                                *flag = true;
                            }
                        }
                        Outcome::NotListed => {}
                        Outcome::Refused => {
                            let zone = self.zones.get(index).map_or("", String::as_str);
                            if due(zone) {
                                tracing::warn!(event = "mail_dnsbl_refused", zone, "a DNSBL zone refused the query");
                            }
                        }
                        Outcome::Failed(code) => self.log_failed(index, &code),
                    }
                }
                // A lookup task that panicked: its zone stays "not ended", so the end of the loop logs it.
                Ok(Some(Err(_))) => {}
                Err(_) => break,
            }
        }
        for (index, _) in ended.iter().enumerate().filter(|(_, ended)| !**ended) {
            self.log_failed(index, "no_answer");
        }
        let listed = self.zones.iter().zip(listed).filter(|(_, listed)| *listed).map(|(zone, _)| zone.clone()).collect();
        DnsblResult { listed }
    }

    /// One `debug` line for the zone `index`: the zone and the code, never an address.
    fn log_failed(&self, index: usize, code: &str) {
        let zone = self.zones.get(index).map_or("", String::as_str);
        tracing::debug!(event = "mail_dnsbl_failed", zone, code, "a DNSBL lookup gave no answer");
    }
}
