//! The auth checks of an inbound message (spec 12.4, plan mail-3 ruling 2): SPF, DKIM, DMARC, ARC and iprev of
//! `mail-auth`, with each DNS answer from the package's [`Dns`].
//!
//! `mail-auth` reads a DNS answer from the caches that the caller gives it (`Parameters::with_cache`) before it asks its
//! own resolver. [`DnsBridge::prepare`] does the lookups of the checks through [`Dns`] and puts each answer in a
//! [`MessageCache`] of one message: one for SPF and iprev, one for the DKIM and ARC keys, one for DMARC (a name can hold
//! a record of each kind). Each check gets its caches from [`DnsBridge::parameters`]. The resolver of `mail-auth` has
//! no name server, no hosts file and no search domain, so a lookup that the caches do not hold opens no socket: it
//! fails as `DnsError::Resolver("no connections available")`, which each check reads as `temperror` (plan B1). The
//! one exception: `hickory-resolver` answers the special-use names (`localhost.`, `*.localhost.`, `127.in-addr.arpa`,
//! `::1`, `.invalid`, `.onion`) itself, with no network, so an A, AAAA or PTR miss of such a name gets that answer
//! (a loopback address or NXDOMAIN) in place of the resolver error.
//!
//! The walk of [`DnsBridge::prepare`] follows the logic of `mail-auth` 0.17.3: the SPF terms of RFC 7208 (at most 10
//! lookups, section 4.6.4; at most 10 MX hosts), the `<s>._domainkey.<d>` keys of DKIM and ARC and the ATPS record
//! of a third-party signature, the DMARC tree walk (`_dmarc.<name>` for each name from the domain up to its last label,
//! at most 8) of the From domain and of each identity that can align with it, the PTR names of the client and their
//! addresses. A lookup that the walk does not do is a cache miss, which gives `temperror`. A `temperror` is not a safe
//! result: the DMARC action does not follow it (security C41), so the walk must give each check every answer it
//! reads.
//!
//! The map of a [`Dns`] answer (ruling 2): `Ok` is the record; `NxDomain` and `NoRecords` are a negative answer (no
//! record); `Timeout` and each `Failed(_)` are a lookup failure, which gives `temperror` for SPF, DKIM, DMARC and iprev.
//! A TXT failure is in the cache as `DnsError::Resolver(<code>)`. The other caches of `mail-auth` hold only a record or
//! a negative answer, so an A, AAAA, MX or PTR failure stays out of the cache: the check asks the resolver with no name
//! server, and that is the `temperror`. A name that cannot exist (a label over 63 octets, a name over 255 octets) is
//! not looked up: a TXT name is `Error::Parse` in the cache, and another name stays out of the cache, where the parse
//! of `mail-auth` gives `Error::Parse`. That is `permerror`, the result of `mail-auth` itself.

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use data_encoding::BASE32_NOPAD;
use mail_auth::dkim::{AtpsRecord, DkimError, DomainKey, Signature, VerifySignature};
use mail_auth::dmarc::verify::DmarcParameters;
use mail_auth::dmarc::{DmarcRecord, Policy, Psd};
use mail_auth::dns::{ToFqdn, TxtRecordParser};
use mail_auth::hickory_resolver::config::{ResolveHosts, ResolverConfig, ResolverOpts};
use mail_auth::hickory_resolver::proto::op::ResponseCode;
use mail_auth::hickory_resolver::proto::rr::Name;
use mail_auth::spf::verify::SpfParameters;
use mail_auth::spf::{Mechanism, SpfRecord, Variables};
use mail_auth::{
    ArcOutput, AuthenticatedMessage, DkimOutput, DmarcOutput, DnsCache, DnssecStatus, Error, MessageAuthenticator, Mx, Negative,
    Parameters, RecordSet, ResolverCache, TxtRecord,
};

use bytes::Bytes;
use sha2::{Digest as _, Sha256};

use crate::dns::{Dns, DnsError, is_lookup_name};
use crate::instance::MailInstance;
use crate::smtp::Envelope;
use crate::store::parse::{MAX_FROM_DOMAINS, ParsedMessage, a_label};

/// The most `_domainkey` names of the ARC sets of one message that the bridge looks up (a chain of 50 sets has 51
/// names). Each later name is a negative answer with the code `Refused` (no lookup): the ARC check is `permerror`,
/// never `temperror`. The DKIM keys need no limit of their own: the parse of `mail-auth` keeps at most 16 signatures.
pub const MAX_ARC_KEYS: usize = 10;

/// The most [`Dns`] lookups of one [`DnsBridge`] (one message). [`DnsBridge::prepare`] sends them in this order:
/// 1. The DMARC tree walk (at most 8) and the `np` A lookup of the From domain.
/// 2. When the SPF identity (MAIL FROM, or HELO for a null sender) can align with the From domain: its DMARC walk (at
///    most 8, only when it is not the From domain) and its SPF walk. The sender chooses only the name below the
///    organizational domain, not the records.
/// 3. The keys of the DKIM signatures that can align (one each, at most 16; the sender chooses the selectors), the
///    ATPS record of a valid key whose `atps=` is a From domain, and the DMARC walk of a signing domain with a valid key
///    or a failed key lookup.
/// 4. The lookups that the sender chooses: the other keys, the ARC keys, SPF of an identity that cannot align, SPF of
///    the HELO name, and iprev.
///
/// Thus no lookup that the sender chooses comes before the From domain's DMARC record or its aligned SPF walk: the
/// order holds for each value of the limit. After the limit, each lookup is not sent and stays out of the caches, so
/// its check is `temperror`. A hostile message (16 signatures, two SPF records of 10 `mx` terms with 10 hosts each)
/// needs about 250 lookups. Cost: a From domain whose own records need more than the limit (for example more than 8
/// `mx` terms of 10 hosts in its SPF record) can get `temperror` for SPF, and then for its DKIM keys, which come after.
pub const MAX_LOOKUPS: usize = 100;

/// The most DKIM signatures of one message that are checked (spec 12.4). The bridge looks up the keys of the first 10
/// signatures only (in message order), and [`AuthResults::check`] gives each later signature as `neutral`; DMARC reads
/// the first 10 only.
pub const MAX_DKIM_CHECKED: usize = 10;

/// The most entries of [`AuthResults::dkim`]: the signatures that `mail-auth` keeps (16), then the fields that it
/// could not parse. A sender cannot make the stored results or the header grow with more fields.
const MAX_DKIM_LISTED: usize = 16;

/// The most octets of one property value of [`AuthResults::header`] (a domain, a selector), as it is written (with its
/// quotes and escapes). A longer value is cut (no DNS name is longer than 253 octets), so the longest line of the field
/// (a DKIM result with `header.d` and `header.s`) is less than the 998 octets of RFC 5322 2.1.1.
pub const MAX_PVALUE: usize = 255;

/// The time budget of the auth checks of one message (one deadline from the start of [`AuthResults::check`]). It
/// covers the lookups of [`DnsBridge::prepare`] and the checks, which read only the filled caches and send no lookup.
/// At the deadline, a lookup that has not ended is a time-out, and the lookups after it are not sent: each such check
/// is `temperror` (a cause of `temperror` besides a failed lookup). The lookups of the From domain and of its aligned
/// identities come first ([`MAX_LOOKUPS`]), so a slow lookup that the sender chooses (an unaligned name on the sender's
/// own servers) can make only the later checks `temperror`, not the DMARC result of the From domain. 30 s holds the
/// 100 lookups of a message when each answers in less than 0.3 s; each lookup of `HickoryDns` also has its own limit.
pub const AUTH_DEADLINE: Duration = Duration::from_secs(30);

/// The time budget of the PTR-based lookups of the SPF walks of one message (B-I2 of the final review): the PTR of the
/// client for the `ptr` term and the `%{p}` macro, and the A or AAAA lookups of the PTR names that they validate. The
/// budget starts at the first such lookup and holds for all of them. The client address and its reverse zone belong to
/// the sender, so without it, held PTR answers could use [`AUTH_DEADLINE`], and the later terms of the From domain's
/// SPF record would be `temperror`. After the budget, a PTR-based lookup is not sent and stays out of the caches: a
/// DNS error of `ptr` fails to match (RFC 7208 5.5), and `%{p}` becomes `unknown` (RFC 7208 7.3), never `temperror`.
/// The cost: a correct `ptr` match whose lookups take more than 5 s fails to match (`ptr` is "SHOULD NOT be used").
pub const PTR_BUDGET: Duration = Duration::from_secs(5);

/// The most lookups of one SPF check (RFC 7208, section 4.6.4), as `mail-auth` counts them.
const SPF_LOOKUPS: u32 = 10;

/// The most MX hosts of one `mx` term (RFC 7208, section 4.6.4), and the most PTR names (section 5.5).
const SPF_HOSTS: usize = 10;

/// The most ARC sets that `mail-auth` checks (RFC 8617, section 4.2.1).
const ARC_SETS: usize = 50;

/// The longest DMARC tree walk (DMARCbis): the first name, then at most 7 names of the last labels.
const DMARC_WALK: usize = 8;

/// The counts of one [`DnsBridge::prepare`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrepareCount {
    /// The lookups sent to [`Dns`].
    pub lookups: usize,
    /// The lookups that failed (`Timeout` or `Failed(_)`); a negative answer is not a failure.
    pub failures: usize,
    /// The lookups not sent because the message reached [`MAX_LOOKUPS`].
    pub over_limit: usize,
    /// The lookups not sent because the deadline of the message ([`DnsBridge::set_deadline`]) passed.
    pub late: usize,
}

/// One cache of `mail-auth`, filled only by [`DnsBridge`]. The checks read it; they do not write it.
pub struct FilledCache<K, V> {
    map: HashMap<K, V>,
    /// The reads that found no entry: each one asked the resolver with no name server.
    misses: AtomicUsize,
}

/// The count of the entries and of the misses (a parsed TXT record of `mail-auth` has no `Debug` form).
impl<K, V> std::fmt::Debug for FilledCache<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilledCache").field("entries", &self.map.len()).field("misses", &self.misses.load(Ordering::Relaxed)).finish()
    }
}

impl<K, V> Default for FilledCache<K, V> {
    fn default() -> Self {
        FilledCache { map: HashMap::new(), misses: AtomicUsize::new(0) }
    }
}

impl<K: Hash + Eq, V: Clone> ResolverCache<K, V> for FilledCache<K, V> {
    fn get<Q>(&self, name: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let found = self.map.get(name).cloned();
        if found.is_none() {
            self.misses.fetch_add(1, Ordering::Relaxed);
        }
        found
    }

    /// The checks never remove an entry: the caches of one message keep each answer of the bridge.
    fn remove<Q>(&self, _name: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        None
    }

    /// `mail-auth` writes an answer of its own resolver here. That resolver has no name server, so no answer comes; an
    /// entry is written only by the bridge, from [`Dns`].
    fn insert(&self, _key: K, _value: V, _valid_until: Instant) {}
}

/// An A, AAAA, MX or PTR answer as `mail-auth` keeps it.
type Answer<T> = Result<RecordSet<T>, Negative>;

/// The caches of one message: the TXT, MX, A, AAAA and PTR answers of [`DnsBridge::prepare`].
#[derive(Debug, Default)]
pub struct MessageCache {
    txt: FilledCache<Box<str>, TxtRecord>,
    mx: FilledCache<Box<str>, Answer<Mx>>,
    ipv4: FilledCache<Box<str>, Answer<Ipv4Addr>>,
    ipv6: FilledCache<Box<str>, Answer<Ipv6Addr>>,
    ptr: FilledCache<IpAddr, Answer<Box<str>>>,
}

impl MessageCache {
    /// The reads of the checks that found no entry, in all the caches (each one asked the resolver with no name server).
    #[must_use]
    pub fn misses(&self) -> usize {
        [&self.txt.misses, &self.mx.misses, &self.ipv4.misses, &self.ipv6.misses, &self.ptr.misses]
            .iter()
            .map(|misses| misses.load(Ordering::Relaxed))
            .sum()
    }
}

impl DnsCache for MessageCache {
    type Txt = FilledCache<Box<str>, TxtRecord>;
    type Mx = FilledCache<Box<str>, Answer<Mx>>;
    type Ipv4 = FilledCache<Box<str>, Answer<Ipv4Addr>>;
    type Ipv6 = FilledCache<Box<str>, Answer<Ipv6Addr>>;
    type Ptr = FilledCache<IpAddr, Answer<Box<str>>>;

    fn txt(&self) -> Option<&Self::Txt> {
        Some(&self.txt)
    }

    fn mx(&self) -> Option<&Self::Mx> {
        Some(&self.mx)
    }

    fn ipv4(&self) -> Option<&Self::Ipv4> {
        Some(&self.ipv4)
    }

    fn ipv6(&self) -> Option<&Self::Ipv6> {
        Some(&self.ipv6)
    }

    fn ptr(&self) -> Option<&Self::Ptr> {
        Some(&self.ptr)
    }
}

/// A check of `mail-auth`, for [`DnsBridge::parameters`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthCheck {
    /// `verify_spf` and `check_host`.
    Spf,
    /// `verify_dkim`.
    Dkim,
    /// `verify_arc`.
    Arc,
    /// `verify_dmarc`.
    Dmarc,
    /// `verify_iprev`.
    Iprev,
}

/// The caches of one kind of TXT record. `mail-auth` keeps one parsed record for each name, of the kind that its check
/// asks, and a read of another kind is a miss (`temperror`). A name can hold records of two kinds (a MAIL FROM domain
/// `_dmarc.<domain>` names a DMARC record), so each kind has its own caches and no read meets another kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    /// SPF records, and the MX, A, AAAA and PTR answers of SPF and iprev.
    Spf,
    /// The `_domainkey` keys of DKIM and ARC.
    Keys,
    /// The DMARC records, and the A answer of the `np` policy.
    Dmarc,
}

impl Target {
    /// The kind of a TXT record of these caches, but for the ATPS record of a key ([`Kind::Atps`]).
    fn kind(self) -> Kind {
        match self {
            Target::Spf => Kind::Spf,
            Target::Keys => Kind::Key,
            Target::Dmarc => Kind::Dmarc,
        }
    }
}

/// The kind of a parsed TXT record, as the check of `mail-auth` reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Spf,
    Key,
    Dmarc,
    /// The ATPS record of a third-party DKIM signature (RFC 6541), in the caches of the keys: the DKIM check reads it.
    Atps,
}

impl Kind {
    fn parse(self, records: &[Vec<u8>]) -> TxtRecord {
        match self {
            // RFC 7208 4.5: more than one SPF record is `permerror`. `mail-auth` 0.17.3 takes the first record that
            // parses, so the bridge gives `Error::Parse`, which its check gives as `permerror`.
            Kind::Spf if records.iter().filter(|record| is_spf_record(record)).count() > 1 => TxtRecord::Error(Error::Parse),
            Kind::Spf => TxtRecord::from(SpfRecord::parse_records(records)),
            Kind::Key => TxtRecord::from(DomainKey::parse_records(records)),
            Kind::Dmarc => TxtRecord::from(DmarcRecord::parse_records(records)),
            Kind::Atps => TxtRecord::from(AtpsRecord::parse_records(records)),
        }
    }
}

/// True when `record` is an SPF record (RFC 7208 4.5): it starts with the version section `v=spf1` (case is ignored),
/// and an SP or the end of the record follows.
fn is_spf_record(record: &[u8]) -> bool {
    record.get(..6).is_some_and(|version| version.eq_ignore_ascii_case(b"v=spf1")) && matches!(record.get(6), None | Some(b' '))
}

/// The kind of a lookup that failed and stays out of the cache, so that the walk does not send it again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum FailedLookup {
    Mx(Box<str>),
    A(Box<str>),
    Aaaa(Box<str>),
    Ptr(IpAddr),
}

/// Fills the caches of `mail-auth` for one message from the package's [`Dns`].
pub struct DnsBridge {
    dns: Arc<dyn Dns>,
    authenticator: MessageAuthenticator,
    spf: MessageCache,
    keys: MessageCache,
    dmarc: MessageCache,
    /// The caches that the next fill writes.
    target: Target,
    failed: HashSet<FailedLookup>,
    count: PrepareCount,
    /// After this time no lookup is sent, and a lookup that has not ended is a time-out ([`DnsBridge::set_deadline`]).
    deadline: Option<tokio::time::Instant>,
    /// [`DnsBridge::from_policy`].
    from_policy: DmarcPolicy,
    /// [`DnsBridge::from_policy_unknown`].
    from_policy_unknown: bool,
    /// [`DnsBridge::set_from_domains`].
    from_domains: Vec<String>,
    /// The end of the [`PTR_BUDGET`] of this message, from its first PTR-based lookup.
    ptr_deadline: Option<tokio::time::Instant>,
    /// True while the SPF walk sends a PTR-based lookup: the lookup then also has the [`PTR_BUDGET`].
    in_ptr: bool,
}

impl std::fmt::Debug for DnsBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DnsBridge").field("count", &self.count).finish_non_exhaustive()
    }
}

impl DnsBridge {
    /// A bridge with empty caches. Its resolver has no name server, does not read the hosts file and adds no search
    /// domain; building it sends no query.
    ///
    /// # Errors
    /// [`DnsError::Failed`] when `hickory-resolver` cannot build the resolver.
    pub fn new(dns: Arc<dyn Dns>) -> Result<DnsBridge, DnsError> {
        let mut options = ResolverOpts::default();
        options.use_hosts_file = ResolveHosts::Never;
        let authenticator = MessageAuthenticator::new(ResolverConfig::from_name_servers(Vec::new()), options)
            .map_err(|error| DnsError::Failed(error.as_metrics_label().to_string()))?;
        Ok(DnsBridge {
            dns,
            authenticator,
            spf: MessageCache::default(),
            keys: MessageCache::default(),
            dmarc: MessageCache::default(),
            target: Target::Spf,
            failed: HashSet::new(),
            count: PrepareCount::default(),
            deadline: None,
            from_policy: DmarcPolicy::None,
            from_policy_unknown: false,
            from_domains: Vec::new(),
            ptr_deadline: None,
            in_ptr: false,
        })
    }

    /// The deadline of the next lookup: the deadline of the message, and in a PTR-based part of the SPF walk also the
    /// end of the [`PTR_BUDGET`], the earlier of the two.
    fn lookup_deadline(&self) -> Option<tokio::time::Instant> {
        match (self.deadline, self.ptr_deadline.filter(|_| self.in_ptr)) {
            (Some(deadline), Some(ptr)) => Some(deadline.min(ptr)),
            (deadline, ptr) => deadline.or(ptr),
        }
    }

    /// True when the [`PTR_BUDGET`] cut the lookup that just ended: a PTR-based part of the walk, and the budget ended
    /// before the deadline of the message. Such a failure does not go into `failed`, so a later term of the same name
    /// that is not PTR-based sends its own lookup under the deadline of the message (B-I2 of the final re-review).
    fn ptr_cut(&self) -> bool {
        self.in_ptr
            && self
                .ptr_deadline
                .is_some_and(|ptr| tokio::time::Instant::now() >= ptr && self.deadline.is_none_or(|deadline| ptr < deadline))
    }

    /// Starts a PTR-based part of the SPF walk; the first one starts the [`PTR_BUDGET`].
    fn enter_ptr(&mut self) {
        self.in_ptr = true;
        if self.ptr_deadline.is_none() {
            self.ptr_deadline = Some(tokio::time::Instant::now() + PTR_BUDGET);
        }
    }

    /// The deadline of the lookups of this bridge (the time budget of one message, [`AUTH_DEADLINE`]). At and after
    /// `deadline` no lookup is sent (counted in [`PrepareCount::late`]), and a lookup that has not ended at `deadline`
    /// is a time-out. Each such lookup stays out of the caches, so its check is `temperror`. The order of
    /// [`MAX_LOOKUPS`] holds: a slow lookup that the sender chooses comes after the lookups of the From domain. With no
    /// deadline (the default) only the limit of each [`Dns`] lookup applies.
    pub fn set_deadline(&mut self, deadline: tokio::time::Instant) {
        self.deadline = Some(deadline);
    }

    /// The PTR name of `ip` whose forward records of the SPF caches hold `ip`: the name that `verify_iprev` of
    /// `mail-auth` confirmed (it reads the first two names of the PTR answer). With no last dot. No lookup.
    #[must_use]
    pub fn confirmed_name(&self, ip: IpAddr) -> Option<String> {
        let Some(Ok(names)) = self.spf.ptr.map.get(&ip) else {
            return None;
        };
        names
            .records
            .iter()
            .take(2)
            .find(|name| match ip {
                IpAddr::V4(v4) => matches!(self.spf.ipv4.map.get(*name), Some(Ok(set)) if set.records.contains(&v4)),
                IpAddr::V6(v6) => matches!(self.spf.ipv6.map.get(*name), Some(Ok(set)) if set.records.contains(&v6)),
            })
            .map(|name| name.strip_suffix('.').unwrap_or(name).to_string())
    }

    /// The caches of the next fill.
    fn cache(&mut self) -> &mut MessageCache {
        match self.target {
            Target::Spf => &mut self.spf,
            Target::Keys => &mut self.keys,
            Target::Dmarc => &mut self.dmarc,
        }
    }

    /// The lookups of SPF (RFC 7208 terms, at most 10), DKIM keys, DMARC (and the organizational domain), ARC keys and
    /// iprev, for one message. `from_domain` is the domain of `ParsedMessage::from_address` of the one parse (ruling
    /// 28); `_dmarc` is looked up for it. `helo` and `mail_from` are as SMTP gave them (`mail_from` empty for a null
    /// sender). The SPF walk evaluates a macro with an empty host domain (`%{r}`, use [`DnsBridge::spf_parameters`]) and
    /// the time of the walk (`%{t}`).
    ///
    /// The order of the lookups and their limit are those of [`MAX_LOOKUPS`]. The counts are those of this call. Call
    /// `prepare` one time for each bridge, for one message: the limit counts each lookup of the bridge, so a second
    /// call has only what the first call left.
    pub async fn prepare(&mut self, client: IpAddr, helo: &str, mail_from: &str, from_domain: &str, raw: &[u8]) -> PrepareCount {
        let before = self.count;
        let message = AuthenticatedMessage::parse(raw);
        let from = a_label(from_domain);
        let mail_from_domain = spf_domain(mail_from, helo);
        let spf_ip = spf_address(client);
        // `mail-auth` can read a `From` that the parse of the index skipped (B-I1 of the final review: more fields than
        // the limit of `mail-parser`). Its domains join the From domains, so the kept policy covers each From domain
        // that a check can read.
        let authors: &[String] = message.as_ref().map_or(&[], AuthenticatedMessage::from_addresses);
        self.add_from_domains(authors);

        // First the lookups of the From domain and of the identities that can align with it. The sender does not
        // choose their records, so the limit cannot cut them to make the DMARC result `temperror`.
        let author_org = self.walk_from(&from).await;
        let aligns = |domain: &str| author_org.as_deref().is_some_and(|org| can_align(domain, &from, org));
        // The SPF identity of DMARC (MAIL FROM, or HELO for a null sender) comes before each signature: the sender
        // chooses the selectors and the count of the signatures, but not the SPF record of an aligned domain.
        let mail_from_aligns = aligns(&a_label(mail_from_domain));
        if mail_from_aligns {
            let domain = a_label(mail_from_domain);
            if domain != from {
                self.target = Target::Dmarc;
                self.walk_dmarc(&domain, false).await;
            }
            self.target = Target::Spf;
            self.walk_spf(spf_ip, mail_from_domain, mail_from, helo).await;
        }
        let mut signatures: Vec<&Signature> =
            message.iter().flat_map(AuthenticatedMessage::dkim_signatures).map(|signature| &signature.header).collect();
        // The signatures after the first `MAX_DKIM_CHECKED` are not checked (spec 12.4): their keys are not looked up.
        let unchecked = signatures.split_off(signatures.len().min(MAX_DKIM_CHECKED));
        for signature in signatures.iter().filter(|signature| aligns(&a_label(&signature.d))) {
            let key = self.fill_signature(signature, authors).await;
            // `mail-auth` reads the organizational domain of a DKIM domain only for a pass or a `temperror`.
            let can_pass = matches!(key, TxtRecord::DomainKey(_) | TxtRecord::Error(Error::Dns(mail_auth::DnsError::Resolver(_))));
            let domain = a_label(&signature.d);
            if can_pass && domain != from {
                self.target = Target::Dmarc;
                self.walk_dmarc(&domain, false).await;
            }
        }

        // Then the lookups that the sender chooses, until the limit.
        for signature in signatures.iter().filter(|signature| !aligns(&a_label(&signature.d))) {
            self.fill_signature(signature, authors).await;
        }
        if let Some(message) = &message {
            self.fill_arc_keys(message).await;
        }
        // A key name of an unchecked signature is a negative answer with no lookup (`Refused`), so its check is a
        // `permerror` that [`AuthResults::check`] gives as `neutral`. A name that a checked signature or an ARC set
        // also names keeps its key.
        self.target = Target::Keys;
        for signature in unchecked {
            let key = fqdn(&signature.domain_key());
            self.cache().txt.map.entry(key).or_insert_with(|| TxtRecord::Error(not_found(ResponseCode::Refused)));
        }
        self.target = Target::Spf;
        if !mail_from_aligns {
            self.walk_spf(spf_ip, mail_from_domain, mail_from, helo).await;
        }
        self.walk_spf(spf_ip, helo, "", helo).await;
        self.fill_ptr_names(client, client).await;
        if spf_ip != client {
            self.fill_ptr_names(spf_ip, spf_ip).await;
        }

        PrepareCount {
            lookups: self.count.lookups - before.lookups,
            failures: self.count.failures - before.failures,
            over_limit: self.count.over_limit - before.over_limit,
            late: self.count.late - before.late,
        }
    }

    /// The `mail-auth` resolver that reads only the filled caches. Give each check [`DnsBridge::parameters`].
    #[must_use]
    pub fn resolver(&self) -> &MessageAuthenticator {
        &self.authenticator
    }

    /// The input of the SPF check of the MAIL FROM identity (`SpfParameters::mail_from`), with the caches of SPF. The host
    /// domain (`%{r}`) is empty, as in the walk of [`DnsBridge::prepare`]; give the same `client`, `helo` and
    /// `mail_from` as to `prepare`.
    #[must_use]
    pub fn spf_parameters<'a>(
        &'a self,
        client: IpAddr,
        helo: &'a str,
        mail_from: &'a str,
    ) -> Parameters<'a, SpfParameters<'a>, MessageCache> {
        self.parameters(AuthCheck::Spf, SpfParameters::mail_from(client, helo, "", mail_from))
    }

    /// The input of the check `check` of `mail-auth`, with the filled caches of that check.
    #[must_use]
    pub fn parameters<T>(&self, check: AuthCheck, input: T) -> Parameters<'_, T, MessageCache> {
        let cache = match check {
            AuthCheck::Spf | AuthCheck::Iprev => &self.spf,
            AuthCheck::Dkim | AuthCheck::Arc => &self.keys,
            AuthCheck::Dmarc => &self.dmarc,
        };
        Parameters::new(input).with_cache(cache)
    }

    /// The reads of the checks that found no entry in the caches: each one asked the resolver with no name server.
    #[must_use]
    pub fn misses(&self) -> usize {
        self.spf.misses() + self.keys.misses() + self.dmarc.misses()
    }

    /// The key of one DKIM signature (the parse of `mail-auth` keeps at most 16 signatures), and its ATPS record (RFC
    /// 6541) when it has a key and an `atps=` equal to the domain of an address of `authors` (the `From` addresses of
    /// the parse; the condition of `mail-auth`, `dkim/verify.rs`). Gives the key record.
    async fn fill_signature(&mut self, signature: &Signature, authors: &[String]) -> TxtRecord {
        self.target = Target::Keys;
        let key = self.fill_txt(&signature.domain_key()).await;
        let atps = signature
            .atps
            .as_ref()
            .filter(|atps| authors.iter().any(|author| author.rsplit_once('@').is_some_and(|(_, domain)| domain == atps.as_str())));
        if let (TxtRecord::DomainKey(_), Some(atps)) = (&key, atps) {
            // The name of `mail-auth`: `d=`, or its hash in base32 (`atpsh=`), then `._atps.<atps>`.
            let mut name = match &signature.atpsh {
                Some(algorithm) => BASE32_NOPAD.encode(algorithm.hash(signature.d.as_bytes()).as_ref()),
                None => signature.d.clone(),
            };
            name.push_str("._atps.");
            name.push_str(atps);
            name.push('.');
            self.fill_txt_as(&name, Kind::Atps).await;
        }
        key
    }

    /// The keys of the ARC sets (at most [`MAX_ARC_KEYS`] names).
    async fn fill_arc_keys(&mut self, message: &AuthenticatedMessage<'_>) {
        self.target = Target::Keys;
        let signatures = message.arc_message_signatures();
        let seals = message.arc_seals();
        if !(1..=ARC_SETS).contains(&signatures.len()) || seals.len() != signatures.len() {
            // `mail-auth` gives the ARC result of a broken chain with no lookup.
            return;
        }
        let names =
            signatures.last().map(|last| last.header.domain_key()).into_iter().chain(seals.iter().map(|seal| seal.header.domain_key()));
        let mut looked_up = HashSet::new();
        for name in names {
            let key = fqdn(&name);
            if looked_up.contains(&key) {
                continue;
            }
            if looked_up.len() < MAX_ARC_KEYS {
                looked_up.insert(key);
                self.fill_txt(&name).await;
            } else {
                // The limit of the ARC keys: no lookup, and a negative answer, so that the ARC check is `permerror`. A
                // name that a DKIM signature also names keeps its key.
                self.cache().txt.map.entry(key).or_insert_with(|| TxtRecord::Error(not_found(ResponseCode::Refused)));
            }
        }
    }

    /// The DMARC policy of the From domains of the last [`DnsBridge::prepare`]: the strongest policy (`reject` over
    /// `quarantine` over `none`) of the index domain and of each domain of [`DnsBridge::set_from_domains`]. The
    /// policy of one domain is the one that `verify_dmarc` of `mail-auth` selects from its DMARC tree walk (`p=`, `sp=`
    /// or `np=`, lowered by `t=y`); a name of the walk that cannot exist counts as no record, so the walk goes on to
    /// the parents. `none` when no walk found a record (or each stopped at an error), and before `prepare`. No lookup.
    ///
    /// [`AuthResults::check`] gives this policy with a [`DmarcCause`]: when `mail-auth` reads another From domain than
    /// the index, its own DMARC output has no policy of the index domain.
    #[must_use]
    pub fn from_policy(&self) -> DmarcPolicy {
        self.from_policy
    }

    /// True when the DMARC tree walk of the From domain stopped at an error (a failed lookup): its policy is not known.
    #[must_use]
    pub fn from_policy_unknown(&self) -> bool {
        self.from_policy_unknown
    }

    /// The domains of all `From` fields of the one parse ([`ParsedMessage::from_domains`]). [`DnsBridge::prepare`]
    /// looks up the DMARC policy of each one first, with the index domain, for [`DnsBridge::from_policy`].
    pub fn set_from_domains(&mut self, domains: &[String]) {
        self.from_domains = domains.iter().map(|domain| a_label(domain)).collect();
    }

    /// Adds the domain of each address of `authors` (the `From` addresses that `mail-auth` read) to the From domains,
    /// in A-label form, each one time, until there are [`MAX_FROM_DOMAINS`]: so a sender cannot add lookups with more.
    /// Two domains are already the cause `two_domains`.
    fn add_from_domains(&mut self, authors: &[String]) {
        for address in authors {
            if self.from_domains.len() >= MAX_FROM_DOMAINS {
                return;
            }
            let Some((_, domain)) = address.rsplit_once('@') else { continue };
            let domain = a_label(domain);
            if !domain.is_empty() && !self.from_domains.contains(&domain) {
                self.from_domains.push(domain);
            }
        }
    }

    /// The number of different From domains: those of [`DnsBridge::set_from_domains`], those that `mail-auth` read
    /// (after [`DnsBridge::prepare`]), and the index domain `from` when it is not empty. More than one is a From of
    /// more than one domain (ruling 28).
    #[must_use]
    pub fn from_domain_count(&self, from: &str) -> usize {
        let from = a_label(from);
        let mut domains: HashSet<&str> = self.from_domains.iter().map(String::as_str).collect();
        if !from.is_empty() {
            domains.insert(&from);
        }
        domains.len()
    }

    /// The DMARC tree walk of the From domain `from` (A-label form) and its A records, then the policy walk of each
    /// other From domain, and the policy of [`DnsBridge::from_policy`]. Gives the organizational domain of `from`
    /// (`None` when DMARC does not apply).
    async fn walk_from(&mut self, from: &str) -> Option<String> {
        let walk = self.walk_dmarc(from, false).await;
        let org = walk.as_deref().and_then(|walk| organizational_domain(walk, from));
        // A walk that stopped at an error: the policy of the From domain is not known (C41).
        self.from_policy_unknown = walk.is_none();
        let mut policy = self.domain_policy(from, walk).await;
        for domain in self.from_domains.clone() {
            if domain != from {
                policy = policy.max(self.domain_policy(&domain, None).await);
            }
        }
        self.from_policy = policy;
        org
    }

    /// The DMARC policy of `domain` (A-label form), from `walk` (the walk of `mail-auth`), or, when that is `None`,
    /// from a policy walk that counts a name that cannot exist as no record. Looks up the A records of `domain` (the
    /// `np` policy, DMARCbis: `mail-auth` asks them for the From domain); a domain that cannot exist does not exist.
    async fn domain_policy(&mut self, domain: &str, walk: Option<Vec<(String, Arc<DmarcRecord>)>>) -> DmarcPolicy {
        let walk = match walk {
            Some(walk) => Some(walk),
            None => self.walk_dmarc(domain, true).await,
        };
        self.target = Target::Dmarc;
        self.fill_a(domain).await;
        let key = fqdn(domain);
        let exists = match self.dmarc.ipv4.map.get(&key) {
            Some(Ok(_)) => Some(true),
            Some(Err(negative)) => Some(negative.code != ResponseCode::NXDomain),
            None if !can_exist(&key) => Some(false),
            None => None,
        };
        walk.as_deref().map_or(DmarcPolicy::None, |walk| policy_of(walk, domain, exists))
    }

    /// The DMARC tree walk of `domain` as `mail-auth` does it (into the DMARC caches): the records found, from the
    /// longest name, or `None` when the walk stops at an error (the check then gives that error). With `skip_bad`, a
    /// name that cannot exist (`Error::Parse`, no lookup) is no record and the walk goes on: the policy walk of
    /// [`DnsBridge::from_policy`], so that a sender cannot hide the policy of a parent behind a bad label.
    async fn walk_dmarc(&mut self, domain: &str, skip_bad: bool) -> Option<Vec<(String, Arc<DmarcRecord>)>> {
        self.target = Target::Dmarc;
        let mut found = Vec::new();
        for name in dmarc_walk(domain) {
            match self.fill_txt(&format!("_dmarc.{name}.")).await {
                TxtRecord::Dmarc(record) => {
                    let stop = matches!(record.psd, Psd::Yes | Psd::No);
                    found.push((name, record));
                    if stop {
                        break;
                    }
                }
                TxtRecord::Error(Error::Dns(mail_auth::DnsError::RecordNotFound(_) | mail_auth::DnsError::InvalidRecordType)) => {}
                TxtRecord::Error(Error::Parse) if skip_bad => {}
                _ => return None,
            }
        }
        Some(found)
    }

    /// One more lookup, when the message has not reached [`MAX_LOOKUPS`] or its deadline.
    fn take_lookup(&mut self) -> bool {
        if self.lookup_deadline().is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
            self.count.late += 1;
            return false;
        }
        if self.count.lookups >= MAX_LOOKUPS {
            self.count.over_limit += 1;
            return false;
        }
        self.count.lookups += 1;
        true
    }

    /// The TXT record of `name`, parsed as the kind of the target caches. A name of the caches keeps its record.
    async fn fill_txt(&mut self, name: &str) -> TxtRecord {
        let kind = self.target.kind();
        self.fill_txt_as(name, kind).await
    }

    /// The TXT record of `name`, parsed as `kind`, in the target caches. A name of the caches keeps its record. A name
    /// that cannot exist is `Error::Parse` with no lookup, the result of `mail-auth` itself. Over the limit, the name
    /// stays out of the caches: the check reads the resolver with no name server (`temperror`).
    async fn fill_txt_as(&mut self, name: &str, kind: Kind) -> TxtRecord {
        let key = fqdn(name);
        if let Some(record) = self.cache().txt.map.get(&key).cloned() {
            return record;
        }
        if !can_exist(&key) {
            self.cache().txt.map.insert(key, TxtRecord::Error(Error::Parse));
            return TxtRecord::Error(Error::Parse);
        }
        if !self.take_lookup() {
            return TxtRecord::Error(Error::Dns(mail_auth::DnsError::Resolver("over_limit".to_string())));
        }
        let record = match within(self.lookup_deadline(), self.dns.txt(&dns_name(&key))).await {
            Ok(texts) => kind.parse(&texts.into_iter().map(String::into_bytes).collect::<Vec<_>>()),
            Err(DnsError::NxDomain) => TxtRecord::Error(not_found(ResponseCode::NXDomain)),
            Err(DnsError::NoRecords) => TxtRecord::Error(not_found(ResponseCode::NoError)),
            Err(DnsError::Timeout) => self.failure("timeout"),
            Err(DnsError::Failed(code)) => self.failure(&code),
        };
        self.cache().txt.map.insert(key, record.clone());
        record
    }

    /// A TXT lookup that failed: a resolver error, which each check reads as `temperror`.
    fn failure(&mut self, code: &str) -> TxtRecord {
        self.count.failures += 1;
        TxtRecord::Error(Error::Dns(mail_auth::DnsError::Resolver(code.to_string())))
    }

    /// The SPF record of `name`, when the name has one that parses.
    async fn fill_spf(&mut self, name: &str) -> Option<Arc<SpfRecord>> {
        match self.fill_txt(name).await {
            TxtRecord::Spf(record) => Some(record),
            _ => None,
        }
    }

    /// The answer of one A, AAAA, MX or PTR lookup, as `mail-auth` keeps it, or `None` for a failure (counted, and kept
    /// out of the cache).
    fn answer<T>(&mut self, lookup: Result<Vec<T>, DnsError>) -> Option<Answer<T>> {
        match lookup {
            Ok(records) => Some(Ok(RecordSet { records: Arc::from(records), dnssec_status: DnssecStatus::Indeterminate })),
            Err(DnsError::NxDomain) => Some(Err(Negative { code: ResponseCode::NXDomain })),
            Err(DnsError::NoRecords) => Some(Err(Negative { code: ResponseCode::NoError })),
            Err(DnsError::Timeout | DnsError::Failed(_)) => {
                self.count.failures += 1;
                None
            }
        }
    }

    /// The A records of `name`; the addresses, when the lookup gave some.
    async fn fill_a(&mut self, name: &str) -> Vec<Ipv4Addr> {
        let key = fqdn(name);
        if key.as_ref() == "." {
            // The root has no address. `mail-auth` asks it for a null MX (RFC 7505); the answer is NODATA with no lookup.
            self.cache().ipv4.map.insert(key, Err(Negative { code: ResponseCode::NoError }));
            return Vec::new();
        }
        // A name that cannot exist stays out of the caches: `mail-auth` itself gives `Error::Parse` for it, with no query.
        if can_exist(&key)
            && !self.cache().ipv4.map.contains_key(&key)
            && !self.failed.contains(&FailedLookup::A(key.clone()))
            && self.take_lookup()
        {
            let lookup = within(self.lookup_deadline(), self.dns.a(&dns_name(&key))).await;
            match self.answer(lookup) {
                Some(answer) => {
                    self.cache().ipv4.map.insert(key.clone(), answer);
                }
                None if self.ptr_cut() => {}
                None => {
                    self.failed.insert(FailedLookup::A(key.clone()));
                }
            }
        }
        match self.cache().ipv4.map.get(&key) {
            Some(Ok(set)) => set.records.to_vec(),
            _ => Vec::new(),
        }
    }

    /// The AAAA records of `name`; the addresses, when the lookup gave some.
    async fn fill_aaaa(&mut self, name: &str) -> Vec<Ipv6Addr> {
        let key = fqdn(name);
        if key.as_ref() == "." {
            self.cache().ipv6.map.insert(key, Err(Negative { code: ResponseCode::NoError }));
            return Vec::new();
        }
        if can_exist(&key)
            && !self.cache().ipv6.map.contains_key(&key)
            && !self.failed.contains(&FailedLookup::Aaaa(key.clone()))
            && self.take_lookup()
        {
            let lookup = within(self.lookup_deadline(), self.dns.aaaa(&dns_name(&key))).await;
            match self.answer(lookup) {
                Some(answer) => {
                    self.cache().ipv6.map.insert(key.clone(), answer);
                }
                None if self.ptr_cut() => {}
                None => {
                    self.failed.insert(FailedLookup::Aaaa(key.clone()));
                }
            }
        }
        match self.cache().ipv6.map.get(&key) {
            Some(Ok(set)) => set.records.to_vec(),
            _ => Vec::new(),
        }
    }

    /// The addresses of `name` of the family of `ip` (A for IPv4, AAAA for IPv6), as `mail-auth` asks them. True when
    /// one of them is `ip`.
    async fn fill_addresses(&mut self, name: &str, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(ip) => self.fill_a(name).await.contains(&ip),
            IpAddr::V6(ip) => self.fill_aaaa(name).await.contains(&ip),
        }
    }

    /// The MX hosts of `name`, as `mail-auth` keeps them: in the order of preference, each with a last dot.
    async fn fill_mx(&mut self, name: &str) -> Vec<Box<str>> {
        let key = fqdn(name);
        if can_exist(&key)
            && !self.cache().mx.map.contains_key(&key)
            && !self.failed.contains(&FailedLookup::Mx(key.clone()))
            && self.take_lookup()
        {
            let lookup = within(self.lookup_deadline(), self.dns.mx(&dns_name(&key))).await.map(group_mx);
            match self.answer(lookup) {
                Some(answer) => {
                    self.cache().mx.map.insert(key.clone(), answer);
                }
                None => {
                    self.failed.insert(FailedLookup::Mx(key.clone()));
                }
            }
        }
        match self.cache().mx.map.get(&key) {
            Some(Ok(set)) => set.records.iter().flat_map(|mx| mx.exchanges.iter().cloned()).collect(),
            _ => Vec::new(),
        }
    }

    /// The PTR names of `ip`, each with a last dot, as `mail-auth` keeps them.
    async fn fill_ptr(&mut self, ip: IpAddr) -> Vec<Box<str>> {
        if !self.cache().ptr.map.contains_key(&ip) && !self.failed.contains(&FailedLookup::Ptr(ip)) && self.take_lookup() {
            let lookup = within(self.lookup_deadline(), self.dns.ptr(ip))
                .await
                .map(|names| names.into_iter().filter(|name| name != ".").map(|name| fqdn(&name)).collect::<Vec<_>>());
            match self.answer(lookup) {
                Some(answer) => {
                    self.cache().ptr.map.insert(ip, answer);
                }
                None => {
                    self.failed.insert(FailedLookup::Ptr(ip));
                }
            }
        }
        match self.cache().ptr.map.get(&ip) {
            Some(Ok(set)) => set.records.to_vec(),
            _ => Vec::new(),
        }
    }

    /// The PTR names of `ptr_ip` and the addresses of each (at most 10, RFC 7208 section 5.5) of the family of
    /// `address`: iprev and the SPF `ptr` term and `%{p}` macro.
    async fn fill_ptr_names(&mut self, ptr_ip: IpAddr, address: IpAddr) {
        for name in self.fill_ptr(ptr_ip).await.into_iter().take(SPF_HOSTS) {
            self.fill_addresses(&name, address).await;
        }
    }

    /// The `%{p}` macro of `mail-auth` (RFC 7208, section 7.3): the PTR name of `ip` that has `ip` as an address, the
    /// name `domain` or one of its subdomains first, else `unknown`.
    async fn validated_domain(&mut self, ip: IpAddr, domain: &str) -> Vec<u8> {
        let domain = domain.strip_suffix('.').unwrap_or(domain);
        let mut validated: Option<(String, PtrRank)> = None;
        for record in self.fill_ptr(ip).await.into_iter().take(SPF_HOSTS) {
            let name = record.strip_suffix('.').unwrap_or(&record).to_string();
            let rank = PtrRank::new(&name, domain);
            if validated.as_ref().is_some_and(|(_, best)| *best <= rank) {
                continue;
            }
            if self.fill_addresses(&record, ip).await {
                validated = Some((name, rank));
                if rank == PtrRank::Domain {
                    break;
                }
            }
        }
        validated.map_or_else(|| b"unknown".to_vec(), |(name, _)| name.into_bytes())
    }

    /// The lookups of one SPF check of `mail-auth` (`check_host`, RFC 7208 section 4): the record of `domain`, then each
    /// term in order, an `include` record in place, then the `redirect`. The walk stops where the check stops: at the
    /// lookup limit, at a record that cannot be followed, and after an `all` term. It does not stop at a term that
    /// matches, so it can look up more than the check reads; never less. `sender` empty is `postmaster@<domain>`.
    async fn walk_spf(&mut self, ip: IpAddr, domain: &str, sender: &str, helo: &str) {
        if !is_valid_domain(domain) {
            return;
        }
        let postmaster = format!("postmaster@{domain}");
        let sender = if sender.is_empty() { postmaster.as_str() } else { sender };
        let mut vars = Variables::new();
        vars.set_ip(&ip);
        vars.set_sender(sender.as_bytes().to_vec());
        vars.set_domain(domain.as_bytes().to_vec());
        vars.set_host_domain(Vec::new());
        vars.set_helo_domain(helo.as_bytes().to_vec());

        let mut lookups = 1;
        let mut can_lookup = move || {
            let allowed = lookups <= SPF_LOOKUPS;
            if allowed {
                lookups += 1;
            }
            allowed
        };
        let Some(mut record) = self.fill_spf(domain).await else {
            return;
        };
        let mut domain = domain.to_string();
        let mut stack: Vec<(Arc<SpfRecord>, usize, String)> = Vec::new();
        let mut position = 0;
        let mut has_p = false;
        loop {
            let mut ended = false;
            while let Some(directive) = record.directives.get(position) {
                position += 1;
                if !has_p && directive.mechanism.needs_ptr() {
                    if !can_lookup() {
                        return;
                    }
                    self.enter_ptr();
                    vars.set_validated_domain(self.validated_domain(ip, &domain).await);
                    self.in_ptr = false;
                    has_p = true;
                }
                match &directive.mechanism {
                    Mechanism::All => {
                        ended = true;
                        break;
                    }
                    Mechanism::Ip4 { .. } | Mechanism::Ip6 { .. } => {}
                    Mechanism::A { macro_string, .. } => {
                        if !can_lookup() {
                            return;
                        }
                        let name = macro_string.eval(&vars, &domain, true).into_owned();
                        self.fill_addresses(&name, ip).await;
                    }
                    Mechanism::Mx { macro_string, .. } => {
                        if !can_lookup() {
                            return;
                        }
                        let name = macro_string.eval(&vars, &domain, true).into_owned();
                        for exchange in self.fill_mx(&name).await.into_iter().take(SPF_HOSTS) {
                            self.fill_addresses(&exchange, ip).await;
                        }
                    }
                    Mechanism::Include { macro_string } => {
                        if !can_lookup() {
                            return;
                        }
                        let name = macro_string.eval(&vars, &domain, true).into_owned();
                        let Some(included) = self.fill_spf(&name).await else {
                            return;
                        };
                        stack.push((std::mem::replace(&mut record, included), position, std::mem::replace(&mut domain, name)));
                        vars.set_domain(domain.as_bytes().to_vec());
                        position = 0;
                    }
                    Mechanism::Ptr { .. } => {
                        if !can_lookup() {
                            return;
                        }
                        self.enter_ptr();
                        self.fill_ptr_names(ip, ip).await;
                        self.in_ptr = false;
                    }
                    Mechanism::Exists { macro_string } => {
                        if !can_lookup() {
                            return;
                        }
                        let name = macro_string.eval(&vars, &domain, true).into_owned();
                        self.fill_a(&name).await;
                        self.fill_aaaa(&name).await;
                    }
                }
            }
            if !ended && let Some(redirect) = record.redirect.clone() {
                if !can_lookup() {
                    return;
                }
                if !has_p && redirect.needs_ptr() {
                    if !can_lookup() {
                        return;
                    }
                    self.enter_ptr();
                    vars.set_validated_domain(self.validated_domain(ip, &domain).await);
                    self.in_ptr = false;
                    has_p = true;
                }
                let name = redirect.eval(&vars, &domain, true).into_owned();
                let Some(next) = self.fill_spf(&name).await else {
                    return;
                };
                record = next;
                domain = name;
                vars.set_domain(domain.as_bytes().to_vec());
                position = 0;
                continue;
            }
            let Some((parent, at, parent_domain)) = stack.pop() else {
                return;
            };
            record = parent;
            position = at;
            domain = parent_domain;
            vars.set_domain(domain.as_bytes().to_vec());
        }
    }
}

/// The result of one check, as RFC 8601 names it (the stored `result` of spec 12.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthResult {
    /// `pass`.
    Pass,
    /// `fail`.
    Fail,
    /// `softfail` (SPF only).
    SoftFail,
    /// `neutral` (SPF, and a DKIM signature that was not checked).
    Neutral,
    /// `none`: no record, no signature or no ARC set.
    None,
    /// `temperror`: a lookup failed, or the time budget ([`AUTH_DEADLINE`]) ended first.
    TempError,
    /// `permerror`.
    PermError,
}

impl AuthResult {
    /// The RFC 8601 name of the result.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            AuthResult::Pass => "pass",
            AuthResult::Fail => "fail",
            AuthResult::SoftFail => "softfail",
            AuthResult::Neutral => "neutral",
            AuthResult::None => "none",
            AuthResult::TempError => "temperror",
            AuthResult::PermError => "permerror",
        }
    }
}

/// The SPF result of the MAIL FROM identity, or of the HELO identity for a null sender.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpfResult {
    /// The result.
    pub result: AuthResult,
    /// The checked domain: the domain of MAIL FROM, or the HELO name.
    pub domain: String,
}

/// The result of one DKIM signature.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DkimResult {
    /// The result: `neutral` for a signature after the first [`MAX_DKIM_CHECKED`], and `permerror` for a field that
    /// `mail-auth` could not parse.
    pub result: AuthResult,
    /// The `d=` of the signature (empty for a field that `mail-auth` could not parse).
    pub domain: String,
    /// The `s=` of the signature (empty for a field that `mail-auth` could not parse).
    pub selector: String,
}

/// The DMARC policy that applies to the From domain (`p=`, `sp=` or `np=`, lowered by `t=y`).
/// The order is the strength: `none` < `quarantine` < `reject`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DmarcPolicy {
    /// `none`, or no record.
    None,
    /// `quarantine`.
    Quarantine,
    /// `reject`.
    Reject,
}

impl DmarcPolicy {
    /// The name of the policy.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            DmarcPolicy::None => "none",
            DmarcPolicy::Quarantine => "quarantine",
            DmarcPolicy::Reject => "reject",
        }
    }
}

/// The identities that gave an aligned pass for DMARC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Aligned {
    /// SPF only.
    Spf,
    /// DKIM only.
    Dkim,
    /// SPF and DKIM.
    Both,
    /// Neither.
    None,
}

/// Why the DMARC action does not apply to a DMARC `fail` (ruling 15; the built-in filter sets it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DmarcOverride {
    /// An ARC `pass` whose newest sealer is in `arcTrustedSealers`.
    Arc,
}

/// Why the DMARC check of `mail-auth` gave no result for the From domain of the index (ruling 28). The DMARC action
/// (Task 8, B3) treats a result with a cause as a `fail` with its `policy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DmarcCause {
    /// `mail-auth` read another From domain than the index, or none, and the From fields have one domain: a mailbox
    /// that it refuses (a local part with a special, a domain with a last dot, a mailbox with no address), an IDN that
    /// it maps in another way, or a From that the index does not see (after the header limit). The result is
    /// `permerror`.
    From,
    /// A step of the checks did not end (a panic in `mail-auth`, a stop of the runtime). The result is `temperror`.
    Internal,
    /// The `From` fields of the one parse have more than one domain ([`ParsedMessage::from_domains`]), in one field or
    /// in two. The result is `permerror`, and the policy is the strongest policy of those domains. The DMARC action
    /// rejects it (ruling 28).
    #[serde(rename = "two_domains")]
    TwoDomains,
}

/// The DMARC result of the From domain of the index (ruling 28).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DmarcResult {
    /// The result. `permerror` when the From domain of `mail-auth` differs from the From domain of the index.
    pub result: AuthResult,
    /// The policy that applies. With a [`DmarcCause`], the policy of the DMARC record of the index domain (or of its
    /// organizational domain), from the lookups of [`DnsBridge::prepare`]; `none` when it has no record or the
    /// lookup failed.
    pub policy: DmarcPolicy,
    /// The From domain of the index (the domain of `ParsedMessage::from_address`; empty when the index has no From).
    pub domain: String,
    /// The identities with an aligned pass.
    pub aligned: Aligned,
    /// Why `mail-auth` gave no result for the index domain; `None` when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<DmarcCause>,
    /// The ARC override; [`AuthResults::check`] never sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#override: Option<DmarcOverride>,
    /// True for a `temperror` when the DMARC lookups of the From domain failed, so its policy is not known. The
    /// built-in filter then answers `451 4.7.1` (security C41).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub policy_unknown: bool,
}

/// The ARC result (read only: the package does not seal).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ArcResult {
    /// `pass`, `fail` or `none` (RFC 8617, section 4.4), or `temperror` when a key lookup failed.
    pub result: AuthResult,
    /// The `d=` of each ARC set of a chain that passed, newest first, in lower case; empty for another result.
    pub sealers: Vec<String>,
}

/// The iprev result of the client (RFC 8601, section 3).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IprevResult {
    /// `pass`, `fail` (also for no PTR name, RFC 8601 2.7.3), `temperror` or `permerror`.
    pub result: AuthResult,
    /// The PTR name whose forward records hold the client, with no last dot; only for `pass`.
    pub name: Option<String>,
}

/// The auth results of one inbound message (spec 12.4): the `auth` field of each index row (spec 9.4) and the
/// `Authentication-Results` field of the trace block. The JSON form is stored: a change of a field name is a change of
/// a stored format.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AuthResults {
    /// SPF.
    pub spf: SpfResult,
    /// DKIM: one entry for each signature, at most [`MAX_DKIM_CHECKED`] checked; the rest `neutral`.
    pub dkim: Vec<DkimResult>,
    /// DMARC.
    pub dmarc: DmarcResult,
    /// ARC.
    pub arc: ArcResult,
    /// iprev.
    pub iprev: IprevResult,
}

impl AuthResults {
    /// The checks of one message with the resolver of `inst` and the budget [`AUTH_DEADLINE`]. `raw` is
    /// `Prepared::stripped` and `parsed` its one parse (ruling 28): the DMARC From domain is the domain of
    /// `parsed.from_address`.
    pub async fn check(inst: &MailInstance, envelope: &Envelope, raw: &Bytes, parsed: &ParsedMessage) -> AuthResults {
        AuthResults::check_with(Arc::clone(&inst.dns), envelope, raw, parsed, AUTH_DEADLINE).await
    }

    /// [`AuthResults::check`] with the resolver `dns` and the time budget `budget`. For the tests, and for a caller
    /// that sets its own budget; [`AuthResults::check`] is the call of the session. The budget starts at the call,
    /// before step 1. A budget that does not fit in an [`tokio::time::Instant`] is no budget: only the limit of each
    /// lookup applies.
    ///
    /// The steps: (1) on a blocking thread, the parse of `mail-auth` finds the end of the header section; (2) on this
    /// task, [`DnsBridge::prepare`] reads the header section only (no body hash) and does the lookups until the
    /// deadline; (3) on a blocking thread, the checks hash the body and verify the signatures from the filled caches,
    /// with no lookup. The header section of step 2 is the one that `mail-auth` parses in step 3, so each name that a
    /// check reads was filled. A step that does not end (a panic, a stop of the runtime) gives `temperror` for each
    /// check, and DMARC has the cause [`DmarcCause::Internal`] and the policy of the From domain of the index (step 1
    /// then does the DMARC lookups of that domain only).
    pub async fn check_with(dns: Arc<dyn Dns>, envelope: &Envelope, raw: &Bytes, parsed: &ParsedMessage, budget: Duration) -> AuthResults {
        AuthResults::check_signed_with(dns, "", envelope, raw, parsed, budget).await.0
    }

    /// [`AuthResults::check`], and the signature key of the dedupe of the inbound path (Task 11 carry 2, R-MAIL-2; fix
    /// round 1, M2): the `b=` value, in base64, of the first checked DKIM signature that passes, whose `d=` is the From
    /// domain of the index or a subdomain of it, that has no `l=` and whose `h=` covers `Message-ID` and `From`; then
    /// `:` and the SHA-256 (lower-case hex) of the header block of `raw`. `None` when no signature is so: such a message
    /// is never a duplicate. The hash of the header block makes a copy with an added unsigned field a different key, so
    /// a replay of a signed message with such a field cannot hide the clean message. `id` is the transaction id of the
    /// message, for the log line of a check that did not run.
    pub async fn check_signed(
        inst: &MailInstance,
        id: &str,
        envelope: &Envelope,
        raw: &Bytes,
        parsed: &ParsedMessage,
    ) -> (AuthResults, Option<String>) {
        AuthResults::check_signed_with(Arc::clone(&inst.dns), id, envelope, raw, parsed, AUTH_DEADLINE).await
    }

    /// [`AuthResults::check_signed`] with the resolver `dns` and the time budget `budget` (see
    /// [`AuthResults::check_with`]). A check that does not end has no signature key.
    pub async fn check_signed_with(
        dns: Arc<dyn Dns>,
        id: &str,
        envelope: &Envelope,
        raw: &Bytes,
        parsed: &ParsedMessage,
        budget: Duration,
    ) -> (AuthResults, Option<String>) {
        let deadline = tokio::time::Instant::now().checked_add(budget);
        let from_domain = index_from_domain(parsed);
        let failed = |code: &str, policy: DmarcPolicy| {
            log_auth_failed(id, code);
            (AuthResults::unchecked(envelope, &from_domain, policy), None)
        };
        let Ok(mut bridge) = DnsBridge::new(dns) else {
            return failed("resolver", DmarcPolicy::None);
        };
        if let Some(deadline) = deadline {
            bridge.set_deadline(deadline);
        }
        bridge.set_from_domains(&parsed.from_domains);

        let bytes = raw.clone();
        let Ok(header_end) = ferrobase_spawn::spawn_blocking(move || header_section_len(&bytes)).await else {
            bridge.walk_from(&from_domain).await;
            return failed("header_scan", bridge.from_policy());
        };
        let header = raw.get(..header_end).unwrap_or(raw);
        bridge.prepare(envelope.client, &envelope.helo, &envelope.mail_from, &from_domain, header).await;
        let from_policy = bridge.from_policy();

        let handle = tokio::runtime::Handle::current();
        let input = CheckInput {
            raw: raw.clone(),
            client: envelope.client,
            helo: envelope.helo.clone(),
            mail_from: envelope.mail_from.clone(),
            from_domain: from_domain.clone(),
            two_domains: bridge.from_domain_count(&from_domain) > 1,
        };
        // The checks read only the filled caches: a miss fails at once (the resolver has no name server), so the
        // blocking thread does not wait on the network.
        match ferrobase_spawn::spawn_blocking(move || handle.block_on(verify(&bridge, &input))).await {
            Ok(results) => results,
            Err(_) => failed("checks", from_policy),
        }
    }

    /// The results of a message whose checks did not end: `temperror` for SPF, DMARC and iprev, no DKIM entry and no
    /// ARC result. DMARC has the cause [`DmarcCause::Internal`] and `policy`, the policy of the index domain.
    fn unchecked(envelope: &Envelope, from_domain: &str, policy: DmarcPolicy) -> AuthResults {
        let result = AuthResult::TempError;
        AuthResults {
            spf: SpfResult { result, domain: spf_domain(&envelope.mail_from, &envelope.helo).to_string() },
            dkim: Vec::new(),
            dmarc: DmarcResult {
                result,
                policy,
                domain: from_domain.to_string(),
                aligned: Aligned::None,
                cause: Some(DmarcCause::Internal),
                r#override: None,
                policy_unknown: false,
            },
            arc: ArcResult { result: AuthResult::None, sealers: Vec::new() },
            iprev: IprevResult { result, name: None },
        }
    }

    /// The value of our Authentication-Results field (RFC 8601), with `authserv_id` first. Each result is on its own
    /// line (a CRLF and a tab, a fold), in this order: `spf`, each `dkim`, `dmarc`, `arc`, `iprev`. The value holds no
    /// address of a user: `smtp.mailfrom` and `header.from` hold domains only (spec 25.3). A value that is not a token
    /// (a domain or a selector that the sender chose) is a quoted string, so it cannot add a result of its own.
    #[must_use]
    pub fn header(&self, authserv_id: &str) -> String {
        let mut items = vec![format!("spf={} smtp.mailfrom={}", self.spf.result.as_str(), pvalue(&self.spf.domain))];
        if self.dkim.is_empty() {
            items.push("dkim=none".to_string());
        }
        for entry in &self.dkim {
            let mut item = format!("dkim={}", entry.result.as_str());
            if !entry.domain.is_empty() {
                item.push_str(&format!(" header.d={} header.s={}", pvalue(&entry.domain), pvalue(&entry.selector)));
            }
            items.push(item);
        }
        let mut dmarc = format!("dmarc={} (p={})", self.dmarc.result.as_str(), self.dmarc.policy.as_str());
        if !self.dmarc.domain.is_empty() {
            dmarc.push_str(&format!(" header.from={}", pvalue(&self.dmarc.domain)));
        }
        items.push(dmarc);
        items.push(format!("arc={}", self.arc.result.as_str()));
        let mut iprev = format!("iprev={}", self.iprev.result.as_str());
        if let Some(name) = self.iprev.name.as_deref().filter(|name| is_token(name) && name.len() <= MAX_PVALUE) {
            iprev.push_str(&format!(" ({name})"));
        }
        items.push(iprev);
        format!("{};\r\n\t{}", clean(authserv_id), items.join(";\r\n\t"))
    }

    /// DMARC pass, or, when the From domain has no DMARC record (`none`), an SPF or DKIM pass for a domain aligned
    /// with `from_domain` (spec 22.1).
    ///
    /// `from_domain` must be the From domain of the index (the DMARC domain of these results). It is false when the
    /// index has no From, for another domain, for a DMARC `fail` (the record of the domain owner refused the
    /// alignment, for example `adkim=s`), and for a DMARC `temperror` or `permerror` (a hidden or a second From,
    /// ruling 28). With no record there is no organizational domain, so the alignment of a DMARC `none` is the same
    /// domain or a subdomain of `from_domain`, never a parent (`co.uk` is not aligned with `victim.co.uk`).
    #[must_use]
    pub fn sender_verified(&self, from_domain: &str) -> bool {
        let from = a_label(from_domain);
        if from.is_empty() || from != a_label(&self.dmarc.domain) {
            return false;
        }
        match self.dmarc.result {
            AuthResult::Pass => true,
            AuthResult::None => {
                (self.spf.result == AuthResult::Pass && is_same_or_below(&self.spf.domain, &from))
                    || self.dkim.iter().any(|entry| entry.result == AuthResult::Pass && is_same_or_below(&entry.domain, &from))
            }
            _ => false,
        }
    }

    /// The JSON of the `auth` field (spec 9.4).
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        // The serialize of these types cannot fail: each one is a struct of strings, lists and enums of unit variants,
        // with no map and no serializer of its own. `Null` is only the type's answer to an error that cannot occur.
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// The owned input of the checks on the blocking thread.
struct CheckInput {
    raw: Bytes,
    client: IpAddr,
    helo: String,
    mail_from: String,
    /// The From domain of the index (ruling 28).
    from_domain: String,
    /// The `From` fields of the one parse have more than one domain ([`DmarcCause::TwoDomains`]).
    two_domains: bool,
}

/// The length of the header section of `raw` as the parse of `mail-auth` finds it (its body offset): the header
/// section of [`DnsBridge::prepare`]. A parse of these bytes finds the same fields as a parse of `raw`, because the
/// parse reads the fields in order and stops at the end of the section. 0 when `mail-auth` finds no field.
fn header_section_len(raw: &[u8]) -> usize {
    AuthenticatedMessage::parse(raw).map_or(0, |message| message.body_offset())
}

/// The `warn` line of the checks of the message `id` that did not run, with the step `code` (security C50: a log line
/// names the message by its id).
fn log_auth_failed(id: &str, code: &str) {
    tracing::warn!(event = "mail_auth_failed", id, code, "the auth checks of a message did not run");
}

/// The signature key of [`AuthResults::check_signed`]: the base64 `b=` of the first checked signature of `checked` that
/// passes, whose `d=` is `from_domain` or below it, with no `l=` and with `Message-ID` and `From` in `h=`; then `:` and
/// the SHA-256 hex of `header`, the header block of the received bytes.
fn signature_key(checked: &[DkimOutput<'_>], from_domain: &str, header: &[u8]) -> Option<String> {
    let from = a_label(from_domain);
    if from.is_empty() {
        return None;
    }
    let covers = |names: &[String], name: &str| names.iter().any(|signed| signed.eq_ignore_ascii_case(name));
    let signature =
        checked.iter().filter(|output| *output.result() == mail_auth::DkimResult::Pass).filter_map(DkimOutput::signature).find(
            |signature| {
                is_same_or_below(&signature.d, &from)
                    && !signature.b.is_empty()
                    && signature.l == 0
                    && covers(&signature.h, "message-id")
                    && covers(&signature.h, "from")
            },
        )?;
    let hash = data_encoding::HEXLOWER.encode(&Sha256::digest(header));
    Some(format!("{}:{hash}", data_encoding::BASE64.encode(&signature.b)))
}

/// The checks of `mail-auth` from the filled caches of `bridge`, their results (spec 12.4) and the signature key of
/// [`AuthResults::check_signed`].
async fn verify(bridge: &DnsBridge, input: &CheckInput) -> (AuthResults, Option<String>) {
    let resolver = bridge.resolver();
    let spf = resolver.verify_spf(bridge.spf_parameters(input.client, &input.helo, &input.mail_from)).await;
    let mail_from_domain = spf_domain(&input.mail_from, &input.helo);
    let message = AuthenticatedMessage::parse(&input.raw);
    let outputs = match &message {
        Some(message) => resolver.verify_dkim(bridge.parameters(AuthCheck::Dkim, message)).await,
        None => Vec::new(),
    };
    // Only the first `MAX_DKIM_CHECKED` signatures count, also for DMARC; a field that did not parse (no signature)
    // counts for nothing.
    let checked: Vec<DkimOutput<'_>> =
        outputs.iter().filter(|output| output.signature().is_some()).take(MAX_DKIM_CHECKED).cloned().collect();
    let arc = match &message {
        Some(message) => resolver.verify_arc(bridge.parameters(AuthCheck::Arc, message)).await,
        None => ArcOutput::default(),
    };
    let dmarc = match &message {
        Some(message) => {
            resolver
                .verify_dmarc(bridge.parameters(AuthCheck::Dmarc, DmarcParameters::new(message, &checked, mail_from_domain, &spf)))
                .await
        }
        None => DmarcOutput::default(),
    };
    let iprev = resolver.verify_iprev(bridge.parameters(AuthCheck::Iprev, input.client)).await;
    // The header block of the received bytes (after the strip, before our trace block): the part of the key that an
    // added unsigned field changes.
    let header_end = message.as_ref().map_or(0, AuthenticatedMessage::body_offset);
    let key = signature_key(&checked, &input.from_domain, input.raw.get(..header_end).unwrap_or_default());

    let results = AuthResults {
        spf: SpfResult { result: spf_result(spf.result()), domain: spf.domain().to_string() },
        dkim: dkim_results(&outputs),
        dmarc: if input.two_domains {
            two_domains(&input.from_domain, bridge.from_policy())
        } else {
            dmarc_result(&dmarc, &input.from_domain, bridge.from_policy(), bridge.from_policy_unknown())
        },
        arc: arc_result(&arc),
        iprev: IprevResult {
            result: iprev_result(iprev.result()),
            name: (*iprev.result() == mail_auth::IprevResult::Pass).then(|| bridge.confirmed_name(input.client)).flatten(),
        },
    };
    (results, key)
}

fn spf_result(result: mail_auth::SpfResult) -> AuthResult {
    match result {
        mail_auth::SpfResult::Pass => AuthResult::Pass,
        mail_auth::SpfResult::Fail => AuthResult::Fail,
        mail_auth::SpfResult::SoftFail => AuthResult::SoftFail,
        mail_auth::SpfResult::Neutral => AuthResult::Neutral,
        mail_auth::SpfResult::TempError => AuthResult::TempError,
        mail_auth::SpfResult::PermError => AuthResult::PermError,
        mail_auth::SpfResult::None => AuthResult::None,
    }
}

/// The result of one DKIM signature. A body that changed after the signature (`mail-auth`: `neutral`, body hash
/// mismatch) is `fail` (RFC 6376 6.3: the signature does not verify).
fn dkim_result(result: &mail_auth::DkimResult) -> AuthResult {
    match result {
        mail_auth::DkimResult::Pass => AuthResult::Pass,
        mail_auth::DkimResult::Fail(_) | mail_auth::DkimResult::Neutral(Error::Dkim(DkimError::BodyHashMismatch)) => AuthResult::Fail,
        mail_auth::DkimResult::Neutral(_) => AuthResult::Neutral,
        mail_auth::DkimResult::PermError(_) => AuthResult::PermError,
        mail_auth::DkimResult::TempError(_) => AuthResult::TempError,
        mail_auth::DkimResult::None => AuthResult::None,
    }
}

/// The DKIM entries: the signatures in message order (the first [`MAX_DKIM_CHECKED`] checked, the rest `neutral`),
/// then the fields that did not parse (`permerror`, RFC 6376 6.1), at most [`MAX_DKIM_LISTED`] entries.
fn dkim_results(outputs: &[DkimOutput<'_>]) -> Vec<DkimResult> {
    let signed = outputs.iter().filter_map(|output| output.signature().map(|signature| (output, signature)));
    let entries = signed.enumerate().map(|(n, (output, signature))| DkimResult {
        result: if n < MAX_DKIM_CHECKED { dkim_result(output.result()) } else { AuthResult::Neutral },
        domain: signature.d.to_ascii_lowercase(),
        selector: signature.s.clone(),
    });
    let unparsed = outputs.iter().filter(|output| output.signature().is_none()).map(|_| DkimResult {
        result: AuthResult::PermError,
        domain: String::new(),
        selector: String::new(),
    });
    entries.chain(unparsed).take(MAX_DKIM_LISTED).collect()
}

/// The DMARC result of the From domain of the index `from_domain` (ruling 28). When the From domain that `mail-auth`
/// read from its own parse differs, or `mail-auth` read none ([`DmarcCause::From`]), the result is `permerror` with
/// no alignment and the policy `from_policy` of the index domain ([`DnsBridge::from_policy`]): the result of
/// `mail-auth` is of another domain, or of no domain. A `temperror` keeps the stronger of the policy of `mail-auth` and
/// `from_policy`, and `policy_unknown` ([`DnsBridge::from_policy_unknown`]): the built-in filter reads both (C41).
fn dmarc_result(output: &DmarcOutput, from_domain: &str, from_policy: DmarcPolicy, policy_unknown: bool) -> DmarcResult {
    let mut result = DmarcResult {
        result: AuthResult::PermError,
        policy: from_policy,
        domain: from_domain.to_string(),
        aligned: Aligned::None,
        cause: Some(DmarcCause::From),
        r#override: None,
        policy_unknown: false,
    };
    // A message with no From domain in the index is `permerror` too (security C17), also when `mail-auth` read none.
    if from_domain.is_empty() || !output.domain().eq_ignore_ascii_case(from_domain) {
        return result;
    }
    result.cause = None;
    result.result = match output.result() {
        mail_auth::DmarcResult::Pass => AuthResult::Pass,
        mail_auth::DmarcResult::Fail(_) => AuthResult::Fail,
        mail_auth::DmarcResult::TempError(_) => AuthResult::TempError,
        mail_auth::DmarcResult::PermError(_) => AuthResult::PermError,
        mail_auth::DmarcResult::None => AuthResult::None,
    };
    result.policy = dmarc_policy(output.policy());
    if result.result == AuthResult::TempError {
        result.policy = result.policy.max(from_policy);
        result.policy_unknown = policy_unknown;
    }
    let spf = *output.spf_result() == mail_auth::DmarcResult::Pass;
    let dkim = *output.dkim_result() == mail_auth::DmarcResult::Pass;
    result.aligned = match (spf, dkim) {
        (true, true) => Aligned::Both,
        (true, false) => Aligned::Spf,
        (false, true) => Aligned::Dkim,
        (false, false) => Aligned::None,
    };
    result
}

/// The DMARC result of a From of more than one domain (ruling 28): `permerror` with the cause
/// [`DmarcCause::TwoDomains`] and `policy`, the strongest policy of those domains. The result of `mail-auth` is not
/// read: it is of one domain at most.
fn two_domains(from_domain: &str, policy: DmarcPolicy) -> DmarcResult {
    DmarcResult {
        result: AuthResult::PermError,
        policy,
        domain: from_domain.to_string(),
        aligned: Aligned::None,
        cause: Some(DmarcCause::TwoDomains),
        r#override: None,
        policy_unknown: false,
    }
}

/// The policy of `mail-auth` as a [`DmarcPolicy`]; no `p=` is `none`.
fn dmarc_policy(policy: Policy) -> DmarcPolicy {
    match policy {
        Policy::Reject => DmarcPolicy::Reject,
        Policy::Quarantine => DmarcPolicy::Quarantine,
        Policy::None | Policy::Unspecified => DmarcPolicy::None,
    }
}

/// The policy of the From domain `from` from its DMARC tree walk `walk`, as `verify_dmarc` of `mail-auth` selects it:
/// the record of `from` (`p=`), else the record of the organizational domain (`np=` when `exists` is `Some(false)` and
/// `np` differs from `sp`, else `sp=`); `t=y` lowers it by one step. A record with no `p=` is `none`.
fn policy_of(walk: &[(String, Arc<DmarcRecord>)], from: &str, exists: Option<bool>) -> DmarcPolicy {
    let org = organizational_domain(walk, from).unwrap_or_else(|| from.to_string());
    let own = walk.iter().find(|(name, _)| name == from);
    let Some((_, record)) = own.or_else(|| walk.iter().find(|(name, _)| *name == org)).or_else(|| walk.last()) else {
        return DmarcPolicy::None;
    };
    let policy = if record.p == Policy::Unspecified {
        Policy::None
    } else if own.is_some() {
        record.p
    } else if record.np != record.sp && exists == Some(false) {
        record.np
    } else {
        record.sp
    };
    let policy = match policy {
        Policy::Reject if record.t => Policy::Quarantine,
        Policy::Quarantine if record.t => Policy::None,
        other => other,
    };
    dmarc_policy(policy)
}

/// The ARC result (RFC 8617 4.4: `pass`, `fail` or `none`), with the sealers of a chain that passed, newest first. A
/// lookup that failed is `temperror` (so a failure of the DNS is not shown as a broken chain); each other error is
/// `fail`.
fn arc_result(output: &ArcOutput<'_>) -> ArcResult {
    match output.result() {
        mail_auth::DkimResult::Pass => ArcResult {
            result: AuthResult::Pass,
            sealers: output.chain().iter().rev().map(|link| link.seal.header.d.to_ascii_lowercase()).collect(),
        },
        mail_auth::DkimResult::None => ArcResult { result: AuthResult::None, sealers: Vec::new() },
        mail_auth::DkimResult::TempError(_) => ArcResult { result: AuthResult::TempError, sealers: Vec::new() },
        _ => ArcResult { result: AuthResult::Fail, sealers: Vec::new() },
    }
}

/// The iprev result (RFC 8601 2.7.3). No PTR name, or no forward record of it, is `fail` (`mail-auth`: `permerror`
/// with no record); another permanent error (a name that cannot exist) is `permerror`.
fn iprev_result(result: &mail_auth::IprevResult) -> AuthResult {
    match result {
        mail_auth::IprevResult::Pass => AuthResult::Pass,
        mail_auth::IprevResult::Fail(_) | mail_auth::IprevResult::PermError(Error::Dns(mail_auth::DnsError::RecordNotFound(_))) => {
            AuthResult::Fail
        }
        mail_auth::IprevResult::PermError(_) => AuthResult::PermError,
        mail_auth::IprevResult::TempError(_) => AuthResult::TempError,
        mail_auth::IprevResult::None => AuthResult::None,
    }
}

/// True when `text` is a token of RFC 8601 that holds only the characters of a DNS name or a selector: letters,
/// digits, `.`, `-` and `_`.
fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// A property value of the header: `text` as it is when it is a token of at most [`MAX_PVALUE`] octets, else a quoted
/// string (RFC 5322 3.2.4) with each `"` and `\` escaped and each control character removed. A quoted string over
/// [`MAX_PVALUE`] octets is cut after the last character (with its escape) that keeps it, with `...` and its quotes,
/// at most [`MAX_PVALUE`] octets; the `...` shows the cut.
fn pvalue(text: &str) -> String {
    if is_token(text) && text.len() <= MAX_PVALUE {
        return text.to_string();
    }
    let quote = |limit: usize| {
        let mut quoted = String::from("\"");
        for ch in text.chars().filter(|ch| !ch.is_control()) {
            let escape = matches!(ch, '"' | '\\');
            if quoted.len() + usize::from(escape) + ch.len_utf8() + 1 > limit {
                return (quoted, true);
            }
            if escape {
                quoted.push('\\');
            }
            quoted.push(ch);
        }
        (quoted, false)
    };
    let (mut quoted, cut) = quote(MAX_PVALUE);
    if cut {
        (quoted, _) = quote(MAX_PVALUE - CUT_MARK.len());
        quoted.push_str(CUT_MARK);
    }
    quoted.push('"');
    quoted
}

/// The end of a cut value of [`pvalue`].
const CUT_MARK: &str = "...";

/// `text` with no control character and no white space (the `authserv-id`).
fn clean(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control() && !ch.is_whitespace()).collect()
}

/// The alignment of [`AuthResults::sender_verified`] with no DMARC record: `domain` is `from` or a subdomain of `from`
/// (`from` in the A-label form).
fn is_same_or_below(domain: &str, from: &str) -> bool {
    let domain = a_label(domain);
    !domain.is_empty() && (domain == from || domain.strip_suffix(from).is_some_and(|prefix| prefix.ends_with('.')))
}

/// The domain of the SPF identity: the domain of `mail_from`, or the HELO name `helo` for a null sender.
fn spf_domain<'a>(mail_from: &'a str, helo: &'a str) -> &'a str {
    mail_from.rsplit_once('@').map_or(helo, |(_, domain)| domain)
}

/// The From domain of the index (ruling 28): the domain of `from_address`, in its A-label form; empty when the parse
/// failed or found no From.
fn index_from_domain(parsed: &ParsedMessage) -> String {
    if !parsed.parse_ok {
        return String::new();
    }
    parsed.from_address.rsplit_once('@').map_or_else(String::new, |(_, domain)| a_label(domain))
}

/// The answer of `lookup`, or [`DnsError::Timeout`] when it has not ended at `deadline` (the lookup is dropped).
async fn within<T>(
    deadline: Option<tokio::time::Instant>,
    lookup: impl std::future::Future<Output = Result<T, DnsError>>,
) -> Result<T, DnsError> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, lookup).await.unwrap_or(Err(DnsError::Timeout)),
        None => lookup.await,
    }
}

/// The negative answer of `code` as `mail-auth` gives it.
fn not_found(code: ResponseCode) -> Error {
    Error::Dns(mail_auth::DnsError::RecordNotFound(code))
}

/// The key of a cache: lower case, with a last dot (the form of `mail-auth`).
fn fqdn(name: &str) -> Box<str> {
    name.to_fqdn().into_owned().into_boxed_str()
}

/// The name of a [`Dns`] lookup for a cache key: with no last dot, and in its punycode form (`Dns` takes ASCII names).
fn dns_name(key: &str) -> String {
    let name = key.strip_suffix('.').unwrap_or(key);
    if name.is_ascii() { name.to_string() } else { idna::domain_to_ascii(name).unwrap_or_else(|_| name.to_string()) }
}

/// The address of the SPF check: `mail-auth` checks an IPv4-mapped IPv6 address as its IPv4 address.
fn spf_address(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

/// The MX records as `mail-auth` keeps them: one [`Mx`] for each preference, lowest first, each host with a last dot.
fn group_mx(records: Vec<crate::dns::MxRecord>) -> Vec<Mx> {
    let mut groups: Vec<(u16, Vec<Box<str>>)> = Vec::new();
    for record in records {
        let exchange = fqdn(&record.exchange);
        match groups.iter_mut().find(|(preference, _)| *preference == record.preference) {
            Some((_, exchanges)) => exchanges.push(exchange),
            None => groups.push((record.preference, vec![exchange])),
        }
    }
    groups.sort_unstable_by_key(|(preference, _)| *preference);
    groups.into_iter().map(|(preference, exchanges)| Mx { exchanges: exchanges.into_boxed_slice(), preference }).collect()
}

/// True when `mail-auth` and [`Dns`] can both look up `key`. `mail-auth` gives `Error::Parse` (`permerror`) for a name
/// that its parse refuses, and `Dns` refuses a name that is not ASCII, has a label over 63 octets or is over 255
/// octets. A lookup failure would be `temperror`, which stops the DMARC action (C41), and the sender chooses the name.
fn can_exist(key: &str) -> bool {
    Name::from_str_relaxed(key).is_ok() && is_lookup_name(&dns_name(key))
}

/// True when the DMARC check of `mail-auth` can find `domain` aligned with the From domain `from`, whose
/// organizational domain is `org` (`is_aligned`, relaxed or strict): only then does the check read the organizational
/// domain of `domain`.
fn can_align(domain: &str, from: &str, org: &str) -> bool {
    domain == from || domain.strip_suffix(org).is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
}

/// The organizational domain of a DMARC tree walk from `start` (RFC 9989, section 4.10.2), as `mail-auth` selects it.
/// `None` when the walk found no record: DMARC does not apply.
fn organizational_domain(walk: &[(String, Arc<DmarcRecord>)], start: &str) -> Option<String> {
    for (name, record) in walk {
        match record.psd {
            Psd::No => return Some(name.clone()),
            Psd::Yes if name != start => {
                let depth = name.split('.').filter(|label| !label.is_empty()).count() + 1;
                let labels = start.split('.').filter(|label| !label.is_empty()).count();
                return Some(drop_labels(start, labels.saturating_sub(depth)).to_string());
            }
            _ => {}
        }
    }
    walk.last().map(|(name, _)| name.clone())
}

/// `domain` with its `n` first labels removed.
fn drop_labels(domain: &str, n: usize) -> &str {
    let mut suffix = domain;
    for _ in 0..n {
        match suffix.split_once('.') {
            Some((_, rest)) => suffix = rest,
            None => return "",
        }
    }
    suffix
}

/// The domains of the DMARC tree walk of `domain` (DMARCbis, as `mail-auth` does it): `domain`, then the domains with
/// fewer labels, from at most 7 labels down to the last label. Each name of the walk is `_dmarc.<domain>.`. A domain
/// of one label has no walk.
fn dmarc_walk(domain: &str) -> Vec<String> {
    let labels: Vec<&str> = domain.split('.').filter(|label| !label.is_empty()).collect();
    let total = labels.len();
    let mut names = Vec::new();
    if total < 2 {
        return names;
    }
    let mut count = total;
    while names.len() < DMARC_WALK {
        let start = total - count;
        names.push(labels.get(start..).unwrap_or_default().join("."));
        if count == 1 {
            break;
        }
        count = if count >= 8 { 7 } else { count - 1 };
    }
    names
}

/// The domain check of `mail-auth` before an SPF check (RFC 7208, section 4.3): a check of a name that fails it reads
/// no record, so the walk does not look it up.
fn is_valid_domain(domain: &str) -> bool {
    let name = domain.strip_suffix('.').unwrap_or(domain);
    let Some((labels, top)) = name.rsplit_once('.') else {
        return false;
    };
    let label_ok = |label: &str| !label.is_empty() && label.chars().count() <= 63;
    domain.len() <= 255
        && labels.split('.').all(label_ok)
        && label_ok(top)
        && !top.starts_with('-')
        && !top.ends_with('-')
        && top.chars().any(char::is_alphabetic)
        && top.chars().all(|ch| ch.is_alphanumeric() || ch == '-')
}

/// The rank of a PTR name for `%{p}`: the domain itself, then a subdomain, then another name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PtrRank {
    Domain,
    Subdomain,
    Other,
}

impl PtrRank {
    fn new(name: &str, domain: &str) -> PtrRank {
        match name.len().checked_sub(domain.len()).and_then(|split| name.split_at_checked(split)) {
            Some(("", suffix)) if suffix.eq_ignore_ascii_case(domain) => PtrRank::Domain,
            Some((prefix, suffix)) if prefix.ends_with('.') && suffix.eq_ignore_ascii_case(domain) => PtrRank::Subdomain,
            _ => PtrRank::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The DMARC tree walk of `mail-auth`: each name from the domain up to its last label, and at most 8 names.
    #[test]
    fn the_dmarc_walk_has_the_names_of_mail_auth() {
        assert_eq!(dmarc_walk("a.test"), vec!["a.test", "test"]);
        assert_eq!(dmarc_walk("test"), Vec::<String>::new());
        let long = dmarc_walk("a.b.c.d.e.f.g.h.i.test");
        assert_eq!(long.first().map(String::as_str), Some("a.b.c.d.e.f.g.h.i.test"));
        assert_eq!(long.get(1).map(String::as_str), Some("d.e.f.g.h.i.test"), "then 7 labels");
        assert_eq!(long.last().map(String::as_str), Some("test"));
        assert_eq!(long.len(), DMARC_WALK);
    }

    fn record(text: &str) -> Arc<DmarcRecord> {
        Arc::new(DmarcRecord::parse(text.as_bytes()).expect("a DMARC record"))
    }

    /// The organizational domain and the alignment of `mail-auth`: the shortest name with a record, a `psd=n` name, or
    /// one label below a `psd=y` name. A domain can align only when it ends with the organizational domain.
    #[test]
    fn the_organizational_domain_is_that_of_mail_auth() {
        let start = "x.y.a.test";
        let walk = vec![("y.a.test".to_string(), record("v=DMARC1; p=none")), ("a.test".to_string(), record("v=DMARC1; p=reject"))];
        assert_eq!(organizational_domain(&walk, start).as_deref(), Some("a.test"));
        let psd_no = vec![("y.a.test".to_string(), record("v=DMARC1; p=none; psd=n"))];
        assert_eq!(organizational_domain(&psd_no, start).as_deref(), Some("y.a.test"));
        let psd_yes = vec![("test".to_string(), record("v=DMARC1; p=reject; psd=y"))];
        assert_eq!(organizational_domain(&psd_yes, start).as_deref(), Some("a.test"));
        assert_eq!(organizational_domain(&[], start), None);
        assert!(can_align("a.test", start, "a.test"));
        assert!(can_align("m.a.test", start, "a.test"));
        assert!(can_align(start, start, "x.y.a.test"));
        assert!(!can_align("xa.test", start, "a.test"));
        assert!(!can_align("evil.test", start, "a.test"));
    }

    /// The policy of the index domain (ruling 28, I1) is the one that `verify_dmarc` selects: `p=` of its own record,
    /// `sp=` of the organizational domain, `np=` for a domain that does not exist, one step lower for `t=y`, `none`
    /// with no record or no `p=`.
    #[test]
    fn the_policy_of_the_from_domain_is_that_of_mail_auth() {
        let own = vec![("a.test".to_string(), record("v=DMARC1; p=reject; sp=none"))];
        assert_eq!(policy_of(&own, "a.test", Some(true)), DmarcPolicy::Reject);
        let org = vec![("a.test".to_string(), record("v=DMARC1; p=none; sp=quarantine; np=reject"))];
        assert_eq!(policy_of(&org, "x.a.test", Some(true)), DmarcPolicy::Quarantine, "sp");
        assert_eq!(policy_of(&org, "x.a.test", None), DmarcPolicy::Quarantine, "sp when the A lookup failed");
        assert_eq!(policy_of(&org, "x.a.test", Some(false)), DmarcPolicy::Reject, "np");
        let test = vec![("a.test".to_string(), record("v=DMARC1; p=reject; t=y"))];
        assert_eq!(policy_of(&test, "a.test", Some(true)), DmarcPolicy::Quarantine, "t=y");
        assert_eq!(policy_of(&[], "a.test", Some(true)), DmarcPolicy::None, "no record");
        let no_p = vec![("a.test".to_string(), record("v=DMARC1; rua=mailto:r@a.test"))];
        assert_eq!(policy_of(&no_p, "a.test", Some(true)), DmarcPolicy::None, "no p=");
    }

    /// A step of the checks that did not end gives `temperror` with the cause `internal` and the policy of the index
    /// domain (I1).
    #[test]
    fn checks_that_did_not_end_keep_the_policy() {
        let envelope = Envelope {
            mail_from: "ann@a.test".to_string(),
            rcpts: Vec::new(),
            helo: "mx.b.test".to_string(),
            extended: true,
            client: IpAddr::from([192, 0, 2, 1]),
            tls: None,
            size_hint: None,
            dnsbl: crate::dnsbl::DnsblResult::default(),
        };
        let results = AuthResults::unchecked(&envelope, "a.test", DmarcPolicy::Reject);
        assert_eq!(results.dmarc.result, AuthResult::TempError);
        assert_eq!(results.dmarc.cause, Some(DmarcCause::Internal));
        assert_eq!(results.dmarc.policy, DmarcPolicy::Reject);
        assert_eq!(results.spf, SpfResult { result: AuthResult::TempError, domain: "a.test".to_string() });
        assert_eq!(results.to_json()["dmarc"]["cause"], serde_json::json!("internal"));
    }

    /// M1 of the final review (security C50): the line of checks that did not run names the message by its id.
    #[test]
    fn the_failed_line_names_the_message() {
        let (log, ()) = ferrobase_testlog::capture(|| log_auth_failed("01JTEST", "checks"));
        let lines: Vec<_> = log.events.iter().map(|event| (event.field("event"), event.field("id"), event.field("code"))).collect();
        assert_eq!(lines, [(Some("mail_auth_failed"), Some("01JTEST"), Some("checks"))]);
    }

    /// A name that cannot exist (a label of 64 octets, a name over 255 octets) is not looked up; a valid name is.
    #[test]
    fn a_name_that_cannot_exist_is_not_a_lookup() {
        assert!(!can_exist(&format!("{}._domainkey.a.test.", "s".repeat(64))));
        assert!(!can_exist(&format!("_dmarc.{}.", vec!["l".repeat(63); 4].join("."))));
        assert!(can_exist(&format!("{}._domainkey.a.test.", "s".repeat(63))));
        assert!(can_exist("_dmarc.a.test."));
    }

    /// Minor 2 of the final re-review: the From domains that `mail-auth` read stop at `MAX_FROM_DOMAINS`, so a From
    /// of many domains adds no more DMARC walks. A domain that is already there is not added again.
    #[cfg(feature = "test-support")]
    #[test]
    fn the_from_domains_of_mail_auth_have_a_cap() {
        let dns = crate::dns::FakeDns::from_json(&serde_json::json!({})).expect("the table");
        let mut bridge = DnsBridge::new(Arc::new(dns)).expect("the bridge");
        bridge.set_from_domains(&["a.test".to_string()]);
        let authors: Vec<String> = (0..10).map(|n| format!("ann@d{n}.test")).collect();
        bridge.add_from_domains(&[vec!["bob@a.test".to_string()], authors].concat());
        assert_eq!(bridge.from_domains, ["a.test", "d0.test", "d1.test", "d2.test"]);
        assert_eq!(bridge.from_domains.len(), MAX_FROM_DOMAINS);
    }
}
