//! The DNS lookups of the router (plan 9-3, rulings 10, 11 and 16). Each lookup goes through the trait [`DnsLookup`]:
//! production uses [`HickoryDns`] (`hickory-resolver`, with `router.dns.resolver` or the resolvers of the system); the
//! tests use [`FakeDns`] (feature `test-support`), a table that a test fills. No test sends a DNS query.
//!
//! An answer is [`Lookup::Records`] or [`Lookup::NoRecords`] (NXDOMAIN or NODATA) only when it is definitive; each other
//! end (a time-out, SERVFAIL, a refused query) is [`Lookup::Failed`], and a check that gets it changes no state
//! (checklist 33). The time limit of a lookup (10 s) and the count of lookups at once (8) are the caller's: `Hostnames`
//! runs each lookup on the router's timer and under its semaphore.
use std::{future::Future, net::SocketAddr, pin::Pin};

use hickory_resolver::{
    TokioResolver,
    config::{ConnectionConfig, NameServerConfig, ResolverConfig},
    net::{DnsError, NetError, NoRecords, runtime::TokioRuntimeProvider},
    proto::{
        op::ResponseCode,
        rr::{Name, RData, RecordType},
    },
};

/// The most records of one answer: the records after it are dropped (a hostile zone cannot fill the memory).
pub const MAX_RECORDS: usize = 64;

/// The answer of one lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup<T> {
    /// A definitive answer with records.
    Records(T),
    /// A definitive answer with no record of the kind: NXDOMAIN or NODATA.
    NoRecords,
    /// No definitive answer: a time-out, SERVFAIL, or another failure. It changes no state.
    Failed,
}

/// The future of a lookup.
pub type DnsFuture<'a> = Pin<Box<dyn Future<Output = Lookup<Vec<String>>> + Send + 'a>>;

/// The DNS lookups of the router. Each name of a query and of an answer is in the normal form: ASCII lower case, with no
/// last dot.
pub trait DnsLookup: Send + Sync + 'static {
    /// The targets of the CNAME records of `name` (only the records of `name` itself, not of a later step of a chain).
    fn cname<'a>(&'a self, name: &'a str) -> DnsFuture<'a>;
    /// The texts of the TXT records of `name`: the strings of one record are joined.
    fn txt<'a>(&'a self, name: &'a str) -> DnsFuture<'a>;
    /// The exchanges of the MX records of `name`.
    fn mx<'a>(&'a self, name: &'a str) -> DnsFuture<'a>;
}

/// The normal form of a DNS name: ASCII lower case, with no last dot.
#[must_use]
pub fn normal_name(name: &str) -> String {
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}

/// The resolver of production: `hickory-resolver` on Tokio.
pub struct HickoryDns {
    resolver: TokioResolver,
}

impl std::fmt::Debug for HickoryDns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HickoryDns").finish_non_exhaustive()
    }
}

/// The error of [`HickoryDns::new`]: the system configuration cannot be read, or the resolver cannot be built. The text
/// is a code of the resolver; it names no host.
#[derive(Debug, thiserror::Error)]
#[error("the DNS resolver cannot start: {0}")]
pub struct DnsStartError(String);

impl HickoryDns {
    /// A resolver that asks `resolver` (UDP, then TCP), or the resolvers of the system configuration for `None`. It
    /// sends no query.
    ///
    /// # Errors
    /// [`DnsStartError`].
    pub fn new(resolver: Option<SocketAddr>) -> Result<HickoryDns, DnsStartError> {
        let builder = match resolver {
            None => TokioResolver::builder_tokio().map_err(|error| DnsStartError(error.as_metrics_label().to_string()))?,
            Some(server) => {
                let mut udp = ConnectionConfig::udp();
                udp.port = server.port();
                let mut tcp = ConnectionConfig::tcp();
                tcp.port = server.port();
                let config = ResolverConfig::from_name_servers(vec![NameServerConfig::new(server.ip(), true, vec![udp, tcp])]);
                TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
            }
        };
        let resolver = builder.build().map_err(|error| DnsStartError(error.as_metrics_label().to_string()))?;
        Ok(HickoryDns { resolver })
    }

    /// The answer of `name` for `kind`: the data of each record of `name` itself that `pick` takes.
    async fn lookup(&self, name: &str, kind: RecordType, pick: fn(&RData) -> Option<String>) -> Lookup<Vec<String>> {
        let normal = normal_name(name);
        if normal.is_empty() || !normal.is_ascii() {
            return Lookup::Failed;
        }
        // An absolute name: the search domains of the system configuration are never added.
        let Ok(query) = Name::from_ascii(format!("{normal}.")) else { return Lookup::Failed };
        match self.resolver.lookup(query, kind).await {
            Ok(lookup) => {
                let found: Vec<String> = lookup
                    .answers()
                    .iter()
                    .filter(|record| normal_name(&record.name.to_ascii()) == normal)
                    .filter_map(|record| pick(&record.data))
                    .take(MAX_RECORDS)
                    .collect();
                if found.is_empty() { Lookup::NoRecords } else { Lookup::Records(found) }
            }
            Err(error) => failure(&error),
        }
    }
}

/// The answer of a failed lookup: a "no records" answer with the response code NXDOMAIN, or NOERROR (NODATA), is
/// definitive; each other failure (SERVFAIL, REFUSED, a time-out, a "no records" error with another code) is not
/// (checklist 33).
fn failure(error: &NetError) -> Lookup<Vec<String>> {
    match error {
        NetError::Dns(DnsError::NoRecordsFound(NoRecords { response_code: ResponseCode::NXDomain | ResponseCode::NoError, .. })) => {
            Lookup::NoRecords
        }
        _ => Lookup::Failed,
    }
}

fn cname_of(data: &RData) -> Option<String> {
    match data {
        RData::CNAME(cname) => Some(normal_name(&cname.0.to_ascii())),
        _ => None,
    }
}

fn txt_of(data: &RData) -> Option<String> {
    match data {
        RData::TXT(txt) => Some(txt.txt_data.iter().map(|part| String::from_utf8_lossy(part)).collect()),
        _ => None,
    }
}

fn mx_of(data: &RData) -> Option<String> {
    match data {
        RData::MX(mx) => Some(normal_name(&mx.exchange.to_ascii())),
        _ => None,
    }
}

impl DnsLookup for HickoryDns {
    fn cname<'a>(&'a self, name: &'a str) -> DnsFuture<'a> {
        Box::pin(self.lookup(name, RecordType::CNAME, cname_of))
    }

    fn txt<'a>(&'a self, name: &'a str) -> DnsFuture<'a> {
        Box::pin(self.lookup(name, RecordType::TXT, txt_of))
    }

    fn mx<'a>(&'a self, name: &'a str) -> DnsFuture<'a> {
        Box::pin(self.lookup(name, RecordType::MX, mx_of))
    }
}

#[cfg(feature = "test-support")]
pub use fake::FakeDns;

#[cfg(feature = "test-support")]
mod fake {
    use std::{
        collections::BTreeMap,
        sync::{Mutex, PoisonError},
    };

    use tokio::sync::watch;

    use super::{DnsFuture, DnsLookup, Lookup, normal_name};

    /// The kind of a record of [`FakeDns`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Kind {
        Cname,
        Txt,
        Mx,
    }

    /// The answers of [`FakeDns`], by name and kind.
    type Table = BTreeMap<(String, Kind), Lookup<Vec<String>>>;

    /// The DNS of the tests (feature `test-support`): a table of answers by name and kind (no entry: NXDOMAIN, which is
    /// [`Lookup::NoRecords`]). While it is held ([`FakeDns::hold`]), each lookup waits, counted in
    /// [`FakeDns::in_flight`], until [`FakeDns::release`]; it then answers from the table of that time.
    #[derive(Debug)]
    pub struct FakeDns {
        table: Mutex<Table>,
        held: watch::Sender<bool>,
        in_flight: watch::Sender<usize>,
        asked: watch::Sender<u64>,
    }

    impl Default for FakeDns {
        fn default() -> FakeDns {
            FakeDns {
                table: Mutex::default(),
                held: watch::Sender::new(false),
                in_flight: watch::Sender::new(0),
                asked: watch::Sender::new(0),
            }
        }
    }

    /// The count of one lookup in flight; its drop counts it down.
    struct Flight<'a>(&'a watch::Sender<usize>);

    impl Drop for Flight<'_> {
        fn drop(&mut self) {
            self.0.send_modify(|count| *count = count.saturating_sub(1));
        }
    }

    impl FakeDns {
        /// An empty table, not held.
        #[must_use]
        pub fn new() -> FakeDns {
            FakeDns::default()
        }

        fn set(&self, name: &str, kind: Kind, answer: Lookup<Vec<String>>) {
            self.table.lock().unwrap_or_else(PoisonError::into_inner).insert((normal_name(name), kind), answer);
        }

        /// The answer of a CNAME lookup of `name`.
        pub fn set_cname(&self, name: &str, answer: Lookup<Vec<String>>) {
            self.set(name, Kind::Cname, answer);
        }

        /// The answer of a TXT lookup of `name`.
        pub fn set_txt(&self, name: &str, answer: Lookup<Vec<String>>) {
            self.set(name, Kind::Txt, answer);
        }

        /// The answer of an MX lookup of `name`.
        pub fn set_mx(&self, name: &str, answer: Lookup<Vec<String>>) {
            self.set(name, Kind::Mx, answer);
        }

        /// From now on each lookup waits until [`FakeDns::release`] (a lookup with no answer yet).
        pub fn hold(&self) {
            self.held.send_replace(true);
        }

        /// Ends the hold: each lookup that waits answers now.
        pub fn release(&self) {
            self.held.send_replace(false);
        }

        /// The count of lookups that wait in a hold now.
        #[must_use]
        pub fn in_flight(&self) -> usize {
            *self.in_flight.borrow()
        }

        /// Ends when at least `n` lookups wait in a hold.
        pub async fn in_flight_at_least(&self, n: usize) {
            let mut count = self.in_flight.subscribe();
            // The sender lives in `self`.
            let _ = count.wait_for(|count| *count >= n).await;
        }

        /// The count of lookups that came.
        #[must_use]
        pub fn asked(&self) -> u64 {
            *self.asked.borrow()
        }

        async fn answer(&self, name: &str, kind: Kind) -> Lookup<Vec<String>> {
            self.asked.send_modify(|count| *count += 1);
            let mut held = self.held.subscribe();
            if *held.borrow_and_update() {
                self.in_flight.send_modify(|count| *count += 1);
                let _flight = Flight(&self.in_flight);
                // The sender lives in `self`.
                let _ = held.wait_for(|held| !*held).await;
            }
            let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
            table.get(&(normal_name(name), kind)).cloned().unwrap_or(Lookup::NoRecords)
        }
    }

    impl DnsLookup for FakeDns {
        fn cname<'a>(&'a self, name: &'a str) -> DnsFuture<'a> {
            Box::pin(self.answer(name, Kind::Cname))
        }

        fn txt<'a>(&'a self, name: &'a str) -> DnsFuture<'a> {
            Box::pin(self.answer(name, Kind::Txt))
        }

        fn mx<'a>(&'a self, name: &'a str) -> DnsFuture<'a> {
            Box::pin(self.answer(name, Kind::Mx))
        }
    }
}

#[cfg(test)]
mod tests {
    use hickory_resolver::{
        net::{DnsError, NetError, NoRecords},
        proto::op::{Query, ResponseCode},
    };

    use super::{Lookup, failure};

    /// A "no records" error of the resolver with the response code `code`.
    fn no_records(code: ResponseCode) -> NetError {
        NetError::Dns(DnsError::NoRecordsFound(NoRecords::new(Query::default(), code)))
    }

    /// Checklist 33: only NXDOMAIN and NODATA (NOERROR with no answer) are a definitive "no"; SERVFAIL, REFUSED, a
    /// time-out and a "no records" error with another response code are not.
    #[test]
    fn only_nxdomain_and_nodata_are_no() {
        assert_eq!(failure(&no_records(ResponseCode::NXDomain)), Lookup::NoRecords);
        assert_eq!(failure(&no_records(ResponseCode::NoError)), Lookup::NoRecords);
        for code in [ResponseCode::ServFail, ResponseCode::Refused, ResponseCode::FormErr, ResponseCode::NotAuth] {
            assert_eq!(failure(&no_records(code)), Lookup::Failed, "no records with {code:?}");
            assert_eq!(failure(&NetError::Dns(DnsError::ResponseCode(code))), Lookup::Failed, "{code:?}");
        }
        assert_eq!(failure(&NetError::Timeout), Lookup::Failed);
        assert_eq!(failure(&NetError::ConnectionClosed), Lookup::Failed);
    }
}
