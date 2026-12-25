//! The DNS lookups of the package (spec 12.6). Each lookup goes through the trait [`Dns`]: production uses
//! [`HickoryDns`] (`hickory-resolver`, with the system resolvers or `dns.servers`); the tests use `FakeDns`, a fixed
//! table (feature `test-support`, plan ruling 33). No test sends a DNS query.
//!
//! Each answer holds at most [`MAX_RECORDS`] records, and each lookup of [`HickoryDns`] has the time limit of the
//! resolver (security checklist, T4). A query name has one normal form: lower case, with no last dot.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_packages::rust_package::PackageFuture;
use hickory_resolver::TokioResolver;
use hickory_resolver::config::{ConnectionConfig, NameServerConfig, ResolverConfig};
use hickory_resolver::lookup::Lookup;
use hickory_resolver::net::NetError;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::proto::dnssec::Proof;
use hickory_resolver::proto::rr::{Name, RData, Record, RecordType};

use crate::MailSettings;

/// The most records of one answer. The records after it are dropped (a hostile zone cannot fill the memory).
pub const MAX_RECORDS: usize = 64;

/// The future of a lookup.
pub type DnsFuture<'a, T> = PackageFuture<'a, Result<T, DnsError>>;

/// The failure of a lookup. The text is a code; it names no host.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DnsError {
    /// The name does not exist.
    #[error("nxdomain")]
    NxDomain,
    /// The name exists and has no record of the kind.
    #[error("no_records")]
    NoRecords,
    /// No answer came in the time limit.
    #[error("timeout")]
    Timeout,
    /// Another failure, with a code (`dns_failed`).
    #[error("dns_failed")]
    Failed(String),
}

/// An MX record. The exchange is in the normal form; `.` is a null MX (RFC 7505).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MxRecord {
    /// The preference: the lowest is tried first.
    pub preference: u16,
    /// The host of the exchange.
    pub exchange: String,
}

/// A TLSA record (RFC 6698).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsaRecord {
    /// The certificate usage.
    pub usage: u8,
    /// The selector.
    pub selector: u8,
    /// The matching type.
    pub matching: u8,
    /// The data of the association.
    pub data: Vec<u8>,
}

/// The TLSA records of a name, and whether DNSSEC validated each record of the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsaAnswer {
    /// The records.
    pub records: Vec<TlsaRecord>,
    /// True only when DNSSEC validation is on, each record of the answer is `Secure` (the CNAME and DNAME steps
    /// included, the RRSIG records excepted), and the answer has a TLSA record.
    pub secure: bool,
}

/// The DNS lookups of the package. An `Ok` answer has 1 to [`MAX_RECORDS`] records; no record is [`DnsError::NoRecords`].
///
/// A name is ASCII: an internationalized name is given in its punycode form (`xn--…`). A name that is not ASCII, an
/// empty name, a label of more than 63 octets and a name of more than 255 octets give `Failed("bad_name")` with no
/// query ([`is_lookup_name`]).
///
/// With DANE on, `Failed("dns_dnssec_bogus")` and `Failed("dns_nsec")` of a TLSA lookup are indeterminate: the delivery
/// is deferred (RFC 7672, section 2.2). Only [`DnsError::NxDomain`] and [`DnsError::NoRecords`] mean "no DANE".
pub trait Dns: Send + Sync + 'static {
    /// The MX records of `name`.
    fn mx(&self, name: &str) -> DnsFuture<'_, Vec<MxRecord>>;
    /// The IPv4 addresses of `name`.
    fn a(&self, name: &str) -> DnsFuture<'_, Vec<Ipv4Addr>>;
    /// The IPv6 addresses of `name`.
    fn aaaa(&self, name: &str) -> DnsFuture<'_, Vec<Ipv6Addr>>;
    /// The TXT records of `name`: the strings of each record are joined (RFC 7208, section 3.3).
    fn txt(&self, name: &str) -> DnsFuture<'_, Vec<String>>;
    /// The host names of `ip` (its PTR records), in the normal form.
    fn ptr(&self, ip: IpAddr) -> DnsFuture<'_, Vec<String>>;
    /// The TLSA records of `name` (`_25._tcp.<host>`).
    fn tlsa(&self, name: &str) -> DnsFuture<'_, TlsaAnswer>;
}

/// The normal form of a DNS name: ASCII lower case, with no last dot.
pub(crate) fn normal_name(name: &str) -> String {
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}

/// The normal form of a name of an answer: the root stays `.` (a null MX).
fn answer_name(name: &str) -> String {
    if name == "." { ".".to_string() } else { normal_name(name) }
}

/// At most [`MAX_RECORDS`] items; no item is [`DnsError::NoRecords`].
fn capped<T>(items: impl Iterator<Item = T>) -> Result<Vec<T>, DnsError> {
    let items: Vec<T> = items.take(MAX_RECORDS).collect();
    if items.is_empty() { Err(DnsError::NoRecords) } else { Ok(items) }
}

/// All the items, or `Failed("too_many")` when there are more than [`MAX_RECORDS`]: a TXT answer is not cut, because a
/// cut can drop the one record that counts (`v=spf1`, `v=DMARC1`). No item is [`DnsError::NoRecords`].
fn all_or_refused<T>(items: impl Iterator<Item = T>) -> Result<Vec<T>, DnsError> {
    let items: Vec<T> = items.take(MAX_RECORDS + 1).collect();
    if items.len() > MAX_RECORDS {
        return Err(DnsError::Failed("too_many".to_string()));
    }
    capped(items.into_iter())
}

/// The resolver of production: `hickory-resolver` on Tokio.
pub struct HickoryDns {
    resolver: TokioResolver,
    /// The time limit of one lookup: the query time-out of the resolver for each attempt.
    limit: Duration,
    /// DNSSEC validation is on (`outboundDane`).
    dane: bool,
}

impl std::fmt::Debug for HickoryDns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HickoryDns").field("limit", &self.limit).field("dane", &self.dane).finish_non_exhaustive()
    }
}

impl HickoryDns {
    /// A resolver that asks `servers` (UDP, then TCP), or the resolvers of the system configuration when `servers` is
    /// empty. With `dane`, the resolver validates each answer with DNSSEC (the root trust anchor of the crate). It sends
    /// no query.
    ///
    /// # Errors
    /// [`DnsError::Failed`] when the system configuration cannot be read or the resolver cannot be built.
    pub fn new(servers: &[SocketAddr], dane: bool) -> Result<HickoryDns, DnsError> {
        let mut builder = if servers.is_empty() {
            TokioResolver::builder_tokio().map_err(|error| failed(&error))?
        } else {
            let name_servers = servers
                .iter()
                .map(|server| {
                    let mut udp = ConnectionConfig::udp();
                    udp.port = server.port();
                    let mut tcp = ConnectionConfig::tcp();
                    tcp.port = server.port();
                    NameServerConfig::new(server.ip(), true, vec![udp, tcp])
                })
                .collect();
            TokioResolver::builder_with_config(ResolverConfig::from_name_servers(name_servers), TokioRuntimeProvider::default())
        };
        let options = builder.options_mut();
        options.validate = dane;
        let attempts = u32::try_from(options.attempts.max(1)).unwrap_or(u32::MAX);
        let limit = options.timeout.saturating_mul(attempts);
        let resolver = builder.build().map_err(|error| failed(&error))?;
        Ok(HickoryDns { resolver, limit, dane })
    }

    /// The answer of `name` for `kind`, in the time limit.
    async fn lookup(&self, name: Result<Name, DnsError>, kind: RecordType) -> Result<Lookup, DnsError> {
        let name = name?;
        match tokio::time::timeout(self.limit, self.resolver.lookup(name, kind)).await {
            Ok(Ok(lookup)) => Ok(lookup),
            Ok(Err(error)) => Err(dns_error(&error)),
            Err(_) => Err(DnsError::Timeout),
        }
    }
}

/// True when a [`Dns`] lookup of `name` sends a query: false for each name that gives `Failed("bad_name")`.
#[must_use]
pub fn is_lookup_name(name: &str) -> bool {
    absolute(name).is_ok()
}

/// The absolute name of a query: the search domains of the system configuration are never added.
fn absolute(name: &str) -> Result<Name, DnsError> {
    let name = normal_name(name);
    if name.is_empty() || !name.is_ascii() {
        return Err(DnsError::Failed("bad_name".to_string()));
    }
    Name::from_ascii(format!("{name}.")).map_err(|_| DnsError::Failed("bad_name".to_string()))
}

fn failed(error: &NetError) -> DnsError {
    DnsError::Failed(error.as_metrics_label().to_string())
}

/// The error of a failed lookup. The code names no host.
fn dns_error(error: &NetError) -> DnsError {
    if error.is_nx_domain() {
        DnsError::NxDomain
    } else if error.is_no_records_found() {
        DnsError::NoRecords
    } else if matches!(error, NetError::Timeout) {
        DnsError::Timeout
    } else {
        failed(error)
    }
}

impl Dns for HickoryDns {
    fn mx(&self, name: &str) -> DnsFuture<'_, Vec<MxRecord>> {
        let name = absolute(name);
        Box::pin(async move {
            let lookup = self.lookup(name, RecordType::MX).await?;
            capped(lookup.answers().iter().filter_map(|record| match &record.data {
                RData::MX(mx) => Some(MxRecord { preference: mx.preference, exchange: answer_name(&mx.exchange.to_ascii()) }),
                _ => None,
            }))
        })
    }

    fn a(&self, name: &str) -> DnsFuture<'_, Vec<Ipv4Addr>> {
        let name = absolute(name);
        Box::pin(async move {
            let lookup = self.lookup(name, RecordType::A).await?;
            capped(lookup.answers().iter().filter_map(|record| match &record.data {
                RData::A(a) => Some(a.0),
                _ => None,
            }))
        })
    }

    fn aaaa(&self, name: &str) -> DnsFuture<'_, Vec<Ipv6Addr>> {
        let name = absolute(name);
        Box::pin(async move {
            let lookup = self.lookup(name, RecordType::AAAA).await?;
            capped(lookup.answers().iter().filter_map(|record| match &record.data {
                RData::AAAA(aaaa) => Some(aaaa.0),
                _ => None,
            }))
        })
    }

    fn txt(&self, name: &str) -> DnsFuture<'_, Vec<String>> {
        let name = absolute(name);
        Box::pin(async move {
            let lookup = self.lookup(name, RecordType::TXT).await?;
            all_or_refused(lookup.answers().iter().filter_map(|record| match &record.data {
                RData::TXT(txt) => Some(txt.txt_data.iter().map(|part| String::from_utf8_lossy(part)).collect::<String>()),
                _ => None,
            }))
        })
    }

    fn ptr(&self, ip: IpAddr) -> DnsFuture<'_, Vec<String>> {
        Box::pin(async move {
            let lookup = self.lookup(Ok(Name::from(ip)), RecordType::PTR).await?;
            capped(lookup.answers().iter().filter_map(|record| match &record.data {
                RData::PTR(ptr) => Some(answer_name(&ptr.0.to_ascii())),
                _ => None,
            }))
        })
    }

    fn tlsa(&self, name: &str) -> DnsFuture<'_, TlsaAnswer> {
        let name = absolute(name);
        Box::pin(async move {
            let lookup = self.lookup(name, RecordType::TLSA).await?;
            let found = capped(lookup.answers().iter().filter_map(|record| match &record.data {
                RData::TLSA(tlsa) => Some(tlsa),
                _ => None,
            }))?;
            let secure = tlsa_secure(self.dane, lookup.answers());
            let records = found
                .into_iter()
                .map(|tlsa| TlsaRecord {
                    usage: u8::from(tlsa.cert_usage),
                    selector: u8::from(tlsa.selector),
                    matching: u8::from(tlsa.matching),
                    data: tlsa.cert_data.clone(),
                })
                .collect();
            Ok(TlsaAnswer { records, secure })
        })
    }
}

/// Whether a TLSA answer is secure for DANE (RFC 7672, section 2.2.3): DNSSEC validation is on, the answer has a TLSA
/// record, and each record of the answer (the CNAME steps of the chain too) is `Secure`. An RRSIG record has no proof of
/// its own and is not counted.
fn tlsa_secure(dane: bool, answers: &[Record]) -> bool {
    dane && answers.iter().any(|record| record.record_type() == RecordType::TLSA)
        && answers.iter().filter(|record| record.record_type() != RecordType::RRSIG).all(|record| record.proof == Proof::Secure)
}

/// The resolver of the package: the fake table of `FERROBASE_TEST_MAILPROTO_NET` under the feature `test-support` when
/// the variable is set (ruling 33), else [`HickoryDns`] with `dns.servers` (a server with no port gets port 53) and DNSSEC
/// validation when `outboundDane` is on.
///
/// # Errors
/// [`DnsError::Failed`] when the test file or a server cannot be read, or the resolver cannot be built.
pub(crate) fn dns_of(settings: &MailSettings) -> Result<Arc<dyn Dns>, DnsError> {
    #[cfg(feature = "test-support")]
    if let Some(net) = crate::testnet::TestNet::from_env() {
        let net = net.map_err(DnsError::Failed)?;
        return Ok(Arc::new(FakeDns::from_json(&net.dns).map_err(DnsError::Failed)?));
    }
    let servers = settings
        .dns_servers
        .iter()
        .flatten()
        .map(|server| {
            server
                .parse::<SocketAddr>()
                .or_else(|_| server.parse::<IpAddr>().map(|ip| SocketAddr::new(ip, 53)))
                .map_err(|_| DnsError::Failed("dns_servers".to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Arc::new(HickoryDns::new(&servers, settings.outbound_dane)?))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use hickory_resolver::proto::rr::rdata;
    use serde_json::json;

    use super::*;

    /// `dns_of` builds the resolver of `dns.servers`, with and without a port, with and without DANE. It sends no query.
    /// The test process does not set `FERROBASE_TEST_MAILPROTO_NET`, so this is the production path.
    #[tokio::test]
    async fn dns_of_reads_the_servers() {
        for dane in [false, true] {
            let map = BTreeMap::from([
                ("hostname".to_string(), Some(json!("mx.example.test"))),
                ("outbound".to_string(), Some(json!("direct"))),
                ("dns.servers".to_string(), Some(json!("192.0.2.53, [2001:db8::1]:5353"))),
                ("outboundDane".to_string(), Some(json!(dane))),
            ]);
            let settings = MailSettings::from_map(&map).expect("the settings");
            assert!(dns_of(&settings).is_ok(), "dane {dane}");
        }
    }

    /// The names that `HickoryDns` refuses with no query: an empty name, a name that is not ASCII, a label of 64
    /// octets, and a name of more than 255 octets. The twins: a label of 63 octets, a name of 253 octets, and
    /// underscore labels (`_dmarc`, `_domainkey`) are looked up.
    #[test]
    fn a_name_that_cannot_exist_is_not_looked_up() {
        let label63 = "a".repeat(63);
        let long = format!("{label63}.{label63}.{label63}.{}.test", "b".repeat(56));
        assert_eq!(long.len(), 253);
        for name in ["", "é.test", &format!("{}.test", "a".repeat(64)), &format!("c.{long}"), &format!("cc.{long}")] {
            assert!(!is_lookup_name(name), "{name}");
        }
        for name in [&format!("{label63}.test"), long.as_str(), "_dmarc.a.test", "s1._domainkey.a.test."] {
            assert!(is_lookup_name(name), "{name}");
        }
    }

    fn name(text: &str) -> Name {
        Name::from_ascii(text).expect("a name")
    }

    fn with_proof(mut record: Record, proof: Proof) -> Record {
        record.proof = proof;
        record
    }

    /// A CNAME step from the TLSA name to `_25._tcp.mx.other.test`.
    fn cname(proof: Proof) -> Record {
        let data = RData::CNAME(rdata::CNAME(name("_25._tcp.mx.other.test.")));
        with_proof(Record::from_rdata(name("_25._tcp.mx.example.test."), 300, data), proof)
    }

    fn tlsa(proof: Proof) -> Record {
        let data = RData::TLSA(rdata::TLSA::new(3.into(), 1.into(), 1.into(), vec![0x0a]));
        with_proof(Record::from_rdata(name("_25._tcp.mx.other.test."), 300, data), proof)
    }

    /// The signature of the TLSA set: an RRSIG has no proof of its own.
    fn rrsig() -> Record {
        with_proof(Record::update0(name("_25._tcp.mx.other.test."), 300, RecordType::RRSIG), Proof::Insecure)
    }

    /// N5 (DANE, RFC 7672 2.2.3): a TLSA answer is secure only when each step of the chain is secure. An insecure CNAME
    /// in front of a secure TLSA set is not secure; with DANE off nothing is secure; an empty answer is not secure. The
    /// twin: a secure CNAME and a secure TLSA set, with its RRSIG, are secure.
    #[test]
    fn a_tlsa_answer_is_secure_only_when_each_step_is() {
        assert!(!tlsa_secure(true, &[cname(Proof::Insecure), tlsa(Proof::Secure), rrsig()]), "an insecure CNAME");
        assert!(!tlsa_secure(true, &[cname(Proof::Secure), tlsa(Proof::Insecure)]), "an insecure TLSA set");
        assert!(!tlsa_secure(true, &[]), "an empty answer");
        assert!(!tlsa_secure(true, &[cname(Proof::Secure)]), "no TLSA record");
        assert!(!tlsa_secure(false, &[cname(Proof::Secure), tlsa(Proof::Secure)]), "DANE off");
        assert!(tlsa_secure(true, &[cname(Proof::Secure), tlsa(Proof::Secure), rrsig()]), "each step secure");
        assert!(tlsa_secure(true, &[tlsa(Proof::Secure)]), "a secure TLSA set");
    }
}

#[cfg(feature = "test-support")]
pub use fake::FakeDns;

#[cfg(feature = "test-support")]
mod fake {
    use std::collections::{BTreeMap, BTreeSet};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::sync::{Mutex, PoisonError};

    use serde_json::Value;
    use tokio::sync::watch;

    use super::{
        Dns, DnsError, DnsFuture, MxRecord, TlsaAnswer, TlsaRecord, all_or_refused, answer_name, capped, is_lookup_name, normal_name,
    };

    /// One answer of the table.
    #[derive(Debug, Clone)]
    enum Answer {
        Mx(Vec<MxRecord>),
        A(Vec<Ipv4Addr>),
        Aaaa(Vec<Ipv6Addr>),
        Txt(Vec<String>),
        Ptr(Vec<String>),
        Tlsa(Vec<TlsaRecord>, bool),
    }

    /// The DNS of the tests (feature `test-support`): a fixed table, with each query in a list.
    ///
    /// The JSON of the table: `{"mx": {"example.test": [[10, "mx.example.test"]]}, "a": {"<name>": ["192.0.2.1"]},
    /// "aaaa": {…}, "txt": {"<name>": ["v=spf1 -all"]}, "ptr": {"192.0.2.1": ["mx.example.test"]}, "tlsa": {"<name>":
    /// {"secure": true, "records": [[3, 1, 1, "<hex>"]]}}, "fail": {"<name>": "timeout"}}`. Each key is optional. A name
    /// with no entry is `NxDomain`; a name of the table with no entry of the kind, and an empty list, are `NoRecords`. A
    /// `fail` entry is the answer of each kind of the name: `timeout`, `nxdomain`, `no_records`, `failed`
    /// (`Failed("fake")`), `dnssec_bogus` (`Failed("dns_dnssec_bogus")`) or `nsec` (`Failed("dns_nsec")`).
    ///
    /// An A lookup of a name of [`FakeDns::hold_a`] waits until the test sends its answer.
    #[derive(Debug)]
    pub struct FakeDns {
        answers: BTreeMap<(&'static str, String), Answer>,
        fails: BTreeMap<String, DnsError>,
        held: BTreeMap<String, watch::Receiver<Option<Vec<Ipv4Addr>>>>,
        held_ptr: BTreeMap<IpAddr, watch::Receiver<Option<Vec<String>>>>,
        /// [`FakeDns::hold_first_a`]: the names whose next A lookup does not end.
        held_first: Mutex<BTreeSet<String>>,
        queries: Mutex<Vec<(String, String)>>,
    }

    impl FakeDns {
        /// The fake of `table`.
        ///
        /// # Errors
        /// The place of the first fault of the table (`mx.example.test: …`).
        pub fn from_json(table: &Value) -> Result<FakeDns, String> {
            let object = table.as_object().ok_or("the DNS table is not a JSON object")?;
            let mut answers = BTreeMap::new();
            let mut fails = BTreeMap::new();
            for (kind, entries) in object {
                let kind = KINDS
                    .iter()
                    .copied()
                    .find(|known| known == kind)
                    .ok_or_else(|| format!("{kind}: is not mx, a, aaaa, txt, ptr, tlsa or fail"))?;
                let entries = entries.as_object().ok_or_else(|| format!("{kind}: is not a JSON object"))?;
                for (name, value) in entries {
                    let at = |why: &str| format!("{kind}.{name}: {why}");
                    let key = match kind {
                        "ptr" => name.parse::<IpAddr>().map_err(|_| at("is not an IP address"))?.to_string(),
                        "fail" => {
                            let error =
                                fail_of(value).ok_or_else(|| at("is not timeout, nxdomain, no_records, failed, dnssec_bogus or nsec"))?;
                            fails.insert(normal_name(name), error);
                            continue;
                        }
                        _ => normal_name(name),
                    };
                    answers.insert((kind, key), answer_of(kind, value).map_err(at)?);
                }
            }
            Ok(FakeDns {
                answers,
                fails,
                held: BTreeMap::new(),
                held_ptr: BTreeMap::new(),
                held_first: Mutex::new(BTreeSet::new()),
                queries: Mutex::new(Vec::new()),
            })
        }

        /// Holds the PTR lookup of `ip`, as [`FakeDns::hold_a`] holds an A lookup.
        pub fn hold_ptr(&mut self, ip: IpAddr) -> watch::Sender<Option<Vec<String>>> {
            let (answer, held) = watch::channel(None);
            self.held_ptr.insert(ip, held);
            answer
        }

        /// Holds the A lookup of `name`: the lookup waits until the test sends `Some(addresses)` on the returned sender.
        /// A sender that the test keeps and never uses gives a lookup that never ends. A dropped sender with no answer
        /// gives `Failed("fake")`; an empty list gives `NoRecords`.
        pub fn hold_a(&mut self, name: &str) -> watch::Sender<Option<Vec<Ipv4Addr>>> {
            let (answer, held) = watch::channel(None);
            self.held.insert(normal_name(name), held);
            answer
        }

        /// Holds only the first A lookup of `name`: it never ends. Each later A lookup of `name` gets the answer of the
        /// table.
        pub fn hold_first_a(&mut self, name: &str) {
            self.held_first.lock().unwrap_or_else(PoisonError::into_inner).insert(normal_name(name));
        }

        /// Each query so far, in order: the kind (`mx`) and the name in the normal form (an IP address for `ptr`).
        #[must_use]
        pub fn queries(&self) -> Vec<(String, String)> {
            self.queries.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }

        /// The answer of `name` for `kind`, and the query in the list.
        fn answer(&self, kind: &'static str, name: String) -> Result<Answer, DnsError> {
            self.queries.lock().unwrap_or_else(PoisonError::into_inner).push((kind.to_string(), name.clone()));
            // The refusal of `HickoryDns`: a name that is not ASCII, empty, with a label over 63 octets or over 255
            // octets.
            if kind != "ptr" && !is_lookup_name(&name) {
                return Err(DnsError::Failed("bad_name".to_string()));
            }
            if let Some(error) = self.fails.get(&name) {
                return Err(error.clone());
            }
            if let Some(answer) = self.answers.get(&(kind, name.clone())) {
                return Ok(answer.clone());
            }
            if self.answers.keys().any(|(_, known)| *known == name) { Err(DnsError::NoRecords) } else { Err(DnsError::NxDomain) }
        }
    }

    /// The keys of the table.
    const KINDS: [&str; 7] = ["mx", "a", "aaaa", "txt", "ptr", "tlsa", "fail"];

    fn fail_of(value: &Value) -> Option<DnsError> {
        match value.as_str()? {
            "timeout" => Some(DnsError::Timeout),
            "nxdomain" => Some(DnsError::NxDomain),
            "no_records" => Some(DnsError::NoRecords),
            "failed" => Some(DnsError::Failed("fake".to_string())),
            // The two failures of a validating resolver (`outboundDane`, carry of mail-2): a bogus DNSSEC answer, and a
            // proof of absence that does not validate.
            "dnssec_bogus" => Some(DnsError::Failed("dns_dnssec_bogus".to_string())),
            "nsec" => Some(DnsError::Failed("dns_nsec".to_string())),
            _ => None,
        }
    }

    /// The items of a list of the table.
    fn items<T>(value: &Value, item: impl Fn(&Value) -> Option<T>, why: &'static str) -> Result<Vec<T>, &'static str> {
        value.as_array().ok_or("is not a list")?.iter().map(|value| item(value).ok_or(why)).collect()
    }

    fn text_of(value: &Value) -> Option<String> {
        value.as_str().map(str::to_string)
    }

    fn parsed<T: std::str::FromStr>(value: &Value) -> Option<T> {
        value.as_str().and_then(|text| text.parse().ok())
    }

    fn answer_of(kind: &str, value: &Value) -> Result<Answer, &'static str> {
        Ok(match kind {
            "mx" => Answer::Mx(items(value, mx_of, "has an item that is not [preference, exchange]")?),
            "a" => Answer::A(items(value, parsed, "has an item that is not an IPv4 address")?),
            "aaaa" => Answer::Aaaa(items(value, parsed, "has an item that is not an IPv6 address")?),
            "txt" => Answer::Txt(items(value, text_of, "has an item that is not a text")?),
            "ptr" => Answer::Ptr(items(value, |value| text_of(value).map(|name| answer_name(&name)), "has an item that is not a text")?),
            _ => {
                let secure = value.get("secure").and_then(Value::as_bool).ok_or("has no secure flag")?;
                let records = value.get("records").ok_or("has no records")?;
                Answer::Tlsa(items(records, tlsa_of, "has a record that is not [usage, selector, matching, hex]")?, secure)
            }
        })
    }

    fn mx_of(value: &Value) -> Option<MxRecord> {
        match value.as_array()?.as_slice() {
            [preference, exchange] => {
                Some(MxRecord { preference: u16::try_from(preference.as_u64()?).ok()?, exchange: answer_name(exchange.as_str()?) })
            }
            _ => None,
        }
    }

    fn tlsa_of(value: &Value) -> Option<TlsaRecord> {
        let byte = |value: &Value| u8::try_from(value.as_u64()?).ok();
        match value.as_array()?.as_slice() {
            [usage, selector, matching, data] => {
                Some(TlsaRecord { usage: byte(usage)?, selector: byte(selector)?, matching: byte(matching)?, data: hex(data.as_str()?)? })
            }
            _ => None,
        }
    }

    fn hex(text: &str) -> Option<Vec<u8>> {
        if !text.len().is_multiple_of(2) {
            return None;
        }
        (0..text.len()).step_by(2).map(|at| text.get(at..at + 2).and_then(|pair| u8::from_str_radix(pair, 16).ok())).collect()
    }

    impl FakeDns {
        fn lookup<T>(&self, kind: &'static str, name: String, pick: impl FnOnce(Answer) -> Option<Vec<T>>) -> Result<Vec<T>, DnsError> {
            let answer = self.answer(kind, name)?;
            let found = pick(answer).into_iter().flatten();
            if kind == "txt" { all_or_refused(found) } else { capped(found) }
        }
    }

    impl Dns for FakeDns {
        fn mx(&self, name: &str) -> DnsFuture<'_, Vec<MxRecord>> {
            let answer = self.lookup("mx", normal_name(name), |answer| if let Answer::Mx(found) = answer { Some(found) } else { None });
            Box::pin(std::future::ready(answer))
        }

        fn a(&self, name: &str) -> DnsFuture<'_, Vec<Ipv4Addr>> {
            let name = normal_name(name);
            if self.held_first.lock().unwrap_or_else(PoisonError::into_inner).remove(&name) {
                self.queries.lock().unwrap_or_else(PoisonError::into_inner).push(("a".to_string(), name));
                return Box::pin(std::future::pending());
            }
            if let Some(held) = self.held.get(&name) {
                self.queries.lock().unwrap_or_else(PoisonError::into_inner).push(("a".to_string(), name));
                let mut held = held.clone();
                return Box::pin(async move {
                    match held.wait_for(Option::is_some).await {
                        Ok(answer) => capped(answer.clone().into_iter().flatten()),
                        Err(_) => Err(DnsError::Failed("fake".to_string())),
                    }
                });
            }
            let answer = self.lookup("a", name, |answer| if let Answer::A(found) = answer { Some(found) } else { None });
            Box::pin(std::future::ready(answer))
        }

        fn aaaa(&self, name: &str) -> DnsFuture<'_, Vec<Ipv6Addr>> {
            let answer = self.lookup("aaaa", normal_name(name), |answer| if let Answer::Aaaa(found) = answer { Some(found) } else { None });
            Box::pin(std::future::ready(answer))
        }

        fn txt(&self, name: &str) -> DnsFuture<'_, Vec<String>> {
            let answer = self.lookup("txt", normal_name(name), |answer| if let Answer::Txt(found) = answer { Some(found) } else { None });
            Box::pin(std::future::ready(answer))
        }

        fn ptr(&self, ip: IpAddr) -> DnsFuture<'_, Vec<String>> {
            if let Some(held) = self.held_ptr.get(&ip) {
                self.queries.lock().unwrap_or_else(PoisonError::into_inner).push(("ptr".to_string(), ip.to_string()));
                let mut held = held.clone();
                return Box::pin(async move {
                    match held.wait_for(Option::is_some).await {
                        Ok(answer) => capped(answer.clone().into_iter().flatten()),
                        Err(_) => Err(DnsError::Failed("fake".to_string())),
                    }
                });
            }
            let answer = self.lookup("ptr", ip.to_string(), |answer| if let Answer::Ptr(found) = answer { Some(found) } else { None });
            Box::pin(std::future::ready(answer))
        }

        fn tlsa(&self, name: &str) -> DnsFuture<'_, TlsaAnswer> {
            let mut secure = false;
            let records = self.lookup("tlsa", normal_name(name), |answer| match answer {
                Answer::Tlsa(found, flag) => {
                    secure = flag;
                    Some(found)
                }
                _ => None,
            });
            Box::pin(std::future::ready(records.map(|records| TlsaAnswer { records, secure })))
        }
    }
}
