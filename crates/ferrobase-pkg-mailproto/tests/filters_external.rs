//! The ClamAV and rspamd steps of the filter chain (plan mail-3, Task 9; spec 14.1 steps 2 and 3; rulings 16-19, 25;
//! security C26, C44, C53): the `INSTREAM` protocol and its framing, a virus on each path, the failures and
//! `onError`, the actions and the score of rspamd, its headers and its password.
//!
//! Test rules: no sleep, no poll, no random input. clamd and rspamd are the in-process fakes of `test_support` on
//! loopback, port 0. The time limits are tested with `0s` against a fake that never answers, and with a twin of one
//! hour against a fake that answers (ruling 25).
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::test_id;
use ferrobase_pkg_mailproto::auth_results::{
    Aligned, ArcResult, AuthResult, AuthResults, DkimResult, DmarcPolicy, DmarcResult, IprevResult, SpfResult,
};
use ferrobase_pkg_mailproto::dns::{Dns, FakeDns};
use ferrobase_pkg_mailproto::dnsbl::DnsblResult;
use ferrobase_pkg_mailproto::filters::clamav::{Clamd, ClamdAddress, MAX_CHUNK, ScanResult};
use ferrobase_pkg_mailproto::filters::rspamd::{Rspamd, RspamdAction, RspamdAnswer};
use ferrobase_pkg_mailproto::filters::{FilterInput, FilterResult, InboundPath, ReasonCode, run_chain};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::instance::MailInstance;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::route::Recipient;
use ferrobase_pkg_mailproto::settings::MailSettings;
use ferrobase_pkg_mailproto::smtp::Envelope;
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, reasons_text, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, ParsedMessage, parse_message};
use ferrobase_pkg_mailproto::test_support::{EICAR, FakeClamd, FakeRspamd, MailHarness};
use serde_json::{Value, json};

/// The parse limits of the one parse (the defaults of the settings).
const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

/// The time limit of the twins: one hour (ruling 25).
const HOUR: Duration = Duration::from_secs(3600);

/// The transaction id of each test.
const ID: &str = "01JTESTTRANSACTION000000001";

/// The password of rspamd in the tests that set the secret.
const PASSWORD: &str = "rspamd-test-password-7";

/// The bytes of the fixture `name` of `tests/fixtures/inbound/filters/`.
fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inbound/filters").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// A clean message with no heuristic (score 0).
fn clean() -> Vec<u8> {
    fixture("clean.eml")
}

/// A message from `b.test` with the EICAR test text as the body of an attachment `eicar.txt` (7bit, as it is).
fn eicar() -> Vec<u8> {
    format!(
        "Message-ID: <eicar-1@b.test>\nDate: Wed, 23 Dec 2026 10:00:00 +0000\nFrom: Bob Sender <bob@b.test>\nTo: Ann <ann@a.test>\n\
         Subject: Test\nMIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=\"mix\"\n\n--mix\n\
         Content-Type: text/plain; charset=utf-8\n\nThe file is attached.\n--mix\nContent-Type: text/plain; name=\"eicar.txt\"\n\
         Content-Disposition: attachment; filename=\"eicar.txt\"\nContent-Transfer-Encoding: 7bit\n\n{EICAR}\n--mix--\n"
    )
    .into_bytes()
}

/// The settings of the defaults and `more` (each value a text, as the declaration has them).
fn settings(more: &[(&str, &str)]) -> MailSettings {
    let mut map: BTreeMap<String, Option<Value>> =
        BTreeMap::from([("hostname".to_string(), Some(json!("mx.a.test"))), ("outbound".to_string(), Some(json!("direct")))]);
    for (key, value) in more {
        map.insert((*key).to_string(), Some(json!(value)));
    }
    MailSettings::from_map(&map).expect("the settings parse")
}

/// The envelope of a client of `b.test` with the recipients `ann@a.test` and `team@a.test`.
fn envelope() -> Envelope {
    let rcpt = |address: &str, mailbox: &str| {
        (address.to_string(), Recipient::Mailbox { mailbox: mailbox.to_string(), address: format!("addr-{mailbox}") })
    };
    Envelope {
        mail_from: "bob@b.test".to_string(),
        rcpts: vec![rcpt("ann@a.test", "ann"), rcpt("team@a.test", "team")],
        helo: "mx.b.test".to_string(),
        extended: true,
        client: "192.0.2.1".parse().expect("an address"),
        tls: None,
        size_hint: None,
        dnsbl: DnsblResult::default(),
    }
}

/// The auth results with DMARC `result` and `policy` for `b.test`; SPF and DKIM pass, no ARC.
fn auth(result: AuthResult, policy: DmarcPolicy) -> AuthResults {
    AuthResults {
        spf: SpfResult { result: AuthResult::Pass, domain: "b.test".to_string() },
        dkim: vec![DkimResult { result: AuthResult::Pass, domain: "b.test".to_string(), selector: "sel".to_string() }],
        dmarc: DmarcResult {
            result,
            policy,
            domain: "b.test".to_string(),
            aligned: Aligned::None,
            cause: None,
            r#override: None,
            policy_unknown: false,
        },
        arc: ArcResult { result: AuthResult::None, sealers: Vec::new() },
        iprev: IprevResult { result: AuthResult::Pass, name: Some("mx.b.test".to_string()) },
    }
}

/// The auth results of a message that passes DMARC.
fn passing() -> AuthResults {
    auth(AuthResult::Pass, DmarcPolicy::Reject)
}

/// The parse of `raw`.
fn parse(raw: &[u8]) -> ParsedMessage {
    let parsed = parse_message(raw, &LIMITS);
    assert!(parsed.parse_ok, "the parse of the test message");
    parsed
}

/// A harness and an instance with the settings `more` and the secrets `secrets`.
async fn instance(more: &[(&str, &str)], secrets: &[(&str, &str)]) -> (MailHarness, Arc<MailInstance>) {
    let h = MailHarness::with_secrets(&[], secrets).await;
    let inst = instance_of(&h, settings(more));
    (h, inst)
}

/// An instance of the context of `h` with `settings` (which a test can set past the settings check).
fn instance_of(h: &MailHarness, settings: MailSettings) -> Arc<MailInstance> {
    let dns = Arc::new(FakeDns::from_json(&json!({})).expect("an empty table"));
    MailInstance::new(Arc::clone(h.cx()), settings, dns as Arc<dyn Dns>)
}

/// The chain for `raw` with `auth` on `path`, with no DNSBL listing.
async fn chain(inst: &MailInstance, raw: &[u8], auth: &AuthResults, path: InboundPath) -> FilterResult {
    chain_with(inst, raw, auth, &DnsblResult::default(), path).await
}

/// The chain for `raw` with `auth` and `dnsbl` on `path`.
async fn chain_with(inst: &MailInstance, raw: &[u8], auth: &AuthResults, dnsbl: &DnsblResult, path: InboundPath) -> FilterResult {
    let parsed = parse(raw);
    let envelope = envelope();
    let ours = vec!["a.test".to_string()];
    let raw = &bytes::Bytes::copy_from_slice(raw);
    let input = FilterInput { id: ID, envelope: &envelope, raw, parsed: &parsed, auth, dnsbl, our_domains: &ours };
    run_chain(inst, &input, path).await
}

/// The `code` field of each log line `event` of `log`, in order.
fn failure_codes<'a>(log: &'a ferrobase_testlog::Captured, event: &str) -> Vec<Option<&'a str>> {
    log.events.iter().filter(|line| line.field("event") == Some(event)).map(|line| line.field("code")).collect()
}

/// The check of `raw` by `rspamd` with `password`.
async fn check(rspamd: &Rspamd, raw: &[u8], password: Option<&str>) -> Result<RspamdAnswer, &'static str> {
    check_full(rspamd, raw, &envelope(), password).await
}

/// The check of `raw` by `rspamd` with the envelope `envelope` and no password.
async fn check_with(rspamd: &Rspamd, raw: &[u8], envelope: &Envelope) -> Result<RspamdAnswer, &'static str> {
    check_full(rspamd, raw, envelope, None).await
}

/// The check of `raw` by `rspamd` with `envelope` and `password`.
async fn check_full(rspamd: &Rspamd, raw: &[u8], envelope: &Envelope, password: Option<&str>) -> Result<RspamdAnswer, &'static str> {
    let parsed = parse(raw);
    let ours = vec!["a.test".to_string()];
    let dnsbl = DnsblResult::default();
    let auth = passing();
    let raw = &bytes::Bytes::copy_from_slice(raw);
    let input = FilterInput { id: ID, envelope, raw, parsed: &parsed, auth: &auth, dnsbl: &dnsbl, our_domains: &ours };
    rspamd.check(&input, password, ID).await
}

/// The clamd client of `addr` with the time limit `timeout`.
fn clamd(addr: std::net::SocketAddr, timeout: Duration) -> Clamd {
    let address = Clamd::parse(&format!("tcp://{addr}")).expect("a tcp address");
    Clamd::new(address, timeout)
}

/// The URL of a fake rspamd at `addr`.
fn url(addr: std::net::SocketAddr) -> String {
    format!("http://{addr}")
}

/// The verdict, the action and the reply of `result`.
fn reply(result: &FilterResult) -> (Verdict, Verdict, Option<u16>, Option<&str>, Option<&str>) {
    (result.verdict, result.action, result.smtp_reply, result.smtp_code.as_deref(), result.smtp_text.as_deref())
}

/// V1: the EICAR text is a virus. On port 25 the chain gives `reject` with `554 5.7.1 Virus found` (the action stays
/// `virus`) and ends: rspamd gets no request. On the webhook path the verdict is `virus`, with no SMTP code. The twin:
/// a clean message is `Clean` and `accept`. The log line of a virus does not name the virus.
#[tokio::test]
async fn eicar_is_a_virus() {
    let (fake, addr) = FakeClamd::start().await;
    assert_eq!(clamd(addr, HOUR).scan(&eicar()).await, ScanResult::Virus);
    assert_eq!(clamd(addr, HOUR).scan(&clean()).await, ScanResult::Clean);
    assert_eq!(fake.scans().len(), 2, "{:?}", fake.scans());

    let (rspamd, rspamd_addr) = FakeRspamd::start("no action", 0.0).await;
    let clamav = format!("tcp://{addr}");
    let rspamd_url = url(rspamd_addr);
    let (_h, inst) = instance(&[("clamav.address", &clamav), ("rspamd.url", &rspamd_url)], &[]).await;

    let (log, smtp) = ferrobase_testlog::capture_async(chain(&inst, &eicar(), &passing(), InboundPath::Smtp)).await;
    assert_eq!(reply(&smtp), (Verdict::Reject, Verdict::Virus, Some(554), Some("5.7.1"), Some("Virus found")), "{smtp:?}");
    assert!(smtp.reasons.iter().any(|reason| reason == "virus"), "{smtp:?}");
    assert!(rspamd.requests().is_empty(), "a virus on port 25 ends the chain");
    let found: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_virus_found")).collect();
    assert_eq!(found.len(), 1, "{:?}", log.events);
    assert_eq!(found.first().and_then(|event| event.field("id")), Some(ID));
    assert!(!format!("{:?}", log.events).contains("Eicar"), "the name of the virus is not logged");

    let webhook = chain(&inst, &eicar(), &passing(), InboundPath::Webhook).await;
    assert_eq!(reply(&webhook), (Verdict::Virus, Verdict::Virus, None, None, None), "{webhook:?}");

    let clean = chain(&inst, &clean(), &passing(), InboundPath::Smtp).await;
    assert_eq!(reply(&clean), (Verdict::Accept, Verdict::Accept, None, None, None), "{clean:?}");
    assert!(!clean.reasons.iter().any(|reason| reason == "virus"), "{clean:?}");
}

/// V2: the framing of `INSTREAM` (ruling 18; security C26): `zINSTREAM\0`, chunks of at most 64 KiB, then the zero
/// length, for a message of 200 KiB; a clean message is `Clean`. The same over a unix socket. The addresses of
/// `clamav.address`, and an answer that is not clean and not a virus.
#[tokio::test]
async fn instream_framing() {
    let mut raw = clean();
    raw.extend(std::iter::repeat_n(b"padding line of the message body.\n".as_slice(), 200 * 1024 / 34 + 1).flatten());
    assert!(raw.len() > 200 * 1024);
    let (fake, addr) = FakeClamd::start().await;
    assert_eq!(clamd(addr, HOUR).scan(&raw).await, ScanResult::Clean);
    let scans = fake.scans();
    let [scan] = scans.as_slice() else { panic!("one scan: {scans:?}") };
    assert!(scan.command_ok && scan.ended, "{:?}", (scan.command_ok, scan.ended, &scan.chunks));
    assert_eq!(MAX_CHUNK, 64 * 1024);
    let mut expected = vec![MAX_CHUNK; raw.len() / MAX_CHUNK];
    expected.push(raw.len() % MAX_CHUNK);
    assert_eq!(scan.chunks, expected);
    assert!(scan.bytes == raw, "the chunks hold the message");

    let dir = ferrobase_testlog::private_tempdir();
    let socket = dir.path().join("clamd.sock");
    let unix = FakeClamd::start_unix(&socket);
    let address = Clamd::parse(&format!("unix:{}", socket.display())).expect("a unix address");
    assert_eq!(address, ClamdAddress::Unix(socket.clone()));
    assert_eq!(Clamd::new(address.clone(), HOUR).scan(&raw).await, ScanResult::Clean);
    assert_eq!(Clamd::new(address, HOUR).scan(&eicar()).await, ScanResult::Virus);
    assert_eq!(unix.scans().len(), 2);

    assert_eq!(Clamd::parse("tcp://clamd.test:3310"), Some(ClamdAddress::Tcp("clamd.test:3310".to_string())));
    for refused in ["tcp://clamd.test", "tcp://:3310", "tcp://clamd.test:99999", "unix:", "unix:/", "unix:relative", "http://a:1"] {
        assert_eq!(Clamd::parse(refused), None, "{refused}");
    }

    let (_limit, addr) = FakeClamd::answering("INSTREAM size limit exceeded. ERROR").await;
    assert_eq!(clamd(addr, HOUR).scan(&raw).await, ScanResult::Failed("answer"));
}

/// V3: a clamd that does not answer or is down (Review Focus 4; security C44): `clamav.timeout = "0s"` is
/// `Failed("timeout")`, and the one-hour twin against a clamd that answers is `Clean`. With `onError = tempfail` (the
/// default) the chain gives `tempfail` with `451 4.7.1` and ends (rspamd gets no request); on the webhook path it is
/// `junk`. With `accept` the chain goes on to rspamd and accepts. A closed port is `Failed("connect")`.
#[tokio::test]
async fn clamd_failure() {
    let (_silent, silent_addr) = FakeClamd::silent().await;
    assert_eq!(clamd(silent_addr, Duration::ZERO).scan(&clean()).await, ScanResult::Failed("timeout"));
    let (_answers, answer_addr) = FakeClamd::start().await;
    assert_eq!(clamd(answer_addr, HOUR).scan(&clean()).await, ScanResult::Clean);

    // A socket path with no listener is a connection that fails each time (fix round 1, M-d: no port that another
    // test can take). A clamd that closes with no answer is `closed`.
    let dir = ferrobase_testlog::private_tempdir();
    let nobody = Clamd::new(ClamdAddress::Unix(dir.path().join("no-clamd.sock")), HOUR);
    assert_eq!(nobody.scan(&clean()).await, ScanResult::Failed("connect"));
    let (closing, closing_addr) = FakeClamd::closing().await;
    assert_eq!(clamd(closing_addr, HOUR).scan(&clean()).await, ScanResult::Failed("closed"));
    assert_eq!(closing.scans().len(), 1, "the fake read the scan before it closed");

    let (rspamd, rspamd_addr) = FakeRspamd::start("no action", 0.0).await;
    let clamav = format!("tcp://{silent_addr}");
    let rspamd_url = url(rspamd_addr);
    let base = [("clamav.address", clamav.as_str()), ("clamav.timeout", "0s"), ("rspamd.url", rspamd_url.as_str())];

    let (_h, tempfail) = instance(&base, &[]).await;
    let (log, smtp) = ferrobase_testlog::capture_async(chain(&tempfail, &clean(), &passing(), InboundPath::Smtp)).await;
    assert_eq!(
        reply(&smtp),
        (Verdict::Tempfail, Verdict::Tempfail, Some(451), Some("4.7.1"), Some(ferrobase_pkg_mailproto::filters::TEMPFAIL_TEXT)),
        "{smtp:?}"
    );
    assert!(rspamd.requests().is_empty(), "a tempfail ends the chain");
    let failed: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_clamav_failed")).collect();
    let lines: Vec<_> = failed.iter().map(|event| (event.field("code"), event.field("id"), event.level)).collect();
    assert_eq!(lines, [(Some("timeout"), Some(ID), tracing::Level::WARN)]);
    assert_eq!(smtp.reasons, ["clamav_tempfail"], "fix round 1, F-B: the reason of the tempfail");
    // On the webhook path the copy is kept as junk with the reason, so the row shows that it was not scanned. A failure
    // still ends the chain there (ruling I-1): one step started (ClamAV).
    let steps = *tempfail.filter_steps().borrow();
    let webhook = chain(&tempfail, &clean(), &passing(), InboundPath::Webhook).await;
    assert_eq!(reply(&webhook), (Verdict::Junk, Verdict::Tempfail, None, None, None), "{webhook:?}");
    assert_eq!(webhook.reasons, ["clamav_tempfail"], "{webhook:?}");
    assert_eq!(*tempfail.filter_steps().borrow() - steps, 1, "a failure ends the chain on the webhook path");
    assert!(rspamd.requests().is_empty(), "a failure ends the chain on the webhook path");

    let mut accept = base.to_vec();
    accept.push(("clamav.onError", "accept"));
    let (_h, accepting) = instance(&accept, &[]).await;
    let smtp = chain(&accepting, &clean(), &passing(), InboundPath::Smtp).await;
    assert_eq!(reply(&smtp), (Verdict::Accept, Verdict::Accept, None, None, None), "{smtp:?}");
    assert_eq!(rspamd.requests().len(), 1, "with accept the chain goes on to rspamd");
    assert_eq!(smtp.reasons, ["clamav_error"], "fix round 1, M-c: an accepted failure leaves a reason");
}

/// V4: the actions of rspamd map as spec 14.1 says; its score replaces the built-in score, and the built-in reasons
/// stay. An action never lowers the action before it (a DMARC `quarantine`, a DMARC `reject` on the webhook path).
#[tokio::test]
async fn rspamd_actions() {
    // Fix round 1, F-C: each action but `no action` adds the reason `rspamd_<action>` after the built-in reasons.
    let cases = [
        ("reject", Verdict::Reject, Some(550), Some("5.7.1"), Some("rspamd_reject")),
        ("soft reject", Verdict::Tempfail, Some(451), Some("4.7.1"), Some("rspamd_soft_reject")),
        ("add header", Verdict::Junk, None, None, Some("rspamd_add_header")),
        ("rewrite subject", Verdict::Junk, None, None, Some("rspamd_rewrite_subject")),
        ("greylist", Verdict::Tempfail, Some(451), Some("4.7.1"), Some("rspamd_greylist")),
        ("no action", Verdict::Accept, None, None, None),
    ];
    for (action, verdict, code, status, reason) in cases {
        let (_fake, addr) = FakeRspamd::start(action, 0.5).await;
        let rspamd_url = url(addr);
        let (_h, inst) = instance(&[("rspamd.url", &rspamd_url)], &[]).await;
        // The fixture has no `Date`: the built-in score is 1 with the reason `no_date`.
        let result = chain(&inst, &fixture("no-date.eml"), &passing(), InboundPath::Smtp).await;
        assert_eq!((result.verdict, result.action, result.smtp_reply, result.smtp_code.as_deref()), (verdict, verdict, code, status));
        assert!((result.score - 0.5).abs() < f64::EPSILON, "{action}: the score of rspamd replaces the score: {result:?}");
        let expected: Vec<&str> = std::iter::once("no_date").chain(reason).collect();
        assert_eq!(result.reasons, expected, "{action}: the built-in reasons stay");
    }

    let parsed = [
        ("reject", RspamdAction::Reject),
        ("soft reject", RspamdAction::SoftReject),
        ("add header", RspamdAction::AddHeader),
        ("rewrite subject", RspamdAction::RewriteSubject),
        ("greylist", RspamdAction::Greylist),
        ("no action", RspamdAction::NoAction),
    ];
    for (text, action) in parsed {
        assert_eq!(RspamdAction::parse(text), Some(action), "{text}");
    }

    // A high score of rspamd with `no action` is `reject` by the threshold; a low one replaces a high built-in score.
    let (_high, addr) = FakeRspamd::start("no action", 20.0).await;
    let rspamd_url = url(addr);
    let (_h, inst) = instance(&[("rspamd.url", &rspamd_url)], &[]).await;
    let result = chain(&inst, &clean(), &passing(), InboundPath::Smtp).await;
    assert_eq!((result.verdict, result.action), (Verdict::Reject, Verdict::Accept), "{result:?}");

    // `no action` and `add header` do not lower a DMARC `quarantine` (`junk`) or a webhook DMARC `reject`.
    let (_none, addr) = FakeRspamd::start("no action", 0.0).await;
    let rspamd_url = url(addr);
    let (_h, inst) = instance(&[("rspamd.url", &rspamd_url)], &[]).await;
    let quarantine = auth(AuthResult::Fail, DmarcPolicy::Quarantine);
    let result = chain(&inst, &clean(), &quarantine, InboundPath::Smtp).await;
    assert_eq!((result.verdict, result.action), (Verdict::Junk, Verdict::Junk), "{result:?}");
    let reject = auth(AuthResult::Fail, DmarcPolicy::Reject);
    let result = chain(&inst, &clean(), &reject, InboundPath::Webhook).await;
    assert_eq!((result.verdict, result.action), (Verdict::Junk, Verdict::Reject), "{result:?}");
    let (_junk, addr) = FakeRspamd::start("add header", 0.0).await;
    let rspamd_url = url(addr);
    let (_h, inst) = instance(&[("rspamd.url", &rspamd_url)], &[]).await;
    let result = chain(&inst, &clean(), &reject, InboundPath::Webhook).await;
    assert_eq!((result.verdict, result.action), (Verdict::Junk, Verdict::Reject), "{result:?}");
    assert_eq!(result.reasons, ["dmarc_reject", "rspamd_add_header"], "the reason stays when the action does not change");
}

/// V5: an rspamd that does not answer or answers badly (Review Focus 4; security C44): `rspamd.timeout = "0s"` is
/// `timeout`, and the one-hour twin is an answer. The default `onError = accept` keeps the verdict and the built-in
/// score; `tempfail` gives `tempfail`. An answer that is not JSON and an action that spec 14.1 does not name are
/// failures.
#[tokio::test]
async fn rspamd_failure() {
    let (_silent, silent_addr) = FakeRspamd::silent().await;
    let zero = Rspamd::new(&url(silent_addr), Duration::ZERO, "mx.a.test").expect("a client");
    assert_eq!(check(&zero, &clean(), None).await, Err("timeout"));
    let (_answers, answer_addr) = FakeRspamd::start("no action", 1.5).await;
    let hour = Rspamd::new(&url(answer_addr), HOUR, "mx.a.test").expect("a client");
    assert_eq!(check(&hour, &clean(), None).await, Ok(RspamdAnswer { action: RspamdAction::NoAction, score: 1.5 }));

    let (_text, text_addr) = FakeRspamd::answering("this is not JSON").await;
    let text = Rspamd::new(&url(text_addr), HOUR, "mx.a.test").expect("a client");
    assert_eq!(check(&text, &clean(), None).await, Err("json"));
    let (_other, other_addr) = FakeRspamd::start("discard", 1.0).await;
    let other = Rspamd::new(&url(other_addr), HOUR, "mx.a.test").expect("a client");
    assert_eq!(check(&other, &clean(), None).await, Err("action"));
    let (_no_score, no_score_addr) = FakeRspamd::answering(r#"{"action":"no action"}"#).await;
    let no_score = Rspamd::new(&url(no_score_addr), HOUR, "mx.a.test").expect("a client");
    assert_eq!(check(&no_score, &clean(), None).await, Err("json"));

    // Fix round 1, M-a: the silent rspamd with `0s` is a time-out; the rspamd that answers no JSON gets one hour, so the
    // chain sees the `json` failure. Each log line names its kind.
    for (addr, timeout, kind) in [(silent_addr, "0s", "timeout"), (text_addr, "1h", "json")] {
        let rspamd_url = url(addr);
        let base = [("rspamd.url", rspamd_url.as_str()), ("rspamd.timeout", timeout)];
        let (_h, accepting) = instance(&base, &[]).await;
        let result = chain(&accepting, &fixture("no-date.eml"), &passing(), InboundPath::Smtp).await;
        assert_eq!(reply(&result), (Verdict::Accept, Verdict::Accept, None, None, None), "{addr}: {result:?}");
        assert!((result.score - 1.0).abs() < f64::EPSILON, "{addr}: the built-in score stays: {result:?}");
        assert_eq!(result.reasons, ["no_date", "rspamd_error"], "{kind}: fix round 1, M-c");

        let mut tempfail = base.to_vec();
        tempfail.push(("rspamd.onError", "tempfail"));
        let (_h, failing) = instance(&tempfail, &[]).await;
        let (log, result) = ferrobase_testlog::capture_async(chain(&failing, &clean(), &passing(), InboundPath::Smtp)).await;
        assert_eq!((result.verdict, result.smtp_reply, result.smtp_code.as_deref()), (Verdict::Tempfail, Some(451), Some("4.7.1")));
        assert_eq!(result.reasons, ["rspamd_tempfail"], "{kind}: fix round 1, F-B");
        let codes: Vec<_> =
            log.events.iter().filter(|event| event.field("event") == Some("mail_rspamd_failed")).map(|event| event.field("code")).collect();
        assert_eq!(codes, [Some(kind)]);
    }
}

/// Ruling I-1 (fix round 1): on the webhook path an rspamd `soft reject` or `greylist` keeps the action `tempfail`
/// (the copy is stored as junk) and does not end the chain: the registry step starts after it. On port 25 the same
/// answer ends the chain (`451`). A failure of rspamd with `onError = tempfail` ends the chain on both paths.
#[tokio::test]
async fn a_webhook_soft_reject_goes_on() {
    for action in ["soft reject", "greylist"] {
        let (_fake, addr) = FakeRspamd::start(action, 0.0).await;
        let rspamd_url = url(addr);
        let (_h, inst) = instance(&[("rspamd.url", &rspamd_url)], &[]).await;
        let steps = |inst: &MailInstance| *inst.filter_steps().borrow();
        let before = steps(&inst);
        let webhook = chain(&inst, &clean(), &passing(), InboundPath::Webhook).await;
        assert_eq!((webhook.verdict, webhook.action), (Verdict::Junk, Verdict::Tempfail), "{action}: {webhook:?}");
        assert_eq!(steps(&inst) - before, 3, "{action}: ClamAV, rspamd and the registry started on the webhook path");
        let before = steps(&inst);
        let smtp = chain(&inst, &clean(), &passing(), InboundPath::Smtp).await;
        assert_eq!((smtp.verdict, smtp.smtp_reply), (Verdict::Tempfail, Some(451)), "{action}: {smtp:?}");
        assert_eq!(steps(&inst) - before, 2, "{action}: the registry did not start on port 25");
    }

    let (_text, addr) = FakeRspamd::answering("this is not JSON").await;
    let rspamd_url = url(addr);
    let (_h, inst) = instance(&[("rspamd.url", &rspamd_url), ("rspamd.onError", "tempfail")], &[]).await;
    let before = *inst.filter_steps().borrow();
    let webhook = chain(&inst, &clean(), &passing(), InboundPath::Webhook).await;
    assert_eq!((webhook.verdict, webhook.action), (Verdict::Junk, Verdict::Tempfail), "{webhook:?}");
    assert_eq!(*inst.filter_steps().borrow() - before, 2, "a failure ends the chain on the webhook path");
}

/// Fix round 1, M-b: the failure paths that the fakes do not reach. A secret store that cannot be read, an envelope
/// value that is not a header value, a `clamav.address` that `Clamd::parse` refuses and an rspamd URL that
/// `Rspamd::new` refuses are each a failure of the step, with `onError` and a log line of the kind.
#[tokio::test]
async fn failure_paths_of_the_steps() {
    let (rspamd, addr) = FakeRspamd::start("reject", 30.0).await;
    let rspamd_url = url(addr);
    let h = MailHarness::with_failing_secrets(&[]).await;
    let mut failing = settings(&[("rspamd.url", &rspamd_url), ("rspamd.onError", "tempfail")]);
    let inst = instance_of(&h, failing.clone());
    let (log, result) = ferrobase_testlog::capture_async(chain(&inst, &clean(), &passing(), InboundPath::Smtp)).await;
    assert_eq!(result.verdict, Verdict::Tempfail, "{result:?}");
    assert_eq!(result.reasons, ["rspamd_tempfail"]);
    assert_eq!(failure_codes(&log, "mail_rspamd_failed"), [Some("secret")]);
    assert!(rspamd.requests().is_empty(), "no request without the secret");

    let client = Rspamd::new(&rspamd_url, HOUR, "mx.a.test").expect("a client");
    let mut bad = envelope();
    bad.helo = "mx\u{1}.b.test".to_string();
    assert_eq!(check_with(&client, &clean(), &bad).await, Err("header"));
    assert_eq!(check_with(&client, &clean(), &envelope()).await.map(|answer| answer.action), Ok(RspamdAction::Reject));

    // The settings check refuses these values; a value set past it is a failure of each call, never a panic.
    let h = MailHarness::start(&[]).await;
    failing.rspamd_url = Some("http://rspamd.test/?key=1".to_string());
    failing.clamav_address = Some("tcp://clamd.test".to_string());
    failing.clamav_on_error = ferrobase_pkg_mailproto::settings::FailureAction::Accept;
    let inst = instance_of(&h, failing);
    let (log, result) = ferrobase_testlog::capture_async(chain(&inst, &clean(), &passing(), InboundPath::Smtp)).await;
    assert_eq!(result.verdict, Verdict::Tempfail, "{result:?}");
    assert_eq!(result.reasons, ["clamav_error", "rspamd_tempfail"]);
    assert_eq!(failure_codes(&log, "mail_clamav_failed"), [Some("address")]);
    assert_eq!(failure_codes(&log, "mail_rspamd_failed"), [Some("url")]);
}

/// Fix round 1, M-e: `rspamd.url` with a query, a fragment or user info is refused by the settings check, each with its
/// own text, and by `Rspamd::new`; `checkv2` is joined to the path of the URL.
#[tokio::test]
async fn rspamd_url_rules() {
    for (refused, why) in [
        ("http://rspamd.test/?key=1", "query"),
        ("http://rspamd.test/#part", "fragment"),
        ("http://user:pw@rspamd.test/", "user"),
        ("http://user@rspamd.test/", "user"),
        ("ftp://rspamd.test/", "http"),
    ] {
        let mut map: BTreeMap<String, Option<Value>> =
            BTreeMap::from([("hostname".to_string(), Some(json!("mx.a.test"))), ("outbound".to_string(), Some(json!("direct")))]);
        map.insert("rspamd.url".to_string(), Some(json!(refused)));
        let error = MailSettings::from_map(&map).expect_err(refused);
        assert_eq!(error.key, "rspamd.url", "{refused}");
        assert!(error.why.contains(why), "{refused}: {}", error.why);
        assert!(!error.why.contains("pw"), "{refused}: the error does not repeat the value");
        assert_eq!(Rspamd::new(refused, HOUR, "mx.a.test").map(|_| ()), Err("url"), "{refused}");
    }

    let (fake, addr) = FakeRspamd::start("no action", 0.0).await;
    for (base, path) in [
        (format!("http://{addr}"), "/checkv2"),
        (format!("http://{addr}/"), "/checkv2"),
        (format!("http://{addr}/rspamd"), "/rspamd/checkv2"),
        (format!("http://{addr}/rspamd/"), "/rspamd/checkv2"),
    ] {
        assert_eq!(settings(&[("rspamd.url", &base)]).rspamd_url.as_deref(), Some(base.as_str()), "the settings take {base}");
        let client = Rspamd::new(&base, HOUR, "mx.a.test").expect("a client");
        let before = fake.requests().len();
        assert!(check(&client, &clean(), None).await.is_ok(), "{base}");
        let requests = fake.requests();
        assert_eq!(requests.get(before).map(|request| request.path.as_str()), Some(path), "{base}");
    }
}

/// Fix round 1, F-B and F-C: the reasons of the steps keep their place when the list is full (16 reasons of the DNSBL):
/// `virus` and `rspamd_reject` are both kept, and the list stays at 16.
#[tokio::test]
async fn step_reasons_keep_their_place() {
    let (_clamd, clamd_addr) = FakeClamd::start().await;
    let (_rspamd, rspamd_addr) = FakeRspamd::start("reject", 0.0).await;
    let clamav = format!("tcp://{clamd_addr}");
    let rspamd_url = url(rspamd_addr);
    let (_h, inst) = instance(&[("clamav.address", &clamav), ("rspamd.url", &rspamd_url), ("dnsbl.action", "score")], &[]).await;
    let zones: Vec<String> = (0..20).map(|zone| format!("zone{zone}.test")).collect();
    let dnsbl = DnsblResult { listed: zones };
    let result = chain_with(&inst, &eicar(), &passing(), &dnsbl, InboundPath::Webhook).await;
    assert_eq!(result.verdict, Verdict::Virus, "{result:?}");
    assert_eq!(result.reasons.len(), ferrobase_pkg_mailproto::filters::builtin::MAX_REASONS, "{result:?}");
    let last: Vec<&str> = result.reasons.iter().skip(14).map(ReasonCode::as_str).collect();
    assert_eq!(last, ["virus", "rspamd_reject"], "{result:?}");
    assert_eq!(result.reasons.first().map(ReasonCode::as_str), Some("dnsbl_zone0_test"));
}

/// Task 9 fix round 2, N-1: each reason code that the chain can give is a code that the index row takes
/// (`store::deliver::reasons_text`: 1 to 64 characters of `[a-z0-9_]`). The codes come from real chain results: every
/// heuristic, the DMARC actions, DNSBL zones with capitals, dots, dashes and a zone of 100 characters, a virus, each
/// rspamd action and each failure kind.
#[tokio::test]
async fn every_reason_fits_the_index_row() {
    let (_clamd, clamd_addr) = FakeClamd::start().await;
    let (_silent, silent_addr) = FakeClamd::silent().await;
    let clamav = format!("tcp://{clamd_addr}");
    let silent = format!("tcp://{silent_addr}");
    let long_zone = format!("{}.Example-Zone.test", "Z".repeat(80));
    let zones = DnsblResult { listed: vec!["BL.Zen-1.test".to_string(), long_zone] };
    let mut seen: Vec<ReasonCode> = Vec::new();
    let mut results = Vec::new();

    for (action, policy) in [("reject", DmarcPolicy::Reject), ("soft reject", DmarcPolicy::Quarantine), ("add header", DmarcPolicy::None)] {
        let (_rspamd, addr) = FakeRspamd::start(action, 0.0).await;
        let rspamd_url = url(addr);
        let more = [("clamav.address", clamav.as_str()), ("rspamd.url", rspamd_url.as_str()), ("dnsbl.action", "score")];
        let (_h, inst) = instance(&more, &[]).await;
        let failing = auth(AuthResult::Fail, policy);
        results.push(chain_with(&inst, &fixture("all.eml"), &failing, &zones, InboundPath::Webhook).await);
        results.push(chain_with(&inst, &eicar(), &passing(), &zones, InboundPath::Webhook).await);
    }
    for (action, on_error) in [("rewrite subject", "accept"), ("greylist", "tempfail")] {
        let (_rspamd, addr) = FakeRspamd::start(action, 0.0).await;
        let rspamd_url = url(addr);
        let more = [
            ("clamav.address", silent.as_str()),
            ("clamav.timeout", "0s"),
            ("clamav.onError", on_error),
            ("rspamd.url", rspamd_url.as_str()),
        ];
        let (_h, inst) = instance(&more, &[]).await;
        results.push(chain(&inst, &clean(), &passing(), InboundPath::Webhook).await);
    }
    let (_text, text_addr) = FakeRspamd::answering("this is not JSON").await;
    for on_error in ["accept", "tempfail"] {
        let rspamd_url = url(text_addr);
        let (_h, inst) = instance(&[("rspamd.url", &rspamd_url), ("rspamd.onError", on_error)], &[]).await;
        results.push(chain(&inst, &clean(), &passing(), InboundPath::Smtp).await);
    }

    for result in &results {
        let codes: Vec<String> = result.reasons.iter().map(ToString::to_string).collect();
        assert!(reasons_text(&codes).is_ok(), "the index row takes {codes:?}");
        for reason in &result.reasons {
            if !seen.contains(reason) {
                seen.push(reason.clone());
            }
        }
    }
    let seen: Vec<&str> = seen.iter().map(ReasonCode::as_str).collect();
    let long_code = format!("dnsbl_{}", "z".repeat(58));
    for expected in [
        "no_date",
        "own_domain_dmarc_fail",
        "dmarc_reject",
        "dmarc_quarantine",
        "dnsbl_bl_zen_1_test",
        long_code.as_str(),
        "virus",
        "rspamd_reject",
        "rspamd_soft_reject",
        "rspamd_add_header",
        "clamav_error",
        "rspamd_rewrite_subject",
        "clamav_tempfail",
        "rspamd_error",
        "rspamd_tempfail",
    ] {
        assert!(seen.contains(&expected), "{expected} in {seen:?}");
    }
}

/// Task 9 fix round 2 (coordinator ruling): an odd code of a step never makes a message unstored. `ReasonCode::new`
/// maps it (lower case, `_` for each other byte, at most 64 bytes, `unknown` for an empty text), and `store_copy`
/// stores the message with the mapped codes. The store comes before the asserts of the map (Task 10, M-1), so a map
/// that is not done fails at the store.
#[tokio::test]
async fn odd_step_codes_are_stored() {
    let (h, inst) = instance(&[("dnsbl.action", "score")], &[]).await;
    let long_zone = "Q".repeat(100);
    let zones = DnsblResult { listed: vec!["Odd:Code.with-Chars".to_string(), long_zone] };
    let raw = clean();
    let result = chain_with(&inst, &raw, &passing(), &zones, InboundPath::Smtp).await;
    let codes: Vec<String> = result.reasons.iter().map(ToString::to_string).collect();

    let user = h.make_user("ann", "member");
    let mailbox = test_id("box-ann");
    let text = |value: &str| ferrobase_data::Value::Text(value.to_string());
    let insert = |collection: &str, fields: &[(&str, ferrobase_data::Value)]| {
        let row: ferrobase_data::Row = fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect();
        h.system().insert(collection, row).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    };
    insert("mailproto/mailboxes", &[("id", text(&mailbox)), ("kind", text("personal")), ("name", text("ann")), ("owner", text(&user))]);
    let member = test_id("own-ann");
    insert("mailproto/members", &[("id", text(&member)), ("mailbox", text(&mailbox)), ("user", text(&user)), ("role", text("owner"))]);

    let files = h.cx().files().expect("the files service");
    let blob = put_raw(&files, None, RawSource::Bytes(bytes::Bytes::from(raw.clone())), 26_214_400).await.expect("the blob");
    let settings = MailSettings::from_context(h.cx()).expect("the settings");
    let ids = ClockIds::new(h.cx().clock());
    let system = h.system();
    let store = Store { data: &system, files: &files, settings: &settings, ids: &ids };
    let target = CopyTarget {
        mailbox: mailbox.clone(),
        delivered_to: None,
        state: StateTarget { folder: SpecialFolder::Inbox, seen: false, flagged: false },
    };
    let meta = CopyMeta {
        id: test_id("odd-codes"),
        direction: Direction::In,
        verdict: result.verdict,
        score: result.score,
        reasons: codes.clone(),
        auth: None,
        envelope_from: Some("bob@b.test".to_string()),
        sent_by: None,
        received_at: 1_800_000_000_000,
        quota: QuotaMode::Grace,
    };
    let stored = store_copy(store, &blob, &parse(&raw), &target, &meta, &[]);
    assert!(matches!(stored, Ok(CopyOutcome::Stored { .. })), "{stored:?}");
    let row = system.get("mailproto/messages", &meta.id).expect("the read").expect("the row");
    assert_eq!(row.get("reasons"), Some(&text(&codes.join(" "))));

    let long_code = format!("dnsbl_{}", "q".repeat(58));
    assert_eq!(codes, ["dnsbl_odd_code_with_chars".to_string(), long_code]);
    assert_eq!(ReasonCode::new("Odd:Code.with-Chars"), "odd_code_with_chars");
    assert_eq!(ReasonCode::new(&"A".repeat(100)).as_str(), "a".repeat(64));
    assert_eq!(ReasonCode::new(""), "unknown");
    assert_eq!(ReasonCode::new("b\u{fc}cher"), "b__cher", "each byte of a non-ASCII character is one _");
    assert_eq!(ReasonCode::new("spf_pass"), "spf_pass", "a good code stays");
}

/// V6: the headers of the request (ruling 19): `IP`, `Helo`, `From`, one `Rcpt` for each recipient, `Hostname`,
/// `Queue-Id`, and `Password` only when the secret is set; the body is the message. The password is in no log line
/// (security C53).
#[tokio::test]
async fn rspamd_headers() {
    let (fake, addr) = FakeRspamd::start("no action", 0.0).await;
    let rspamd_url = url(addr);
    let raw = clean();
    for secret in [Some(PASSWORD), None] {
        let secrets: Vec<(&str, &str)> = secret.map(|password| ("rspamd.password", password)).into_iter().collect();
        let (h, inst) = instance(&[("rspamd.url", &rspamd_url)], &secrets).await;
        let before = fake.requests().len();
        chain(&inst, &raw, &passing(), InboundPath::Smtp).await;
        // B-I3 of the final review: the secret store reads the database, so the read runs on a blocking thread, never
        // on the thread of this test's runtime (one thread: `#[tokio::test]`).
        let threads = h.secret_threads();
        assert!(!threads.is_empty(), "the secret was read");
        assert!(!threads.contains(&std::thread::current().id()), "no read on the async thread: {threads:?}");
        let requests = fake.requests();
        let [request] = requests.get(before..).unwrap_or_default() else { panic!("one request: {requests:?}") };
        assert_eq!((request.method.as_str(), request.path.as_str()), ("POST", "/checkv2"));
        assert_eq!(request.values("ip"), ["192.0.2.1"]);
        assert_eq!(request.values("helo"), ["mx.b.test"]);
        assert_eq!(request.values("from"), ["bob@b.test"]);
        assert_eq!(request.values("rcpt"), ["ann@a.test", "team@a.test"]);
        assert_eq!(request.values("hostname"), ["mx.a.test"]);
        assert_eq!(request.values("queue-id"), [ID]);
        let expected: Vec<&str> = secret.into_iter().collect();
        assert_eq!(request.values("password"), expected, "Password only when the secret is set");
        assert!(request.body == raw, "the body is the message");
    }

    let (_text, text_addr) = FakeRspamd::answering("this is not JSON").await;
    let text_url = url(text_addr);
    let (_h, inst) = instance(&[("rspamd.url", &text_url)], &[("rspamd.password", PASSWORD)]).await;
    let (log, _) = ferrobase_testlog::capture_async(chain(&inst, &raw, &passing(), InboundPath::Smtp)).await;
    let failed: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_rspamd_failed")).collect();
    let lines: Vec<_> = failed.iter().map(|event| (event.field("code"), event.field("id"), event.level)).collect();
    assert_eq!(lines, [(Some("json"), Some(ID), tracing::Level::WARN)]);
    assert!(!format!("{:?}", log.events).contains(PASSWORD), "the password is in no log line");
    let client = Rspamd::new(&text_url, HOUR, "mx.a.test").expect("a client");
    assert!(!format!("{client:?}").contains(PASSWORD));
}

/// V7: a virus stays a virus on the webhook path: a later rspamd `no action` with a low score, or a `reject`, does
/// not change it. The twin: with no virus, the same rspamd answer is the verdict.
#[tokio::test]
async fn a_virus_stays_a_virus() {
    let (_clamd, clamd_addr) = FakeClamd::start().await;
    let clamav = format!("tcp://{clamd_addr}");
    for (action, twin) in [("no action", Verdict::Accept), ("reject", Verdict::Junk), ("soft reject", Verdict::Junk)] {
        let (rspamd, addr) = FakeRspamd::start(action, -5.0).await;
        let rspamd_url = url(addr);
        let (_h, inst) = instance(&[("clamav.address", &clamav), ("rspamd.url", &rspamd_url)], &[]).await;
        let virus = chain(&inst, &eicar(), &passing(), InboundPath::Webhook).await;
        assert_eq!(reply(&virus), (Verdict::Virus, Verdict::Virus, None, None, None), "{action}: {virus:?}");
        assert_eq!(rspamd.requests().len(), 1, "{action}: rspamd runs on the webhook path after a virus");
        let clean = chain(&inst, &clean(), &passing(), InboundPath::Webhook).await;
        assert_eq!(clean.verdict, twin, "{action}: {clean:?}");
    }
}
