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

use ferrobase_pkg_mailproto::auth_results::{
    Aligned, ArcResult, AuthResult, AuthResults, DkimResult, DmarcPolicy, DmarcResult, IprevResult, SpfResult,
};
use ferrobase_pkg_mailproto::dns::{Dns, FakeDns};
use ferrobase_pkg_mailproto::dnsbl::DnsblResult;
use ferrobase_pkg_mailproto::filters::clamav::{Clamd, ClamdAddress, MAX_CHUNK, ScanResult};
use ferrobase_pkg_mailproto::filters::rspamd::{Rspamd, RspamdAction, RspamdAnswer};
use ferrobase_pkg_mailproto::filters::{FilterInput, FilterResult, InboundPath, run_chain};
use ferrobase_pkg_mailproto::instance::MailInstance;
use ferrobase_pkg_mailproto::model::Verdict;
use ferrobase_pkg_mailproto::route::Recipient;
use ferrobase_pkg_mailproto::settings::MailSettings;
use ferrobase_pkg_mailproto::smtp::Envelope;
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
        dmarc: DmarcResult { result, policy, domain: "b.test".to_string(), aligned: Aligned::None, cause: None, r#override: None },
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
    let dns = Arc::new(FakeDns::from_json(&json!({})).expect("an empty table"));
    let inst = MailInstance::new(Arc::clone(h.cx()), settings(more), dns as Arc<dyn Dns>);
    (h, inst)
}

/// The chain for `raw` with `auth` on `path`.
async fn chain(inst: &MailInstance, raw: &[u8], auth: &AuthResults, path: InboundPath) -> FilterResult {
    let parsed = parse(raw);
    let envelope = envelope();
    let ours = vec!["a.test".to_string()];
    let dnsbl = DnsblResult::default();
    let input = FilterInput { id: ID, envelope: &envelope, raw, parsed: &parsed, auth, dnsbl: &dnsbl, our_domains: &ours };
    run_chain(inst, &input, path).await
}

/// The check of `raw` by `rspamd` with `password`.
async fn check(rspamd: &Rspamd, raw: &[u8], password: Option<&str>) -> Result<RspamdAnswer, &'static str> {
    let parsed = parse(raw);
    let envelope = envelope();
    let ours = vec!["a.test".to_string()];
    let dnsbl = DnsblResult::default();
    let auth = passing();
    let input = FilterInput { id: ID, envelope: &envelope, raw, parsed: &parsed, auth: &auth, dnsbl: &dnsbl, our_domains: &ours };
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
    assert!(smtp.reasons.contains(&"virus".to_string()), "{smtp:?}");
    assert!(rspamd.requests().is_empty(), "a virus on port 25 ends the chain");
    let found: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_virus_found")).collect();
    assert_eq!(found.len(), 1, "{:?}", log.events);
    assert_eq!(found.first().and_then(|event| event.field("id")), Some(ID));
    assert!(!format!("{:?}", log.events).contains("Eicar"), "the name of the virus is not logged");

    let webhook = chain(&inst, &eicar(), &passing(), InboundPath::Webhook).await;
    assert_eq!(reply(&webhook), (Verdict::Virus, Verdict::Virus, None, None, None), "{webhook:?}");

    let clean = chain(&inst, &clean(), &passing(), InboundPath::Smtp).await;
    assert_eq!(reply(&clean), (Verdict::Accept, Verdict::Accept, None, None, None), "{clean:?}");
    assert!(!clean.reasons.contains(&"virus".to_string()), "{clean:?}");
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

    let closed = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a bind");
        listener.local_addr().expect("an address")
    };
    assert_eq!(clamd(closed, HOUR).scan(&clean()).await, ScanResult::Failed("connect"));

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
    let webhook = chain(&tempfail, &clean(), &passing(), InboundPath::Webhook).await;
    assert_eq!(reply(&webhook), (Verdict::Junk, Verdict::Tempfail, None, None, None), "{webhook:?}");

    let mut accept = base.to_vec();
    accept.push(("clamav.onError", "accept"));
    let (_h, accepting) = instance(&accept, &[]).await;
    let smtp = chain(&accepting, &clean(), &passing(), InboundPath::Smtp).await;
    assert_eq!(reply(&smtp), (Verdict::Accept, Verdict::Accept, None, None, None), "{smtp:?}");
    assert_eq!(rspamd.requests().len(), 1, "with accept the chain goes on to rspamd");
}

/// V4: the actions of rspamd map as spec 14.1 says; its score replaces the built-in score, and the built-in reasons
/// stay. An action never lowers the action before it (a DMARC `quarantine`, a DMARC `reject` on the webhook path).
#[tokio::test]
async fn rspamd_actions() {
    let cases = [
        ("reject", Verdict::Reject, Some(550), Some("5.7.1")),
        ("soft reject", Verdict::Tempfail, Some(451), Some("4.7.1")),
        ("add header", Verdict::Junk, None, None),
        ("rewrite subject", Verdict::Junk, None, None),
        ("greylist", Verdict::Tempfail, Some(451), Some("4.7.1")),
        ("no action", Verdict::Accept, None, None),
    ];
    for (action, verdict, code, status) in cases {
        let (_fake, addr) = FakeRspamd::start(action, 0.5).await;
        let rspamd_url = url(addr);
        let (_h, inst) = instance(&[("rspamd.url", &rspamd_url)], &[]).await;
        // The fixture has no `Date`: the built-in score is 1 with the reason `no_date`.
        let result = chain(&inst, &fixture("no-date.eml"), &passing(), InboundPath::Smtp).await;
        assert_eq!((result.verdict, result.action, result.smtp_reply, result.smtp_code.as_deref()), (verdict, verdict, code, status));
        assert!((result.score - 0.5).abs() < f64::EPSILON, "{action}: the score of rspamd replaces the score: {result:?}");
        assert_eq!(result.reasons, ["no_date"], "{action}: the built-in reasons stay");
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

    for addr in [silent_addr, text_addr] {
        let rspamd_url = url(addr);
        let base = [("rspamd.url", rspamd_url.as_str()), ("rspamd.timeout", "0s")];
        let (_h, accepting) = instance(&base, &[]).await;
        let result = chain(&accepting, &fixture("no-date.eml"), &passing(), InboundPath::Smtp).await;
        assert_eq!(reply(&result), (Verdict::Accept, Verdict::Accept, None, None, None), "{addr}: {result:?}");
        assert!((result.score - 1.0).abs() < f64::EPSILON, "{addr}: the built-in score stays: {result:?}");

        let mut tempfail = base.to_vec();
        tempfail.push(("rspamd.onError", "tempfail"));
        let (_h, failing) = instance(&tempfail, &[]).await;
        let result = chain(&failing, &clean(), &passing(), InboundPath::Smtp).await;
        assert_eq!((result.verdict, result.smtp_reply, result.smtp_code.as_deref()), (Verdict::Tempfail, Some(451), Some("4.7.1")));
    }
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
        let (_h, inst) = instance(&[("rspamd.url", &rspamd_url)], &secrets).await;
        let before = fake.requests().len();
        chain(&inst, &raw, &passing(), InboundPath::Smtp).await;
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
