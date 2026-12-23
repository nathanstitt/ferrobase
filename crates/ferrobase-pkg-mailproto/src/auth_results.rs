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
use std::time::Instant;

use data_encoding::BASE32_NOPAD;
use mail_auth::dkim::{AtpsRecord, DomainKey, Signature, VerifySignature};
use mail_auth::dmarc::{DmarcRecord, Psd};
use mail_auth::dns::{ToFqdn, TxtRecordParser};
use mail_auth::hickory_resolver::config::{ResolveHosts, ResolverConfig, ResolverOpts};
use mail_auth::hickory_resolver::proto::op::ResponseCode;
use mail_auth::hickory_resolver::proto::rr::Name;
use mail_auth::spf::verify::SpfParameters;
use mail_auth::spf::{Mechanism, SpfRecord, Variables};
use mail_auth::{
    AuthenticatedMessage, DnsCache, DnssecStatus, Error, MessageAuthenticator, Mx, Negative, Parameters, RecordSet, ResolverCache,
    TxtRecord,
};

use crate::dns::{Dns, DnsError, is_lookup_name};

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
            Kind::Spf => TxtRecord::from(SpfRecord::parse_records(records)),
            Kind::Key => TxtRecord::from(DomainKey::parse_records(records)),
            Kind::Dmarc => TxtRecord::from(DmarcRecord::parse_records(records)),
            Kind::Atps => TxtRecord::from(AtpsRecord::parse_records(records)),
        }
    }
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
        })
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
        let mail_from_domain = mail_from.rsplit_once('@').map_or(helo, |(_, domain)| domain);
        let spf_ip = spf_address(client);

        // First the lookups of the From domain and of the identities that can align with it. The sender does not
        // choose their records, so the limit cannot cut them to make the DMARC result `temperror`.
        self.target = Target::Dmarc;
        let author_org = self.walk_dmarc(&from).await.and_then(|walk| organizational_domain(&walk, &from));
        // The policy of a domain that does not exist (`np`, DMARCbis): `mail-auth` asks the A records of the From domain.
        self.fill_a(&from).await;
        let aligns = |domain: &str| author_org.as_deref().is_some_and(|org| can_align(domain, &from, org));
        // The SPF identity of DMARC (MAIL FROM, or HELO for a null sender) comes before each signature: the sender
        // chooses the selectors and the count of the signatures, but not the SPF record of an aligned domain.
        let mail_from_aligns = aligns(&a_label(mail_from_domain));
        if mail_from_aligns {
            let domain = a_label(mail_from_domain);
            if domain != from {
                self.target = Target::Dmarc;
                self.walk_dmarc(&domain).await;
            }
            self.target = Target::Spf;
            self.walk_spf(spf_ip, mail_from_domain, mail_from, helo).await;
        }
        let authors: &[String] = message.as_ref().map_or(&[], AuthenticatedMessage::from_addresses);
        let signatures: Vec<&Signature> =
            message.iter().flat_map(AuthenticatedMessage::dkim_signatures).map(|signature| &signature.header).collect();
        for signature in signatures.iter().filter(|signature| aligns(&a_label(&signature.d))) {
            let key = self.fill_signature(signature, authors).await;
            // `mail-auth` reads the organizational domain of a DKIM domain only for a pass or a `temperror`.
            let can_pass = matches!(key, TxtRecord::DomainKey(_) | TxtRecord::Error(Error::Dns(mail_auth::DnsError::Resolver(_))));
            let domain = a_label(&signature.d);
            if can_pass && domain != from {
                self.target = Target::Dmarc;
                self.walk_dmarc(&domain).await;
            }
        }

        // Then the lookups that the sender chooses, until the limit.
        for signature in signatures.iter().filter(|signature| !aligns(&a_label(&signature.d))) {
            self.fill_signature(signature, authors).await;
        }
        if let Some(message) = &message {
            self.fill_arc_keys(message).await;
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

    /// The DMARC tree walk of `domain` as `mail-auth` does it (into the DMARC caches): the records found, from the
    /// longest name, or `None` when the walk stops at an error (the check then gives that error).
    async fn walk_dmarc(&mut self, domain: &str) -> Option<Vec<(String, Arc<DmarcRecord>)>> {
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
                _ => return None,
            }
        }
        Some(found)
    }

    /// One more lookup, when the message has not reached [`MAX_LOOKUPS`].
    fn take_lookup(&mut self) -> bool {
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
        let record = match self.dns.txt(&dns_name(&key)).await {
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
            let lookup = self.dns.a(&dns_name(&key)).await;
            match self.answer(lookup) {
                Some(answer) => {
                    self.cache().ipv4.map.insert(key.clone(), answer);
                }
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
            let lookup = self.dns.aaaa(&dns_name(&key)).await;
            match self.answer(lookup) {
                Some(answer) => {
                    self.cache().ipv6.map.insert(key.clone(), answer);
                }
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
            let lookup = self.dns.mx(&dns_name(&key)).await.map(group_mx);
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
            let lookup = self
                .dns
                .ptr(ip)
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
                    vars.set_validated_domain(self.validated_domain(ip, &domain).await);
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
                        self.fill_ptr_names(ip, ip).await;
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
                    vars.set_validated_domain(self.validated_domain(ip, &domain).await);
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

/// The A-label form of a domain, in lower case, with no last dot (the form of the DMARC names of `mail-auth`).
fn a_label(domain: &str) -> String {
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    if domain.is_ascii() { domain.to_ascii_lowercase() } else { idna::domain_to_ascii(domain).unwrap_or_else(|_| domain.to_lowercase()) }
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

    /// A name that cannot exist (a label of 64 octets, a name over 255 octets) is not looked up; a valid name is.
    #[test]
    fn a_name_that_cannot_exist_is_not_a_lookup() {
        assert!(!can_exist(&format!("{}._domainkey.a.test.", "s".repeat(64))));
        assert!(!can_exist(&format!("_dmarc.{}.", vec!["l".repeat(63); 4].join("."))));
        assert!(can_exist(&format!("{}._domainkey.a.test.", "s".repeat(63))));
        assert!(can_exist("_dmarc.a.test."));
    }
}
