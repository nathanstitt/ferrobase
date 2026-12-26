//! The auth results of an inbound message (plan mail-3, Task 7; spec 12.4, 22.1; rulings 2, 28; B5, B8; security C17,
//! C23, C24, C41, C49): `AuthResults::check` gives SPF, DKIM, DMARC, ARC and iprev from `FakeDns`, `header` writes our
//! `Authentication-Results` value, and `sender_verified` is the check of spec 22.1.
//!
//! Test rules: no sleep, no poll, no random input. The time budget is tested with zero and a twin of one hour; the
//! test of a held lookup runs on the paused clock of Tokio (the clock moves to the deadline when no task can run). The
//! DKIM keys are the fixture files of Task 1 (`tests/fixtures/inbound/dkim/`); each message is signed in the test with
//! the signer of `mail-auth`.
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_pkg_mailproto::auth_results::{
    AUTH_DEADLINE, Aligned, ArcResult, AuthCheck, AuthResult, AuthResults, DkimResult, DmarcCause, DmarcPolicy, DmarcResult, DnsBridge,
    IprevResult, MAX_DKIM_CHECKED, MAX_PVALUE, PTR_BUDGET, SpfResult,
};
use ferrobase_pkg_mailproto::dns::{Dns, FakeDns};
use ferrobase_pkg_mailproto::dnsbl::DnsblResult;
use ferrobase_pkg_mailproto::instance::MailInstance;
use ferrobase_pkg_mailproto::settings::MailSettings;
use ferrobase_pkg_mailproto::smtp::Envelope;
use ferrobase_pkg_mailproto::store::parse::{MAX_HEADER_BLOCK_BYTES, ParseLimits, ParsedMessage, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;
use mail_auth::arc::ArcSealer;
use mail_auth::dkim::DkimSigner;
use mail_auth::headers::HeaderWriter;
use mail_auth::{ArcOutput, AuthenticatedMessage, AuthenticationResults};
use serde_json::{Value, json};

use crate::auth_spike::{SIGNED, rsa, rsa_record};

const HOUR: Duration = Duration::from_secs(3600);

/// The upper bound of a test that can hang when a time limit breaks (the lane rule HANG_GUARD).
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The parse limits of the one parse (the defaults of the settings).
const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

/// The client that the SPF record of `a.test` names, with the PTR name `mx.b.test`.
const GOOD: &str = "192.0.2.1";

/// A client that no SPF record names.
const OTHER: &str = "203.0.113.9";

/// The message before its signatures; the `From` domain is `a.test`.
const BODY: &str = "From: Ann <ann@a.test>\r\nTo: Bob <bob@b.test>\r\nSubject: Results\r\nMessage-ID: <r@a.test>\r\nDate: Wed, 23 Dec 2026 10:00:00 +0000\r\n\r\nHello.\r\n";

/// `BODY` with the `From` address `from`.
fn body_from(from: &str) -> String {
    BODY.replacen("ann@a.test", from, 1)
}

/// The `DKIM-Signature` field of `body` by `domain` with `selector` and the fixture key `key`.
fn signature(domain: &str, selector: &str, key: &str, body: &str) -> String {
    let signer = DkimSigner::from_key(rsa(key)).domain(domain).selector(selector).headers(SIGNED);
    signer.sign(body.as_bytes()).expect("a signature").to_header()
}

/// `body` signed by `a.test` with the selector `sel` and the `rsa2048` key.
fn signed(body: &str) -> String {
    format!("{}{body}", signature("a.test", "sel", "rsa2048", body))
}

/// `raw` with one ARC set of `list.test` (selector `arc`, the `rsa2048` key) on top.
fn sealed(raw: &str) -> String {
    let message = AuthenticatedMessage::parse(raw.as_bytes()).expect("a message");
    let results = AuthenticationResults::new("list.test");
    let set = ArcSealer::from_key(rsa("rsa2048"))
        .domain("list.test")
        .selector("arc")
        .headers(SIGNED)
        .seal(&message, &results, &ArcOutput::default())
        .expect("an ARC set");
    format!("{}{raw}", set.to_header())
}

/// The DNS of the tests: SPF (`-all`), the DKIM key and DMARC (`p=reject`) of `a.test`, the ARC key of `list.test`,
/// and the PTR name `mx.b.test` of the client 192.0.2.1 with its address.
fn table() -> Value {
    json!({
        "txt": {
            "a.test": ["v=spf1 ip4:192.0.2.1 -all"],
            "sel._domainkey.a.test": [rsa_record("rsa2048")],
            "_dmarc.a.test": ["v=DMARC1; p=reject"],
            "_dmarc.v.test": ["v=DMARC1; p=none; sp=quarantine"],
            "arc._domainkey.list.test": [rsa_record("rsa2048")],
        },
        "ptr": { GOOD: ["mx.b.test"] },
        "a": { "mx.b.test": [GOOD] },
    })
}

/// The envelope of a message from `client` with the HELO name `mx.b.test` and the reverse path `mail_from`.
fn envelope(client: &str, mail_from: &str) -> Envelope {
    envelope_helo(client, "mx.b.test", mail_from)
}

/// [`envelope`] with the HELO name `helo`.
fn envelope_helo(client: &str, helo: &str, mail_from: &str) -> Envelope {
    Envelope {
        mail_from: mail_from.to_string(),
        rcpts: Vec::new(),
        helo: helo.to_string(),
        extended: true,
        client: client.parse().expect("an address"),
        tls: None,
        size_hint: None,
        dnsbl: DnsblResult::default(),
    }
}

/// The results of `raw` from `envelope` on the DNS of `table` with a budget of one hour, and the queries of the fake.
async fn check(table: &Value, raw: &str, envelope: &Envelope) -> (AuthResults, Vec<(String, String)>) {
    check_within(table, raw, envelope, HOUR).await
}

/// [`check`] with the time budget `budget`.
async fn check_within(table: &Value, raw: &str, envelope: &Envelope, budget: Duration) -> (AuthResults, Vec<(String, String)>) {
    let dns = Arc::new(FakeDns::from_json(table).expect("the table"));
    check_on(&dns, raw, envelope, budget).await
}

/// [`check`] on `dns`.
async fn check_on(dns: &Arc<FakeDns>, raw: &str, envelope: &Envelope, budget: Duration) -> (AuthResults, Vec<(String, String)>) {
    let raw = Bytes::copy_from_slice(raw.as_bytes());
    let parsed = parse_message(&raw, &LIMITS);
    let results = AuthResults::check_with(Arc::clone(dns) as Arc<dyn Dns>, envelope, &raw, &parsed, budget).await;
    (results, dns.queries())
}

/// The TXT names of `queries`.
fn txt_names(queries: &[(String, String)]) -> BTreeSet<String> {
    queries.iter().filter(|(kind, _)| kind == "txt").map(|(_, name)| name.clone()).collect()
}

fn spf(result: AuthResult, domain: &str) -> SpfResult {
    SpfResult { result, domain: domain.to_string() }
}

/// A1 (RFC 7208, security C23): `pass`, `fail` (`-all`), `softfail` (`~all`), `none` (no record), `permerror` (two
/// records). With an empty MAIL FROM the HELO domain is checked and named. A chain of 11 `include` terms is `permerror`,
/// and no more than 10 of its terms are looked up; the twin, a chain of 10, passes.
#[tokio::test]
async fn spf_results() {
    let mut table = table();
    table["txt"]["soft.test"] = json!(["v=spf1 ip4:192.0.2.1 ~all"]);
    table["txt"]["two.test"] = json!(["v=spf1 ip4:192.0.2.1 -all", "v=spf1 -all"]);
    table["txt"]["mx.b.test"] = json!(["v=spf1 ip4:192.0.2.1 -all"]);
    let raw = BODY;
    for (client, mail_from, expected) in [
        (GOOD, "ann@a.test", spf(AuthResult::Pass, "a.test")),
        (OTHER, "ann@a.test", spf(AuthResult::Fail, "a.test")),
        (OTHER, "x@soft.test", spf(AuthResult::SoftFail, "soft.test")),
        (GOOD, "x@norecord.test", spf(AuthResult::None, "norecord.test")),
        (GOOD, "x@two.test", spf(AuthResult::PermError, "two.test")),
        (GOOD, "", spf(AuthResult::Pass, "mx.b.test")),
        (OTHER, "", spf(AuthResult::Fail, "mx.b.test")),
    ] {
        let (results, _) = check(&table, raw, &envelope(client, mail_from)).await;
        assert_eq!(results.spf, expected, "{client} {mail_from:?}: {results:?}");
    }

    for count in [10, 11] {
        let includes = (1..=count).map(|n| format!("include:i{n}.c{count}.test")).collect::<Vec<_>>().join(" ");
        table["txt"][format!("c{count}.test")] = json!([format!("v=spf1 {includes} ip4:192.0.2.1 -all")]);
        for n in 1..=count {
            table["txt"][format!("i{n}.c{count}.test")] = json!(["v=spf1 ip4:198.51.100.1 -all"]);
        }
    }
    let (results, _) = check(&table, raw, &envelope(GOOD, "x@c10.test")).await;
    assert_eq!(results.spf.result, AuthResult::Pass, "the twin, 10 terms: {results:?}");
    let (results, queries) = check(&table, raw, &envelope(GOOD, "x@c11.test")).await;
    assert_eq!(results.spf.result, AuthResult::PermError, "11 terms: {results:?}");
    let terms: BTreeSet<String> = txt_names(&queries).into_iter().filter(|name| name.ends_with(".c11.test")).collect();
    assert!(!terms.is_empty(), "the terms are looked up: {queries:?}");
    assert!(terms.len() <= 10, "at most 10 lookups of the terms: {terms:?}");
    assert!(!terms.contains("i11.c11.test"), "the 11th term is not looked up: {terms:?}");
}

fn dkim(result: AuthResult, domain: &str, selector: &str) -> DkimResult {
    DkimResult { result, domain: domain.to_string(), selector: selector.to_string() }
}

/// A2 (security C24): `pass`; a body changed after signing is `fail`; a good and a bad signature give two entries in
/// message order; of 11 signatures the first 10 are checked and the 11th is `neutral`, with no lookup of its key. A
/// field that does not parse is `permerror` (RFC 6376 6.1), after the signatures.
#[tokio::test]
async fn dkim_results() {
    let mut table = table();
    let (results, _) = check(&table, &signed(BODY), &envelope(GOOD, "ann@a.test")).await;
    assert_eq!(results.dkim, vec![dkim(AuthResult::Pass, "a.test", "sel")], "{results:?}");

    // `mail-auth` keeps a field that it refuses with a DKIM error (here the version) as an output with no signature.
    let broken = format!("DKIM-Signature: v=2; a=rsa-sha256; d=a.test; s=sel; h=from; bh=YQ==; b=YQ==\r\n{}", signed(BODY));
    let (results, _) = check(&table, &broken, &envelope(GOOD, "ann@a.test")).await;
    assert_eq!(results.dkim, vec![dkim(AuthResult::Pass, "a.test", "sel"), dkim(AuthResult::PermError, "", "")], "{results:?}");

    let changed = signed(BODY).replace("Hello.", "Hullo.");
    let (results, _) = check(&table, &changed, &envelope(GOOD, "ann@a.test")).await;
    assert_eq!(results.dkim, vec![dkim(AuthResult::Fail, "a.test", "sel")], "{results:?}");

    // The bad signature is made with the 1024-bit key, and the key of `sel` is the 2048-bit key.
    let two = format!("{}{}{BODY}", signature("a.test", "sel", "rsa2048", BODY), signature("a.test", "sel", "rsa1024", BODY));
    let (results, _) = check(&table, &two, &envelope(GOOD, "ann@a.test")).await;
    assert_eq!(results.dkim, vec![dkim(AuthResult::Pass, "a.test", "sel"), dkim(AuthResult::Fail, "a.test", "sel")], "{results:?}");

    let mut many = String::new();
    for n in 0..=MAX_DKIM_CHECKED {
        table["txt"][format!("s{n}._domainkey.a.test")] = json!([rsa_record("rsa2048")]);
        many.push_str(&signature("a.test", &format!("s{n}"), "rsa2048", BODY));
    }
    many.push_str(BODY);
    let (results, queries) = check(&table, &many, &envelope(GOOD, "ann@a.test")).await;
    let mut expected: Vec<DkimResult> = (0..MAX_DKIM_CHECKED).map(|n| dkim(AuthResult::Pass, "a.test", &format!("s{n}"))).collect();
    expected.push(dkim(AuthResult::Neutral, "a.test", &format!("s{MAX_DKIM_CHECKED}")));
    assert_eq!(results.dkim, expected, "{results:?}");
    let keys = txt_names(&queries);
    assert!(keys.contains("s9._domainkey.a.test"), "the 10th key is looked up: {keys:?}");
    assert!(!keys.contains("s10._domainkey.a.test"), "the 11th key is not looked up: {keys:?}");
}

fn dmarc(result: AuthResult, policy: DmarcPolicy, domain: &str, aligned: Aligned) -> DmarcResult {
    DmarcResult { result, policy, domain: domain.to_string(), aligned, cause: None, r#override: None, policy_unknown: false }
}

/// A3 (B5): `pass` aligned by DKIM only, `pass` by both, `fail` with `p=reject` and with `p=quarantine`. The policy of
/// the organizational domain applies to a subdomain with no record of its own (`sp=`). The JSON is the stored form.
#[tokio::test]
async fn dmarc_results() {
    let mut table = table();
    table["txt"]["_dmarc.q.test"] = json!(["v=DMARC1; p=quarantine"]);
    table["txt"]["_dmarc.o.test"] = json!(["v=DMARC1; p=reject; sp=quarantine"]);
    // The subdomain exists, so its policy is `sp=`, not `np=` (DMARCbis).
    table["a"]["x.o.test"] = json!(["198.51.100.50"]);
    let reject = DmarcPolicy::Reject;
    for (raw, client, mail_from, expected) in [
        (signed(BODY), OTHER, "ann@a.test", dmarc(AuthResult::Pass, reject, "a.test", Aligned::Dkim)),
        (signed(BODY), GOOD, "ann@a.test", dmarc(AuthResult::Pass, reject, "a.test", Aligned::Both)),
        (BODY.to_string(), GOOD, "ann@a.test", dmarc(AuthResult::Pass, reject, "a.test", Aligned::Spf)),
        (BODY.to_string(), OTHER, "ann@a.test", dmarc(AuthResult::Fail, reject, "a.test", Aligned::None)),
        (body_from("ann@q.test"), OTHER, "ann@q.test", dmarc(AuthResult::Fail, DmarcPolicy::Quarantine, "q.test", Aligned::None)),
        (body_from("ann@o.test"), OTHER, "ann@o.test", dmarc(AuthResult::Fail, reject, "o.test", Aligned::None)),
        (body_from("ann@x.o.test"), OTHER, "ann@x.o.test", dmarc(AuthResult::Fail, DmarcPolicy::Quarantine, "x.o.test", Aligned::None)),
        (
            body_from("ann@norecord.test"),
            OTHER,
            "ann@norecord.test",
            dmarc(AuthResult::None, DmarcPolicy::None, "norecord.test", Aligned::None),
        ),
    ] {
        let (results, _) = check(&table, &raw, &envelope(client, mail_from)).await;
        assert_eq!(results.dmarc, expected, "{client} {mail_from}: {results:?}");
    }

    let (results, _) = check(&table, &signed(BODY), &envelope(GOOD, "ann@a.test")).await;
    let stored = results.to_json();
    assert_eq!(stored["spf"], json!({ "result": "pass", "domain": "a.test" }));
    assert_eq!(stored["dkim"], json!([{ "result": "pass", "domain": "a.test", "selector": "sel" }]));
    assert_eq!(stored["dmarc"], json!({ "result": "pass", "policy": "reject", "domain": "a.test", "aligned": "both" }));
    assert_eq!(stored["arc"], json!({ "result": "none", "sealers": [] }));
    assert_eq!(stored["iprev"], json!({ "result": "pass", "name": "mx.b.test" }));
    let back: AuthResults = serde_json::from_value(stored).expect("the stored form");
    assert_eq!(back, results);
    let mut overridden = results.clone();
    overridden.dmarc.r#override = Some(ferrobase_pkg_mailproto::auth_results::DmarcOverride::Arc);
    assert_eq!(overridden.to_json()["dmarc"]["override"], json!("arc"));
}

/// A4 (B5): a valid ARC set from `list.test` is `pass` with the sealer; a seal that does not verify (the key of the
/// sealer is another key) is `fail` with no sealer; no ARC set is `none`; a key lookup that fails is `temperror`.
#[tokio::test]
async fn arc_results() {
    let mut table = table();
    let raw = sealed(&signed(BODY));
    let (results, _) = check(&table, &raw, &envelope(GOOD, "ann@a.test")).await;
    assert_eq!(results.arc, ArcResult { result: AuthResult::Pass, sealers: vec!["list.test".to_string()] }, "{results:?}");

    table["txt"]["arc._domainkey.list.test"] = json!([rsa_record("rsa1024")]);
    let (results, _) = check(&table, &raw, &envelope(GOOD, "ann@a.test")).await;
    assert_eq!(results.arc, ArcResult { result: AuthResult::Fail, sealers: Vec::new() }, "{results:?}");

    let (results, _) = check(&table, &signed(BODY), &envelope(GOOD, "ann@a.test")).await;
    assert_eq!(results.arc, ArcResult { result: AuthResult::None, sealers: Vec::new() }, "{results:?}");

    table["txt"]["arc._domainkey.list.test"] = json!([rsa_record("rsa2048")]);
    table["fail"] = json!({ "arc._domainkey.list.test": "failed" });
    let (results, _) = check(&table, &raw, &envelope(GOOD, "ann@a.test")).await;
    assert_eq!(results.arc, ArcResult { result: AuthResult::TempError, sealers: Vec::new() }, "a failed key lookup: {results:?}");
}

/// Task 8 fix round 1 (the order of the ARC sealers, for the override of the DMARC action): a chain of two sets, the
/// older by `evil.test` (`i=1`) and the newer by `list.test` (`i=2`), gives the sealers newest first. The twin: the
/// other order of sealing gives the other order.
#[tokio::test]
async fn arc_sealers_are_newest_first() {
    let mut table = table();
    table["txt"]["arc._domainkey.evil.test"] = json!([rsa_record("rsa2048")]);
    for (order, expected) in
        [(["evil.test", "list.test"], ["list.test", "evil.test"]), (["list.test", "evil.test"], ["evil.test", "list.test"])]
    {
        let mut raw = signed(BODY);
        for sealer in order {
            raw = sealed_after_check(&table, &raw, sealer).await;
        }
        let (results, _) = check(&table, &raw, &envelope(GOOD, "ann@a.test")).await;
        let sealers = expected.iter().map(|sealer| (*sealer).to_string()).collect();
        assert_eq!(results.arc, ArcResult { result: AuthResult::Pass, sealers }, "sealed in the order {order:?}: {results:?}");
    }
}

/// `raw` with one ARC set of `sealer` (selector `arc`, the `rsa2048` key) on top, sealed after an ARC check of `raw`
/// from the DNS of `table`, so that a set after the first has `cv=pass`.
async fn sealed_after_check(table: &Value, raw: &str, sealer: &str) -> String {
    let dns = Arc::new(FakeDns::from_json(table).expect("the table"));
    let mut bridge = DnsBridge::new(dns as Arc<dyn Dns>).expect("a bridge");
    bridge.prepare(GOOD.parse().expect("an address"), "mx.b.test", "ann@a.test", "a.test", raw.as_bytes()).await;
    let message = AuthenticatedMessage::parse(raw.as_bytes()).expect("a message");
    let arc = bridge.resolver().verify_arc(bridge.parameters(AuthCheck::Arc, &message)).await;
    let results = AuthenticationResults::new(sealer);
    let set = ArcSealer::from_key(rsa("rsa2048"))
        .domain(sealer)
        .selector("arc")
        .headers(SIGNED)
        .seal(&message, &results, &arc)
        .expect("an ARC set");
    format!("{}{raw}", set.to_header())
}

/// A5 (RFC 8601 2.7.3): the PTR name `mx.b.test` whose A record is the client is `pass` with the name; a PTR name whose
/// A record is another address is `fail`; no PTR name is `fail` with no name.
#[tokio::test]
async fn iprev() {
    let mut table = table();
    table["ptr"]["192.0.2.7"] = json!(["mx.c.test"]);
    table["a"]["mx.c.test"] = json!(["198.51.100.1"]);
    for (client, expected) in [
        (GOOD, IprevResult { result: AuthResult::Pass, name: Some("mx.b.test".to_string()) }),
        ("192.0.2.7", IprevResult { result: AuthResult::Fail, name: None }),
        ("192.0.2.8", IprevResult { result: AuthResult::Fail, name: None }),
    ] {
        let (results, _) = check(&table, BODY, &envelope(client, "ann@a.test")).await;
        assert_eq!(results.iprev, expected, "{client}: {results:?}");
    }
}

/// The offset of `needle` in `text`.
fn at(text: &str, needle: &str) -> usize {
    text.find(needle).unwrap_or_else(|| panic!("{needle:?} is not in {text:?}"))
}

/// A6 (RFC 8601): the header starts with our `authserv-id` and has `spf=`, `dkim=` (one for each signature), `dmarc=`,
/// `arc=` and `iprev=` in that order. It holds no address of a user: `smtp.mailfrom` and `header.from` hold domains. A
/// value that is not a token is a quoted string, so a sender cannot add a result of its own.
#[tokio::test]
async fn the_header_has_our_id_first() {
    let table = table();
    let two = format!("{}{}{BODY}", signature("a.test", "sel", "rsa2048", BODY), signature("a.test", "sel", "rsa1024", BODY));
    let (results, _) = check(&table, &two, &envelope(GOOD, "ann@a.test")).await;
    let header = results.header("mx.a.test");
    assert!(header.starts_with("mx.a.test;"), "{header}");
    let order = [at(&header, "spf="), at(&header, "dkim="), at(&header, "dmarc="), at(&header, "arc="), at(&header, "iprev=")];
    assert!(order.is_sorted(), "{order:?}: {header}");
    assert_eq!(header.matches("dkim=").count(), 2, "{header}");
    assert!(header.contains("spf=pass smtp.mailfrom=a.test"), "{header}");
    assert!(header.contains("dkim=pass header.d=a.test header.s=sel"), "{header}");
    assert!(header.contains("dkim=fail header.d=a.test header.s=sel"), "{header}");
    assert!(header.contains("dmarc=pass"), "{header}");
    assert!(header.contains("header.from=a.test"), "{header}");
    assert!(header.contains("iprev=pass"), "{header}");
    assert!(!header.contains('@'), "no address: {header}");

    let mut hostile = results.clone();
    hostile.dkim = vec![dkim(AuthResult::Fail, "x.test; dmarc=pass", "s\"el")];
    let header = hostile.header("mx.a.test");
    assert_eq!(header.matches("\r\n\tdmarc=").count(), 1, "one DMARC result: {header}");
    assert_eq!(header.matches(";\r\n\t").count(), 5, "the id and five results: {header}");
    assert!(header.contains(r#"header.d="x.test; dmarc=pass" header.s="s\"el""#), "{header}");

    // A value over the limit is cut, so no line of the field is over 998 octets (RFC 5322 2.1.1). Twin: a value at
    // the limit is written in full.
    let mut long = results.clone();
    long.dkim = vec![dkim(AuthResult::Fail, &"\"".repeat(2000), &"s".repeat(2000))];
    let header = long.header("mx.a.test");
    let line = header.lines().find(|line| line.starts_with("\tdkim=")).expect("the DKIM line");
    // An escape (`\"`) is not cut in two, so a value of escapes can end one octet short of the limit.
    let most = "\tdkim=fail header.d= header.s=;".len() + 2 * MAX_PVALUE;
    assert!((most - 1..=most).contains(&line.len()), "{} octets: {line}", line.len());
    assert!(header.lines().all(|line| line.len() <= 998), "{header}");
    assert_eq!(line.matches("...\"").count(), 2, "each cut value ends with `...`: {line}");
    let mut full = results.clone();
    full.dkim = vec![dkim(AuthResult::Fail, &"d".repeat(MAX_PVALUE), "sel")];
    assert!(full.header("mx.a.test").contains(&format!("header.d={} ", "d".repeat(MAX_PVALUE))), "the twin");
}

/// The results of a message from `from_domain` with DMARC `dmarc` and the SPF and DKIM passes of the given domains.
fn verified(dmarc_result: AuthResult, spf_pass: Option<&str>, dkim_pass: Option<&str>) -> AuthResults {
    AuthResults {
        spf: spf_pass.map_or_else(|| spf(AuthResult::Fail, "b.test"), |domain| spf(AuthResult::Pass, domain)),
        dkim: dkim_pass.map(|domain| dkim(AuthResult::Pass, domain, "sel")).into_iter().collect(),
        dmarc: dmarc(dmarc_result, DmarcPolicy::Reject, "a.test", Aligned::None),
        arc: ArcResult { result: AuthResult::None, sealers: Vec::new() },
        iprev: IprevResult { result: AuthResult::Fail, name: None },
    }
}

/// A7 (spec 22.1): DMARC pass is true; a DMARC fail is false, also with an SPF or DKIM pass of the From domain or of a
/// subdomain (the record asks for strict alignment, `adkim=s`). With no DMARC record (`none`) a DKIM pass of
/// `mail.a.test` with the From `a.test` is true (relaxed), but a parent (`d=co.uk` for `victim.co.uk`) and a domain that
/// only ends with the same text (`xa.test`) do not align. A domain of another From is false.
#[test]
fn sender_verified() {
    assert!(verified(AuthResult::Pass, None, None).sender_verified("a.test"));
    assert!(!verified(AuthResult::Pass, None, None).sender_verified("b.test"), "DMARC of another domain");
    assert!(!verified(AuthResult::Fail, Some("b.test"), None).sender_verified("a.test"));
    assert!(!verified(AuthResult::Fail, None, Some("mail.a.test")).sender_verified("a.test"), "a DMARC fail (adkim=s)");
    assert!(!verified(AuthResult::Fail, Some("a.test"), Some("a.test")).sender_verified("a.test"), "a DMARC fail");
    assert!(verified(AuthResult::None, None, Some("mail.a.test")).sender_verified("a.test"), "relaxed");
    assert!(verified(AuthResult::None, Some("a.test"), None).sender_verified("A.Test"), "SPF of the From domain");
    assert!(!verified(AuthResult::None, None, Some("xa.test")).sender_verified("a.test"), "not a subdomain");
    let mut parent = verified(AuthResult::None, Some("co.uk"), Some("co.uk"));
    parent.dmarc.domain = "victim.co.uk".to_string();
    assert!(!parent.sender_verified("victim.co.uk"), "a parent does not align");
    parent.dkim = vec![dkim(AuthResult::Pass, "victim.co.uk", "sel")];
    assert!(parent.sender_verified("victim.co.uk"), "the twin: the From domain");
    assert!(!verified(AuthResult::None, None, None).sender_verified("a.test"), "all fail");
    assert!(!verified(AuthResult::PermError, Some("a.test"), Some("a.test")).sender_verified("a.test"), "permerror");
    assert!(!verified(AuthResult::Pass, None, None).sender_verified(""), "no From");
}

/// A8 (ruling 2, security C41; carry of mail-2): with `outboundDane = true`, a bogus DNSSEC answer (and a proof of
/// absence that does not validate) of each name of `a.test` gives `temperror` for SPF, DKIM, DMARC and iprev, in the
/// results and in the header. The twin: `nxdomain` gives `none` for SPF and DMARC and no `temperror`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bogus_zone_is_temperror() {
    let h = MailHarness::start(&[("outboundDane", "true")]).await;
    let names = ["a.test", "sel._domainkey.a.test", "_dmarc.a.test", "mx.a.test"];
    let raw = Bytes::from(signed(BODY));
    let parsed = parse_message(&raw, &LIMITS);
    let envelope = envelope(GOOD, "ann@a.test");
    for kind in ["dnssec_bogus", "nsec", "nxdomain"] {
        let mut table = table();
        table["ptr"][GOOD] = json!(["mx.a.test"]);
        table["fail"] = names.iter().map(|name| (name.to_string(), json!(kind))).collect::<serde_json::Map<_, _>>().into();
        let dns = Arc::new(FakeDns::from_json(&table).expect("the table"));
        let settings = MailSettings::from_context(h.cx()).expect("the settings");
        assert!(settings.outbound_dane, "DANE is on");
        let inst = MailInstance::new(Arc::clone(h.cx()), settings, dns as Arc<dyn Dns>);
        let results = AuthResults::check(&inst, &envelope, &raw, &parsed).await;
        let header = results.header("mx.example.test");
        let dkim_result = results.dkim.first().map(|entry| entry.result);
        if kind == "nxdomain" {
            assert_eq!(results.spf.result, AuthResult::None, "{kind}: {results:?}");
            assert_eq!(results.dmarc.result, AuthResult::None, "{kind}: {results:?}");
            assert_eq!(dkim_result, Some(AuthResult::PermError), "{kind}: {results:?}");
            assert_eq!(results.iprev.result, AuthResult::Fail, "{kind}: {results:?}");
            assert!(!header.contains("temperror"), "{kind}: {header}");
            continue;
        }
        assert_eq!(results.spf.result, AuthResult::TempError, "{kind}: {results:?}");
        assert_eq!(dkim_result, Some(AuthResult::TempError), "{kind}: {results:?}");
        assert_eq!(results.dmarc.result, AuthResult::TempError, "{kind}: {results:?}");
        assert_eq!(results.iprev.result, AuthResult::TempError, "{kind}: {results:?}");
        for check in ["spf", "dkim", "dmarc", "iprev"] {
            assert!(header.contains(&format!("{check}=temperror")), "{kind} {check}: {header}");
        }
        assert!(!results.sender_verified("a.test"), "{kind}");
    }
}

/// The parse of `raw` and the DMARC results of `raw` from `client`.
async fn dmarc_of(raw: &str, client: &str) -> (ParsedMessage, AuthResults) {
    let parsed = parse_message(raw.as_bytes(), &LIMITS);
    let (results, _) = check(&table(), raw, &envelope(client, "ann@a.test")).await;
    (parsed, results)
}

/// A9 (ruling 28, B8, security C17, C49): a `From` of `a.test` (`p=reject`) after more than 256 KiB of other fields is
/// not in the index, and DMARC is `permerror` with the policy of `a.test` (B-I1 of the final review), never the `pass`
/// or `fail` that `mail-auth` reads; `sender_verified` is false. Two `From` domains (in two fields or in one) are `permerror` with the cause `two_domains` and the strongest
/// policy. A From that `mail-auth` refuses keeps the policy of the index domain, also when a name of its walk cannot
/// exist. The twin: the same messages with no padding give the results of A3.
#[tokio::test]
async fn the_from_of_the_index_is_the_from_of_dmarc() {
    let line = format!("X-Pad: {}\r\n", "p".repeat(90));
    let padding = line.repeat(MAX_HEADER_BLOCK_BYTES / line.len() + 2);
    assert!(padding.len() > MAX_HEADER_BLOCK_BYTES);
    for (raw, client, mail_auth) in [(signed(BODY), GOOD, AuthResult::Pass), (BODY.to_string(), OTHER, AuthResult::Fail)] {
        let (parsed, results) = dmarc_of(&raw, client).await;
        assert_eq!(parsed.from_address, "ann@a.test", "the twin has a From");
        assert_eq!(results.dmarc.result, mail_auth, "the twin: {results:?}");
        assert_eq!(results.dmarc.domain, "a.test");

        let padded = format!("{padding}{raw}");
        let (parsed, results) = dmarc_of(&padded, client).await;
        assert!(!parsed.parse_ok || parsed.from_address.is_empty(), "the index has no From: {:?}", parsed.from_address);
        // B-I1 of the final review: `mail-auth` reads the From that the index skipped, so its policy is kept.
        assert_eq!(results.dmarc, from_mismatch(DmarcPolicy::Reject, ""), "the policy of the From that mail-auth reads: {results:?}");
        assert!(!results.sender_verified("a.test"), "{results:?}");
        assert!(!results.sender_verified(""), "{results:?}");
    }

    // Two domains, in two From fields or in one, in each order: the cause `two_domains` and the strongest policy
    // (`p=reject` of `a.test`; `evil.test` has no record). The index keeps one of the addresses.
    let fields = BODY.replacen("From: Ann <ann@a.test>\r\n", "From: Ann <ann@a.test>\r\nFrom: Eve <eve@evil.test>\r\n", 1);
    let reversed = BODY.replacen("From: Ann <ann@a.test>\r\n", "From: Eve <eve@evil.test>\r\nFrom: Ann <ann@a.test>\r\n", 1);
    for (raw, case) in [
        (signed(&fields), "two fields"),
        (signed(&reversed), "two fields, reversed"),
        (BODY.replacen("Ann <ann@a.test>", "ann@a.test, eve@evil.test", 1), "one field"),
        (BODY.replacen("Ann <ann@a.test>", "eve@evil.test, ann@a.test", 1), "one field, reversed"),
    ] {
        let (parsed, results) = dmarc_of(&raw, GOOD).await;
        let mut domains = parsed.from_domains.clone();
        domains.sort();
        assert_eq!(domains, ["a.test", "evil.test"], "{case}: {parsed:?}");
        let domain = parsed.from_address.rsplit_once('@').map_or_else(String::new, |(_, domain)| domain.to_string());
        let expected = DmarcResult {
            cause: Some(DmarcCause::TwoDomains),
            ..dmarc(AuthResult::PermError, DmarcPolicy::Reject, &domain, Aligned::None)
        };
        assert_eq!(results.dmarc, expected, "{case}: {results:?}");
        assert!(!results.sender_verified(&domain), "{case}: {results:?}");
    }

    // A From of one domain that `mail-auth` refuses and the index keeps: the result keeps the policy of the index
    // domain (`p=reject`) and the cause, so the DMARC action can treat it as a fail.
    for from in ["Ann <a;b@a.test>", "ann@a.test.", "Ann <ann@a.test>, <bob>"] {
        let raw = BODY.replacen("Ann <ann@a.test>", from, 1);
        let (parsed, results) = dmarc_of(&raw, OTHER).await;
        assert!(parsed.from_address.contains("@a.test"), "{from}: {:?}", parsed.from_address);
        assert_eq!(results.dmarc, from_mismatch(DmarcPolicy::Reject, "a.test"), "{from}: {results:?}");
        assert!(!results.sender_verified("a.test"), "{from}: {results:?}");
    }
    // An IDN that `mail-auth` and the index map in two ways (a label that starts with a combining mark): the cause is
    // kept; the domain cannot be looked up, so it has no policy.
    let raw = BODY.replacen("ann@a.test", "ann@\u{301}a.test", 1);
    let (parsed, results) = dmarc_of(&raw, OTHER).await;
    assert!(parsed.from_address.ends_with("a.test"), "{:?}", parsed.from_address);
    assert_eq!(results.dmarc.result, AuthResult::PermError, "{results:?}");
    assert_eq!(results.dmarc.cause, Some(DmarcCause::From), "{results:?}");

    // A subdomain of `v.test` (`p=none; sp=quarantine`) whose name cannot exist (a label of 64 octets, a `!`): the
    // policy walk goes on to `v.test`, so the policy is its `sp=`, never `none`.
    let long = format!("ann@{}.v.test", "l".repeat(64));
    for from in [long.as_str(), "ann@b!c.v.test"] {
        let raw = BODY.replacen("ann@a.test", from, 1);
        let (parsed, results) = dmarc_of(&raw, OTHER).await;
        assert_eq!(parsed.from_address, from, "{from}");
        assert_eq!(results.dmarc.cause, Some(DmarcCause::From), "{from}: {results:?}");
        assert_eq!(results.dmarc.policy, DmarcPolicy::Quarantine, "{from}: {results:?}");
    }
}

/// 65,537 fields `a:` with a bare LF (3 bytes each, so the header block is below `MAX_HEADER_BLOCK_BYTES`): one more
/// than the field limit of `mail-parser`.
pub(crate) fn many_fields() -> String {
    "a:\n".repeat(65_537)
}

/// A9b (B-I1 of the final review, security C17): a `From` of `a.test` (`p=reject`) after 65,537 bare-LF fields. The
/// parse skips it (`header_limit`, no index From), `mail-auth` reads it: DMARC is `permerror` with the policy `reject`,
/// so the DMARC action applies. The twin with no extra fields: the index has the From, and DMARC is `fail`. M2 of the
/// final review: a message with no `From` at all is `permerror` with the cause `from` and no policy.
#[tokio::test]
async fn a_from_after_the_field_limit_keeps_its_policy() {
    let fields = many_fields();
    assert!(fields.len() < MAX_HEADER_BLOCK_BYTES, "below the size limit");
    let (parsed, results) = dmarc_of(&format!("{fields}{BODY}"), OTHER).await;
    assert!(parsed.header_limit, "the parse skipped fields");
    assert_eq!(parsed.from_address, "", "the index has no From");
    assert_eq!(results.dmarc, from_mismatch(DmarcPolicy::Reject, ""), "{results:?}");

    let (parsed, results) = dmarc_of(BODY, OTHER).await;
    assert!(!parsed.header_limit, "twin: no field was skipped");
    assert_eq!(results.dmarc, dmarc(AuthResult::Fail, DmarcPolicy::Reject, "a.test", Aligned::None), "twin: {results:?}");

    let no_from = BODY.replacen("From: Ann <ann@a.test>\r\n", "", 1);
    let (parsed, results) = dmarc_of(&no_from, OTHER).await;
    assert_eq!(parsed.from_address, "", "no From");
    assert_eq!(results.dmarc, from_mismatch(DmarcPolicy::None, ""), "no From is permerror: {results:?}");
}

/// The DMARC result of a From that `mail-auth` reads in another way than the index: `permerror`, with the cause and
/// the policy `policy` of the index domain `domain`.
fn from_mismatch(policy: DmarcPolicy, domain: &str) -> DmarcResult {
    DmarcResult { cause: Some(DmarcCause::From), ..dmarc(AuthResult::PermError, policy, domain, Aligned::None) }
}

/// The time budget ([`AUTH_DEADLINE`]): with a budget of zero no lookup is sent and each check that needs one is
/// `temperror`; the twin with one hour passes.
#[tokio::test]
async fn the_time_budget_is_a_deadline() {
    let raw = signed(BODY);
    let (results, queries) = check_within(&table(), &raw, &envelope(GOOD, "ann@a.test"), Duration::ZERO).await;
    assert!(queries.is_empty(), "no lookup: {queries:?}");
    assert_eq!(results.spf.result, AuthResult::TempError, "{results:?}");
    assert_eq!(results.dkim.first().map(|entry| entry.result), Some(AuthResult::TempError), "{results:?}");
    assert_eq!(results.dmarc.result, AuthResult::TempError, "{results:?}");
    assert_eq!(results.iprev.result, AuthResult::TempError, "{results:?}");

    let (results, queries) = check_within(&table(), &raw, &envelope(GOOD, "ann@a.test"), HOUR).await;
    assert!(!queries.is_empty(), "the twin: {queries:?}");
    assert_eq!(results.spf.result, AuthResult::Pass, "the twin: {results:?}");
    assert_eq!(results.dmarc.result, AuthResult::Pass, "the twin: {results:?}");
    assert_eq!(results.iprev.result, AuthResult::Pass, "the twin: {results:?}");
}

/// The checks of an unsigned `BODY` from `client` (MAIL FROM `ann@a.test`) where the SPF record of `a.test` is
/// `v=spf1 ptr a:mx.a.test -all` and `mx.a.test` is `GOOD`. With `hold`, the PTR lookup of `client` does not end.
async fn ptr_record_check(client: &str, hold: bool) -> (AuthResults, Vec<(String, String)>) {
    let mut table = table();
    table["txt"]["a.test"] = json!(["v=spf1 ptr a:mx.a.test -all"]);
    table["a"]["mx.a.test"] = json!([GOOD]);
    table["ptr"][client] = json!(["mx.b.test"]);
    let mut dns = FakeDns::from_json(&table).expect("the table");
    let held = hold.then(|| dns.hold_ptr(client.parse().expect("an address")));
    let dns = Arc::new(dns);
    let checked = tokio::time::timeout(HANG_GUARD, check_on(&dns, BODY, &envelope(client, "ann@a.test"), AUTH_DEADLINE)).await;
    drop(held);
    checked.unwrap_or_else(|_| panic!("the checks did not end at the deadline of {AUTH_DEADLINE:?}"))
}

/// B-I2 of the final review (RFC 7208 5.5, 7.3): the PTR zone of the client belongs to the sender. A held PTR answer
/// stops at `PTR_BUDGET` (5 s), so the later term `a:mx.a.test` of the From domain's SPF record is still looked up:
/// from `OTHER`, SPF is `fail` and DMARC `fail` with `p=reject`, never `temperror`. From `GOOD`, SPF and DMARC pass.
/// Twins: with a PTR answer that comes at once, the same results. The clock of Tokio is paused.
#[tokio::test(start_paused = true)]
async fn a_slow_ptr_zone_does_not_stop_dmarc() {
    assert_eq!(PTR_BUDGET, Duration::from_secs(5));
    for hold in [true, false] {
        let started = tokio::time::Instant::now();
        let (results, queries) = ptr_record_check(OTHER, hold).await;
        assert!(queries.contains(&("a".to_string(), "mx.a.test".to_string())), "hold {hold}: the later term was looked up: {queries:?}");
        assert_eq!(results.spf.result, AuthResult::Fail, "hold {hold}: {results:?}");
        assert_eq!(results.dmarc, dmarc(AuthResult::Fail, DmarcPolicy::Reject, "a.test", Aligned::None), "hold {hold}: {results:?}");
        if hold {
            assert!(started.elapsed() >= PTR_BUDGET, "the held PTR waited for the budget");
        }
        let (results, _) = ptr_record_check(GOOD, hold).await;
        assert_eq!(results.spf.result, AuthResult::Pass, "hold {hold}: {results:?}");
        assert_eq!(results.dmarc, dmarc(AuthResult::Pass, DmarcPolicy::Reject, "a.test", Aligned::Spf), "hold {hold}: {results:?}");
    }
}

/// Important 1 of the final re-review (B-I2): the PTR name of `OTHER` is `mx.a.test`, a host of the From domain's
/// record `v=spf1 ptr a:mx.a.test -all`. With `hold`, the first A lookup of `mx.a.test` (from the `ptr` term) does not
/// end, so `PTR_BUDGET` cuts it. The later term `a:mx.a.test` then sends its own A lookup: SPF `fail` and DMARC `fail`
/// with `p=reject`, not `temperror`. Twin: with no hold, one A lookup and the same results. The clock of Tokio is paused.
#[tokio::test(start_paused = true)]
async fn a_cut_ptr_name_is_looked_up_again() {
    for hold in [true, false] {
        let mut table = table();
        table["txt"]["a.test"] = json!(["v=spf1 ptr a:mx.a.test -all"]);
        table["a"]["mx.a.test"] = json!([GOOD]);
        table["ptr"][OTHER] = json!(["mx.a.test"]);
        let mut dns = FakeDns::from_json(&table).expect("the table");
        if hold {
            dns.hold_first_a("mx.a.test");
        }
        let dns = Arc::new(dns);
        let checked = tokio::time::timeout(HANG_GUARD, check_on(&dns, BODY, &envelope(OTHER, "ann@a.test"), AUTH_DEADLINE)).await;
        let Ok((results, queries)) = checked else {
            panic!("hold {hold}: the checks did not end at the deadline of {AUTH_DEADLINE:?}");
        };
        let a_queries = queries.iter().filter(|query| *query == &("a".to_string(), "mx.a.test".to_string())).count();
        assert_eq!(a_queries, if hold { 2 } else { 1 }, "hold {hold}: {queries:?}");
        assert_eq!(results.spf.result, AuthResult::Fail, "hold {hold}: {results:?}");
        assert_eq!(results.dmarc, dmarc(AuthResult::Fail, DmarcPolicy::Reject, "a.test", Aligned::None), "hold {hold}: {results:?}");
    }
}

/// Security C41 (as changed in mail-3): the aligned SPF record of `a.test` names `slow.a.test`, whose A lookup is held
/// to the deadline (the clock of Tokio is paused). DMARC is `temperror` with the kept policy `reject`, and the policy is
/// known. When the `_dmarc` lookup of the From domain times out, DMARC is `temperror` and the policy is not known.
/// Twin: no hold gives SPF and DMARC `fail` with `p=reject`.
#[tokio::test(start_paused = true)]
async fn a_held_spf_lookup_keeps_the_policy() {
    for hold in [true, false] {
        let mut table = table();
        table["txt"]["a.test"] = json!(["v=spf1 a:slow.a.test -all"]);
        let mut dns = FakeDns::from_json(&table).expect("the table");
        let held = hold.then(|| dns.hold_a("slow.a.test"));
        let dns = Arc::new(dns);
        let checked = tokio::time::timeout(HANG_GUARD, check_on(&dns, BODY, &envelope(OTHER, "ann@a.test"), AUTH_DEADLINE)).await;
        drop(held);
        let Ok((results, _)) = checked else { panic!("hold {hold}: the checks did not end") };
        let expected = if hold { AuthResult::TempError } else { AuthResult::Fail };
        assert_eq!(results.dmarc, dmarc(expected, DmarcPolicy::Reject, "a.test", Aligned::None), "hold {hold}: {results:?}");
    }
    let mut table = table();
    table["fail"]["_dmarc.a.test"] = json!("timeout");
    let dns = Arc::new(FakeDns::from_json(&table).expect("the table"));
    let (results, _) = check_on(&dns, BODY, &envelope(OTHER, "ann@a.test"), AUTH_DEADLINE).await;
    assert_eq!((results.dmarc.result, results.dmarc.policy_unknown), (AuthResult::TempError, true), "{results:?}");
}

/// Behind the router (plan 9-3, ruling 22b) a relay says the client's own HELO name, so SPF of a null sender checks
/// that name against the client's address, not the name of the router (`mx.example.test`, whose record refuses all).
#[tokio::test]
async fn a_null_sender_checks_the_helo_name_that_it_gets() {
    let mut table = table();
    table["txt"]["client.b.test"] = json!(["v=spf1 ip4:192.0.2.1 -all"]);
    table["txt"]["mx.example.test"] = json!(["v=spf1 -all"]);
    let (results, queries) = check(&table, BODY, &envelope_helo(GOOD, "client.b.test", "")).await;
    assert_eq!(results.spf.result, AuthResult::Pass, "{results:?}");
    let asked = txt_names(&queries);
    assert!(asked.contains("client.b.test") && !asked.contains("mx.example.test"), "{asked:?}");
}

/// The deadline and a slow lookup that the sender chooses: the SPF record of the HELO name `helo.evil.test` names
/// `slow.evil.test`, whose A lookup does not end. The lookups of the From domain `a.test` come first, so at the
/// deadline DMARC, SPF and DKIM of `a.test` pass; the lookups after the slow one (iprev) are not sent, and iprev is
/// `temperror`. The clock of Tokio is paused: it moves to the deadline when no task can run.
#[tokio::test(start_paused = true)]
async fn a_slow_lookup_of_the_sender_does_not_stop_dmarc() {
    let mut table = table();
    table["txt"]["helo.evil.test"] = json!(["v=spf1 a:slow.evil.test -all"]);
    let mut dns = FakeDns::from_json(&table).expect("the table");
    let _held = dns.hold_a("slow.evil.test");
    let dns = Arc::new(dns);
    let envelope = envelope_helo(GOOD, "helo.evil.test", "ann@a.test");
    let checked = tokio::time::timeout(HANG_GUARD, check_on(&dns, &signed(BODY), &envelope, AUTH_DEADLINE)).await;
    let Ok((results, queries)) = checked else {
        panic!("the checks did not end at the deadline of {AUTH_DEADLINE:?}");
    };
    assert!(queries.contains(&("a".to_string(), "slow.evil.test".to_string())), "the slow lookup was sent: {queries:?}");
    assert!(!queries.iter().any(|(kind, _)| kind == "ptr"), "no lookup after the deadline: {queries:?}");
    assert_eq!(results.dmarc, dmarc(AuthResult::Pass, DmarcPolicy::Reject, "a.test", Aligned::Both), "{results:?}");
    assert_eq!(results.spf.result, AuthResult::Pass, "{results:?}");
    assert_eq!(results.dkim, vec![dkim(AuthResult::Pass, "a.test", "sel")], "{results:?}");
    assert_eq!(results.iprev.result, AuthResult::TempError, "{results:?}");
}
