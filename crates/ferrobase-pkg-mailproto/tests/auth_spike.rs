//! The `mail-auth` resolver spike (plan mail-3, Task 1; rulings 2, 3; B1, B2; security C41): `mail-auth` checks SPF,
//! DKIM, DMARC, ARC and iprev from the caches that `DnsBridge` fills from `FakeDns`, and no lookup reaches a network.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. The resolver of `mail-auth` has no name server: a
//! lookup that the caches do not hold fails at once as a resolver error. The DKIM keys are fixture files
//! (`tests/fixtures/inbound/dkim/`, made with `openssl`, see `tests/fixtures/inbound/README.md`); each message is signed in
//! the test with the signer of `mail-auth`.
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ferrobase_pkg_mailproto::auth_results::{AuthCheck, DnsBridge, MAX_ARC_KEYS, PrepareCount};
use ferrobase_pkg_mailproto::dns::FakeDns;
use mail_auth::arc::ArcSealer;
use mail_auth::crypto::{Ed25519Key, RsaKey, Sha256, SigningKey};
use mail_auth::dkim::DkimSigner;
use mail_auth::dmarc::verify::DmarcParameters;
use mail_auth::headers::HeaderWriter;
use mail_auth::hickory_resolver::proto::op::ResponseCode;
use mail_auth::spf::verify::SpfParameters;
use mail_auth::{ArcOutput, AuthenticatedMessage, AuthenticationResults, DkimResult, DmarcResult, Error, IprevResult, SpfResult};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};

const HELO: &str = "mx.a.test";
const MAIL_FROM: &str = "ann@a.test";
const FROM_DOMAIN: &str = "a.test";

/// The message before its signature. The `From` domain is `a.test`.
const BODY: &str = "From: Ann <ann@a.test>\r\nTo: Bob <bob@b.test>\r\nSubject: The spike\r\nMessage-ID: <spike@a.test>\r\nDate: Wed, 23 Dec 2026 10:00:00 +0000\r\n\r\nHello.\r\n";

/// The signed header fields.
const SIGNED: [&str; 5] = ["From", "To", "Subject", "Message-ID", "Date"];

fn client() -> IpAddr {
    "192.0.2.1".parse().expect("an address")
}

fn fixture(name: &str) -> Vec<u8> {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", "inbound", "dkim", name].iter().collect();
    std::fs::read(&path).unwrap_or_else(|error| panic!("the fixture {}: {error}", path.display()))
}

/// The `p=` value of a fixture key (the `.pub` file).
fn public_key(name: &str) -> String {
    String::from_utf8(fixture(&format!("{name}.pub"))).expect("a text").trim().to_string()
}

fn rsa(name: &str) -> RsaKey<Sha256> {
    let der = PrivateKeyDer::from_pem_slice(&fixture(&format!("{name}.key"))).expect("a PEM key");
    RsaKey::from_key_der(der).expect("an RSA key")
}

fn ed25519() -> Ed25519Key {
    let der = PrivatePkcs8KeyDer::from_pem_slice(&fixture("ed25519.key")).expect("a PEM key");
    Ed25519Key::from_pkcs8_der(der.secret_pkcs8_der()).expect("an Ed25519 key")
}

/// The `DKIM-Signature` field of `BODY`, by `a.test` with `key` and `selector`.
fn signature(key: impl SigningKey<Hasher = Sha256>, selector: &str) -> String {
    let signed = DkimSigner::from_key(key).domain("a.test").selector(selector).headers(SIGNED).sign(BODY.as_bytes());
    signed.expect("a signature").to_header()
}

/// `BODY` signed by `a.test` with `key` and `selector`.
fn signed(key: impl SigningKey<Hasher = Sha256>, selector: &str) -> Vec<u8> {
    format!("{}{BODY}", signature(key, selector)).into_bytes()
}

/// `raw` with one ARC set of `fwd.test` (selector `arc`, the `rsa2048` key) on top.
fn sealed(raw: &[u8]) -> Vec<u8> {
    let message = AuthenticatedMessage::parse(raw).expect("a message");
    let results = AuthenticationResults::new("fwd.test");
    let set = ArcSealer::from_key(rsa("rsa2048"))
        .domain("fwd.test")
        .selector("arc")
        .headers(SIGNED)
        .seal(&message, &results, &ArcOutput::default())
        .expect("an ARC set");
    let mut out = set.to_header().into_bytes();
    out.extend_from_slice(raw);
    out
}

fn rsa_record(name: &str) -> String {
    format!("v=DKIM1; k=rsa; p={}", public_key(name))
}

/// The DNS of K1: the SPF, DKIM key and DMARC records of `a.test`, the ARC key of `fwd.test`, and the PTR name of the
/// client with its address.
fn table() -> Value {
    json!({
        "txt": {
            "a.test": ["v=spf1 ip4:192.0.2.1 -all"],
            "sel._domainkey.a.test": [rsa_record("rsa2048")],
            "_dmarc.a.test": ["v=DMARC1; p=reject"],
            "arc._domainkey.fwd.test": [rsa_record("rsa2048")],
        },
        "ptr": { "192.0.2.1": ["mx.a.test"] },
        "a": { "mx.a.test": ["192.0.2.1"] },
    })
}

/// `table` with `fail.<name> = kind`.
fn with_fail(name: &str, kind: &str) -> Value {
    let mut table = table();
    table["fail"] = json!({ name: kind });
    table
}

/// The results of the checks of one message, from the filled caches.
#[derive(Debug)]
struct Checked {
    count: PrepareCount,
    spf: SpfResult,
    dkim: Vec<(String, DkimResult)>,
    arc: DkimResult,
    dmarc_dkim: DmarcResult,
    dmarc_spf: DmarcResult,
    iprev: IprevResult,
    /// The reads of the checks that the caches did not hold.
    misses: usize,
    /// The queries of the fake.
    queries: Vec<(String, String)>,
}

impl Checked {
    fn dkim(&self) -> &DkimResult {
        assert_eq!(self.dkim.len(), 1, "one signature: {:?}", self.dkim);
        &self.dkim[0].1
    }
}

/// Prepares the bridge for `raw` from `table` and runs each check of `mail-auth` (MAIL FROM `ann@a.test`, HELO
/// `mx.a.test`, from the client 192.0.2.1).
async fn check(table: &Value, raw: &[u8], client: IpAddr, mail_from: &str) -> Checked {
    let dns = Arc::new(FakeDns::from_json(table).expect("the table"));
    let mut bridge = DnsBridge::new(Arc::<FakeDns>::clone(&dns)).expect("a bridge");
    let count = bridge.prepare(client, HELO, mail_from, FROM_DOMAIN, raw).await;
    let message = AuthenticatedMessage::parse(raw).expect("a message");
    let auth = bridge.resolver();
    let spf = auth.verify_spf(bridge.parameters(AuthCheck::Spf, SpfParameters::mail_from(client, HELO, "", mail_from))).await;
    let dkim = auth.verify_dkim(bridge.parameters(AuthCheck::Dkim, &message)).await;
    let arc = auth.verify_arc(bridge.parameters(AuthCheck::Arc, &message)).await;
    let mail_from_domain = mail_from.rsplit_once('@').map_or(HELO, |(_, domain)| domain);
    let dmarc = auth.verify_dmarc(bridge.parameters(AuthCheck::Dmarc, DmarcParameters::new(&message, &dkim, mail_from_domain, &spf))).await;
    let iprev = auth.verify_iprev(bridge.parameters(AuthCheck::Iprev, client)).await;
    Checked {
        count,
        spf: spf.result(),
        dkim: dkim
            .iter()
            .map(|output| (output.signature().map_or_default(|signature| signature.s.clone()), output.result().clone()))
            .collect(),
        arc: arc.result().clone(),
        dmarc_dkim: dmarc.dkim_result().clone(),
        dmarc_spf: dmarc.spf_result().clone(),
        iprev: iprev.result().clone(),
        misses: bridge.misses(),
        queries: dns.queries(),
    }
}

fn not_found(code: ResponseCode) -> Error {
    Error::Dns(mail_auth::DnsError::RecordNotFound(code))
}

/// K1 (B1): a message of `a.test` signed with `rsa2048` and sealed by `fwd.test`, from 192.0.2.1: SPF, DKIM, ARC, DMARC
/// and iprev pass from the filled caches. Each read of the checks finds its entry (no miss): no lookup goes to the
/// resolver of `mail-auth`.
#[tokio::test]
async fn a_filled_cache_checks_with_no_network() {
    let raw = sealed(&signed(rsa("rsa2048"), "sel"));
    let checked = check(&table(), &raw, client(), MAIL_FROM).await;
    assert_eq!(checked.spf, SpfResult::Pass, "{checked:?}");
    assert_eq!(checked.dkim(), &DkimResult::Pass, "{checked:?}");
    assert_eq!(checked.arc, DkimResult::Pass, "{checked:?}");
    assert_eq!(checked.dmarc_dkim, DmarcResult::Pass, "{checked:?}");
    assert_eq!(checked.dmarc_spf, DmarcResult::Pass, "{checked:?}");
    assert_eq!(checked.iprev, IprevResult::Pass, "{checked:?}");
    assert!(checked.count.lookups > 0, "{checked:?}");
    assert_eq!(checked.count.failures, 0, "{checked:?}");
    assert_eq!(checked.misses, 0, "each read found its entry: {checked:?}");
}

/// K2 (B1): with no DKIM key in the table, DKIM is `permerror` with the negative answer of the filled cache
/// (`NXDOMAIN`), not the `temperror` of a read that reaches the resolver; no read misses. The resolver of `mail-auth`
/// has no name server: a read that the caches do not hold (the iprev of an address that was not prepared) fails at once
/// as a resolver error, which is `temperror`. Twin: with the key, DKIM passes (K1).
#[tokio::test]
async fn a_missing_record_is_not_a_network_read() {
    let mut no_key = table();
    no_key["txt"].as_object_mut().expect("the TXT table").remove("sel._domainkey.a.test");
    let raw = signed(rsa("rsa2048"), "sel");
    let checked = check(&no_key, &raw, client(), MAIL_FROM).await;
    assert_eq!(checked.dkim(), &DkimResult::PermError(not_found(ResponseCode::NXDomain)), "{checked:?}");
    assert_eq!(checked.dmarc_dkim, DmarcResult::None, "no DKIM pass, no DKIM temperror: {checked:?}");
    assert_eq!(checked.dmarc_spf, DmarcResult::Pass, "{checked:?}");
    assert_eq!(checked.misses, 0, "the negative answer is in the cache: {checked:?}");

    let dns = Arc::new(FakeDns::from_json(&no_key).expect("the table"));
    let bridge = DnsBridge::new(Arc::<FakeDns>::clone(&dns)).expect("a bridge");
    let unprepared: IpAddr = "192.0.2.99".parse().expect("an address");
    let iprev = bridge.resolver().verify_iprev(bridge.parameters(AuthCheck::Iprev, unprepared)).await;
    let IprevResult::TempError(Error::Dns(mail_auth::DnsError::Resolver(text))) = iprev.result() else {
        panic!("a read that the caches do not hold is a resolver error: {:?}", iprev.result());
    };
    assert_eq!(text, "no connections available", "the resolver has no name server");
    assert_eq!(bridge.misses(), 1, "the read missed the cache");
    assert!(dns.queries().is_empty(), "the check did not ask the fake: {:?}", dns.queries());

    let checked = check(&table(), &raw, client(), MAIL_FROM).await;
    assert_eq!(checked.dkim(), &DkimResult::Pass, "the twin: {checked:?}");
}

/// K3 (B2): the `rust-crypto` verifier of `mail-auth` passes an `rsa-sha256` signature of a 2048-bit key and of a
/// 1024-bit key, and an `ed25519-sha256` signature.
#[tokio::test]
async fn rust_crypto_verifies_the_key_kinds() {
    let ed_record = format!("v=DKIM1; k=ed25519; p={}", public_key("ed25519"));
    for (selector, record, raw) in [
        ("r2048", rsa_record("rsa2048"), signed(rsa("rsa2048"), "r2048")),
        ("r1024", rsa_record("rsa1024"), signed(rsa("rsa1024"), "r1024")),
        ("ed", ed_record, signed(ed25519(), "ed")),
    ] {
        let mut table = table();
        table["txt"][format!("{selector}._domainkey.a.test")] = json!([record]);
        let checked = check(&table, &raw, client(), MAIL_FROM).await;
        assert_eq!(checked.dkim(), &DkimResult::Pass, "{selector}: {checked:?}");
        assert_eq!(checked.misses, 0, "{selector}: {checked:?}");
    }
}

/// K4: the SPF terms `include`, `a`, `mx`, `exists` (with the macro `%{i}`) and `redirect` each pass from their
/// address, and an address that none names gets the `-all` of the redirect target. The 11th DNS term is `permerror`
/// (RFC 7208, section 4.6.4), and the walk does not look it up; the twin: the 10th term passes.
#[tokio::test]
async fn spf_terms_are_followed() {
    let table = json!({
        "txt": {
            "a.test": ["v=spf1 include:b.test a mx exists:%{i}.x.test redirect=c.test"],
            "b.test": ["v=spf1 ip4:198.51.100.7 -all"],
            "c.test": ["v=spf1 ip4:198.51.100.11 -all"],
            "many.test": ["v=spf1 a:n1.test a:n2.test a:n3.test a:n4.test a:n5.test a:n6.test a:n7.test a:n8.test a:n9.test a:n10.test a:n11.test -all"],
        },
        "a": {
            "a.test": ["198.51.100.8"],
            "mx1.a.test": ["198.51.100.9"],
            "198.51.100.10.x.test": ["127.0.0.2"],
            "n1.test": ["203.0.113.1"], "n2.test": ["203.0.113.2"], "n3.test": ["203.0.113.3"], "n4.test": ["203.0.113.4"],
            "n5.test": ["203.0.113.5"], "n6.test": ["203.0.113.6"], "n7.test": ["203.0.113.7"], "n8.test": ["203.0.113.8"],
            "n9.test": ["203.0.113.9"], "n10.test": ["203.0.113.10"], "n11.test": ["203.0.113.11"],
        },
        "mx": { "a.test": [[10, "mx1.a.test"]] },
    });
    let raw = BODY.as_bytes();
    for (address, expected) in [
        ("198.51.100.7", SpfResult::Pass),
        ("198.51.100.8", SpfResult::Pass),
        ("198.51.100.9", SpfResult::Pass),
        ("198.51.100.10", SpfResult::Pass),
        ("198.51.100.11", SpfResult::Pass),
        ("198.51.100.99", SpfResult::Fail),
    ] {
        let ip: IpAddr = address.parse().expect("an address");
        let checked = check(&table, raw, ip, MAIL_FROM).await;
        assert_eq!(checked.spf, expected, "{address}: {checked:?}");
        assert_eq!(checked.misses, 0, "{address}: {checked:?}");
    }

    let tenth: IpAddr = "203.0.113.10".parse().expect("an address");
    let checked = check(&table, raw, tenth, "ann@many.test").await;
    assert_eq!(checked.spf, SpfResult::Pass, "the 10th term: {checked:?}");
    let eleventh: IpAddr = "203.0.113.11".parse().expect("an address");
    let checked = check(&table, raw, eleventh, "ann@many.test").await;
    assert_eq!(checked.spf, SpfResult::PermError, "the 11th term: {checked:?}");
    let asked = |name: &str| checked.queries.iter().any(|(kind, queried)| kind == "a" && queried == name);
    assert!(asked("n10.test"), "the walk looks up the 10th term: {:?}", checked.queries);
    assert!(!asked("n11.test"), "the walk does not look up the 11th term: {:?}", checked.queries);
}

/// K5 (ruling 2, security C41): each failure of a lookup (`timeout`, `failed`, `dnssec_bogus`, `nsec`) of the SPF
/// record, the DKIM key, the `_dmarc` record and the PTR name gives `temperror` for that check, never `none`, `fail` or
/// `pass`. The twin: `nxdomain` and `no_records` give `none` (SPF, DMARC), the negative answer of B1 (DKIM:
/// `permerror`) and `permerror` (iprev).
#[tokio::test]
async fn a_failed_lookup_is_temperror() {
    let raw = signed(rsa("rsa2048"), "sel");
    for kind in ["timeout", "failed", "dnssec_bogus", "nsec"] {
        let checked = check(&with_fail("a.test", kind), &raw, client(), MAIL_FROM).await;
        assert_eq!(checked.spf, SpfResult::TempError, "SPF {kind}: {checked:?}");
        assert!(checked.count.failures > 0, "SPF {kind}: {checked:?}");

        let checked = check(&with_fail("sel._domainkey.a.test", kind), &raw, client(), MAIL_FROM).await;
        assert!(matches!(checked.dkim(), DkimResult::TempError(Error::Dns(mail_auth::DnsError::Resolver(_)))), "DKIM {kind}: {checked:?}");
        assert!(matches!(checked.dmarc_dkim, DmarcResult::TempError(_)), "DMARC of a DKIM temperror {kind}: {checked:?}");

        let checked = check(&with_fail("_dmarc.a.test", kind), &raw, client(), MAIL_FROM).await;
        assert!(matches!(checked.dmarc_dkim, DmarcResult::TempError(_)), "DMARC {kind}: {checked:?}");
        assert!(matches!(checked.dmarc_spf, DmarcResult::TempError(_)), "DMARC {kind}: {checked:?}");

        let checked = check(&with_fail("192.0.2.1", kind), &raw, client(), MAIL_FROM).await;
        assert!(matches!(checked.iprev, IprevResult::TempError(Error::Dns(mail_auth::DnsError::Resolver(_)))), "iprev {kind}: {checked:?}");
        assert_eq!(checked.count.failures, 1, "iprev {kind}: {checked:?}");
    }

    for (kind, code) in [("nxdomain", ResponseCode::NXDomain), ("no_records", ResponseCode::NoError)] {
        let checked = check(&with_fail("a.test", kind), &raw, client(), MAIL_FROM).await;
        assert_eq!(checked.spf, SpfResult::None, "SPF {kind}: {checked:?}");

        let checked = check(&with_fail("sel._domainkey.a.test", kind), &raw, client(), MAIL_FROM).await;
        assert_eq!(checked.dkim(), &DkimResult::PermError(not_found(code)), "DKIM {kind}: {checked:?}");

        let checked = check(&with_fail("_dmarc.a.test", kind), &raw, client(), MAIL_FROM).await;
        assert_eq!(checked.dmarc_dkim, DmarcResult::None, "DMARC {kind}: {checked:?}");
        assert_eq!(checked.dmarc_spf, DmarcResult::None, "DMARC {kind}: {checked:?}");

        let checked = check(&with_fail("192.0.2.1", kind), &raw, client(), MAIL_FROM).await;
        assert_eq!(checked.iprev, IprevResult::PermError(not_found(code)), "iprev {kind}: {checked:?}");
        assert_eq!(checked.count.failures, 0, "iprev {kind}: {checked:?}");
    }
}

/// The TXT names of `queries` that end with `suffix`.
fn txt_queries(queries: &[(String, String)], suffix: &str) -> BTreeSet<String> {
    queries.iter().filter(|(kind, name)| kind == "txt" && name.ends_with(suffix)).map(|(_, name)| name.clone()).collect()
}

/// K6: a message with 17 DKIM signatures of other selectors. The parse of `mail-auth` keeps the first 16; the bridge
/// looks up the keys of those 16 only, and each passes.
#[tokio::test]
async fn the_dkim_keys_are_those_that_mail_auth_reads() {
    let mut table = table();
    let mut raw = String::new();
    for n in 0..17 {
        table["txt"][format!("s{n}._domainkey.a.test")] = json!([rsa_record("rsa2048")]);
        raw.push_str(&signature(rsa("rsa2048"), &format!("s{n}")));
    }
    raw.push_str(BODY);
    let checked = check(&table, raw.as_bytes(), client(), MAIL_FROM).await;
    let kept: BTreeSet<String> = (0..16).map(|n| format!("s{n}")).collect();
    let passed: BTreeSet<String> = checked.dkim.iter().filter(|(_, result)| *result == DkimResult::Pass).map(|(s, _)| s.clone()).collect();
    assert_eq!(passed, kept, "{checked:?}");
    let expected: BTreeSet<String> = kept.iter().map(|s| format!("{s}._domainkey.a.test")).collect();
    assert_eq!(txt_queries(&checked.queries, "._domainkey.a.test"), expected, "the 17th key is not looked up");
    assert_eq!(checked.misses, 0, "{checked:?}");
}

/// `raw` with `sets` ARC sets of `fwd.test` (selectors `a1`, `a2`, …), each sealed after an ARC check from the caches
/// of `table`, so that each set after the first has `cv=pass`.
async fn chain(table: &Value, raw: &[u8], sets: usize) -> Vec<u8> {
    let mut raw = raw.to_vec();
    for n in 1..=sets {
        let dns = Arc::new(FakeDns::from_json(table).expect("the table"));
        let mut bridge = DnsBridge::new(Arc::<FakeDns>::clone(&dns)).expect("a bridge");
        bridge.prepare(client(), HELO, MAIL_FROM, FROM_DOMAIN, &raw).await;
        let message = AuthenticatedMessage::parse(&raw).expect("a message");
        let arc = bridge.resolver().verify_arc(bridge.parameters(AuthCheck::Arc, &message)).await;
        assert!(n == 1 || *arc.result() == DkimResult::Pass, "set {n}: {:?}", arc.result());
        let results = AuthenticationResults::new("fwd.test");
        let set = ArcSealer::from_key(rsa("rsa2048"))
            .domain("fwd.test")
            .selector(format!("a{n}"))
            .headers(SIGNED)
            .seal(&message, &results, &arc)
            .expect("an ARC set");
        let mut sealed = set.to_header().into_bytes();
        sealed.extend_from_slice(&raw);
        raw = sealed;
    }
    raw
}

/// K7 (the limit of the ARC keys): a chain of `MAX_ARC_KEYS + 1` sets has one key name more than the limit. The bridge
/// does not look it up, and the ARC check is `permerror` (`Refused`), never `temperror`. The twin: a chain of
/// `MAX_ARC_KEYS` sets passes, with each key looked up.
#[tokio::test]
async fn the_arc_keys_have_a_limit() {
    let mut table = table();
    let names: BTreeSet<String> = (1..=MAX_ARC_KEYS + 1).map(|n| format!("a{n}._domainkey.fwd.test")).collect();
    for name in &names {
        table["txt"][name.as_str()] = json!([rsa_record("rsa2048")]);
    }
    let signed = signed(rsa("rsa2048"), "sel");

    let raw = chain(&table, &signed, MAX_ARC_KEYS).await;
    let checked = check(&table, &raw, client(), MAIL_FROM).await;
    assert_eq!(checked.arc, DkimResult::Pass, "the twin: {checked:?}");
    let under: BTreeSet<String> = (1..=MAX_ARC_KEYS).map(|n| format!("a{n}._domainkey.fwd.test")).collect();
    assert_eq!(txt_queries(&checked.queries, "._domainkey.fwd.test"), under, "the twin");

    let raw = chain(&table, &signed, MAX_ARC_KEYS + 1).await;
    let checked = check(&table, &raw, client(), MAIL_FROM).await;
    assert_eq!(checked.arc, DkimResult::PermError(not_found(ResponseCode::Refused)), "{checked:?}");
    // The names in the order of the walk: the key of the last message signature (a11), then the seals from a1. The
    // eleventh name is a10.
    let refused = format!("a{MAX_ARC_KEYS}._domainkey.fwd.test");
    let looked_up: BTreeSet<String> = names.iter().filter(|name| **name != refused).cloned().collect();
    assert_eq!(txt_queries(&checked.queries, "._domainkey.fwd.test"), looked_up, "the name over the limit is not looked up");
    assert_eq!(checked.misses, 0, "{checked:?}");
}

/// K8 (the caches of each kind): one name has a DKIM key and an SPF record, and the SPF record of `a.test` includes
/// that name. The SPF check reads the SPF record and the DKIM check reads the key, so both pass, and no read misses.
/// One cache for all kinds keeps only the first record of the name, and the SPF check does not pass.
#[tokio::test]
async fn each_check_reads_its_own_record_kind() {
    let mut table = table();
    table["txt"]["a.test"] = json!(["v=spf1 include:sel._domainkey.a.test -all"]);
    table["txt"]["sel._domainkey.a.test"] = json!([rsa_record("rsa2048"), "v=spf1 ip4:192.0.2.1 -all"]);
    let raw = signed(rsa("rsa2048"), "sel");
    let checked = check(&table, &raw, client(), MAIL_FROM).await;
    assert_eq!(checked.spf, SpfResult::Pass, "{checked:?}");
    assert_eq!(checked.dkim(), &DkimResult::Pass, "{checked:?}");
    assert_eq!(checked.dmarc_dkim, DmarcResult::Pass, "{checked:?}");
    assert_eq!(checked.misses, 0, "{checked:?}");
}
