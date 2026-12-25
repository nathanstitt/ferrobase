//! The filter chain and the built-in filter (plan mail-3, Task 8; spec 12.4, 14.1; rulings 14-17, 28; security C41):
//! the heuristics and their scores, the thresholds, the DMARC action with the ARC override, the cap of the reasons, the
//! end of the chain at a `reject`, and the DNSBL score.
//!
//! Test rules: no sleep, no poll, no random input. The messages are the fixtures of `tests/fixtures/inbound/filters/`
//! (see its README) and a few small texts that a test builds. The auth results are built in each test; `a.test` is the
//! domain of the app.
use std::collections::BTreeMap;
use std::sync::Arc;

use ferrobase_pkg_mailproto::auth_results::{
    Aligned, ArcResult, AuthResult, AuthResults, DkimResult, DmarcCause, DmarcOverride, DmarcPolicy, DmarcResult, IprevResult, SpfResult,
};
use ferrobase_pkg_mailproto::dns::{Dns, FakeDns};
use ferrobase_pkg_mailproto::dnsbl::DnsblResult;
use ferrobase_pkg_mailproto::filters::builtin::{MAX_REASONS, SCORES, score_message};
use ferrobase_pkg_mailproto::filters::{
    FilterInput, FilterResult, InboundPath, ReasonCode, SCORE_REJECT_TEXT, apply_thresholds, run_chain,
};
use ferrobase_pkg_mailproto::instance::MailInstance;
use ferrobase_pkg_mailproto::model::Verdict;
use ferrobase_pkg_mailproto::settings::MailSettings;
use ferrobase_pkg_mailproto::smtp::Envelope;
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, ParsedMessage, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;
use serde_json::{Value, json};

/// The parse limits of the one parse (the defaults of the settings).
const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

/// The scores of ruling 14, written here a second time so that a change of `SCORES` is seen.
const RULING_14: [(&str, f64); 7] = [
    ("no_date", 1.0),
    ("no_message_id", 1.0),
    ("own_domain_dmarc_fail", 5.0),
    ("display_name_address", 2.0),
    ("executable_attachment", 4.0),
    ("many_recipients", 2.0),
    ("ip_link_only", 3.0),
];

/// The bytes of the fixture `name` of `tests/fixtures/inbound/filters/`.
fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inbound/filters").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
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

/// The envelope of a client of `b.test`.
fn envelope() -> Envelope {
    Envelope {
        mail_from: "bob@b.test".to_string(),
        rcpts: Vec::new(),
        helo: "mx.b.test".to_string(),
        extended: true,
        client: "192.0.2.1".parse().expect("an address"),
        tls: None,
        size_hint: None,
        dnsbl: DnsblResult::default(),
    }
}

/// The auth results with DMARC `result`, `policy` and `cause` for the From domain `domain`; SPF and DKIM pass, no ARC.
fn auth(domain: &str, result: AuthResult, policy: DmarcPolicy, cause: Option<DmarcCause>) -> AuthResults {
    AuthResults {
        spf: SpfResult { result: AuthResult::Pass, domain: "b.test".to_string() },
        dkim: vec![DkimResult { result: AuthResult::Pass, domain: "b.test".to_string(), selector: "sel".to_string() }],
        dmarc: DmarcResult {
            result,
            policy,
            domain: domain.to_string(),
            aligned: Aligned::None,
            cause,
            r#override: None,
            policy_unknown: false,
        },
        arc: ArcResult { result: AuthResult::None, sealers: Vec::new() },
        iprev: IprevResult { result: AuthResult::Pass, name: Some("mx.b.test".to_string()) },
    }
}

/// The auth results of a message that passes DMARC for `domain`.
fn passing(domain: &str) -> AuthResults {
    auth(domain, AuthResult::Pass, DmarcPolicy::Reject, None)
}

/// The auth results of a DMARC `fail` of `domain` with `policy`.
fn failing(domain: &str, policy: DmarcPolicy) -> AuthResults {
    auth(domain, AuthResult::Fail, policy, None)
}

/// The domains of the app.
fn ours() -> Vec<String> {
    vec!["a.test".to_string()]
}

/// The parse of `raw`.
fn parse(raw: &[u8]) -> ParsedMessage {
    let parsed = parse_message(raw, &LIMITS);
    assert!(parsed.parse_ok, "the parse of the test message");
    parsed
}

/// The result of the built-in filter for `raw` with `auth`, `dnsbl` and `settings`.
fn score(raw: &[u8], auth: &AuthResults, dnsbl: &DnsblResult, settings: &MailSettings) -> FilterResult {
    let parsed = parse(raw);
    let envelope = envelope();
    let ours = ours();
    let raw = &bytes::Bytes::copy_from_slice(raw);
    let input = FilterInput { id: "tx-1", envelope: &envelope, raw, parsed: &parsed, auth, dnsbl, our_domains: &ours };
    score_message(&input, settings)
}

/// [`score`] with the thresholds of the end of the chain.
fn finished(raw: &[u8], auth: &AuthResults, dnsbl: &DnsblResult, settings: &MailSettings) -> FilterResult {
    apply_thresholds(score(raw, auth, dnsbl, settings), settings)
}

/// The DNSBL result of the zones `zones`.
fn listed(zones: &[&str]) -> DnsblResult {
    DnsblResult { listed: zones.iter().map(|zone| (*zone).to_string()).collect() }
}

/// The reasons of `result` as texts.
fn reasons(result: &FilterResult) -> Vec<&str> {
    result.reasons.iter().map(ReasonCode::as_str).collect()
}

/// True when `result` has the reason `code`.
fn has(result: &FilterResult, code: &str) -> bool {
    result.reasons.iter().any(|reason| reason == code)
}

/// The clean fixture with its text body replaced by `body`.
fn with_body(body: &str) -> Vec<u8> {
    let clean = String::from_utf8(fixture("clean.eml")).expect("UTF-8");
    let (head, _) = clean.split_once("\n\n").expect("a body");
    format!("{head}\n\n{body}\n").into_bytes()
}

/// The clean fixture with the header field line `from` in place of its `From` line.
fn with_from(from: &str) -> Vec<u8> {
    String::from_utf8(fixture("clean.eml")).expect("UTF-8").replacen("From: Bob Sender <bob@b.test>", from, 1).into_bytes()
}

/// A message from `b.test` with one attachment named `name`.
fn with_attachment(name: &str) -> Vec<u8> {
    let exe = String::from_utf8(fixture("executable.eml")).expect("UTF-8");
    exe.replace("invoice.exe", name).into_bytes()
}

/// B1: each heuristic of ruling 14 gives its reason and its score; a clean message gives `accept`, score 0 and no
/// reasons. Each heuristic has a twin that does not trip it.
#[test]
fn each_heuristic_scores() {
    let got: Vec<(&str, f64)> = SCORES.to_vec();
    assert_eq!(got, RULING_14.to_vec(), "the scores of ruling 14, in the order of their reasons");

    let settings = settings(&[]);
    let none = DnsblResult::default();
    let clean = score(&fixture("clean.eml"), &passing("b.test"), &none, &settings);
    assert_eq!((clean.verdict, clean.score, clean.reasons.is_empty()), (Verdict::Accept, 0.0, true), "{clean:?}");
    assert_eq!((clean.smtp_code.as_deref(), clean.smtp_text.as_deref()), (None, None), "{clean:?}");

    let cases: [(&str, AuthResults, &str); 7] = [
        ("no-date.eml", passing("b.test"), "no_date"),
        ("no-message-id.eml", passing("b.test"), "no_message_id"),
        ("own-domain.eml", failing("a.test", DmarcPolicy::None), "own_domain_dmarc_fail"),
        ("display-name.eml", passing("b.test"), "display_name_address"),
        ("executable.eml", passing("b.test"), "executable_attachment"),
        ("many-recipients.eml", passing("b.test"), "many_recipients"),
        ("ip-link.eml", passing("b.test"), "ip_link_only"),
    ];
    for (file, auth, reason) in cases {
        let expected = RULING_14.iter().find(|(name, _)| *name == reason).map(|(_, score)| *score).expect("a score");
        let result = score(&fixture(file), &auth, &none, &settings);
        assert_eq!(reasons(&result), [reason], "{file}: {result:?}");
        assert_eq!(result.score, expected, "{file}: {result:?}");
        assert_eq!(result.verdict, Verdict::Accept, "{file}: no score of one heuristic is above junkScore: {result:?}");
    }

    // own_domain_dmarc_fail: a `permerror` of our domain counts as a fail (pre-flight F12), with or without a cause, and
    // so does the cause `internal`; a pass, a `temperror` with no cause, and a fail of a domain that is not ours do not.
    let own = fixture("own-domain.eml");
    for (auth, counts) in [
        (failing("a.test", DmarcPolicy::None), true),
        (auth("a.test", AuthResult::PermError, DmarcPolicy::None, None), true),
        (auth("a.test", AuthResult::PermError, DmarcPolicy::None, Some(DmarcCause::From)), true),
        (auth("a.test", AuthResult::TempError, DmarcPolicy::None, Some(DmarcCause::Internal)), true),
        (passing("a.test"), false),
        (auth("a.test", AuthResult::TempError, DmarcPolicy::None, None), false),
        (auth("a.test", AuthResult::None, DmarcPolicy::None, None), false),
    ] {
        let result = score(&own, &auth, &none, &settings);
        assert_eq!(has(&result, "own_domain_dmarc_fail"), counts, "{:?}: {result:?}", auth.dmarc);
    }
    let result = score(&fixture("clean.eml"), &failing("b.test", DmarcPolicy::None), &none, &settings);
    assert!(result.reasons.is_empty(), "a DMARC fail of b.test is not of our domain: {result:?}");
    // The upper case form of our domain is our domain.
    let result = score(&with_from("From: Ann <Ann@A.TEST>"), &failing("a.test", DmarcPolicy::None), &none, &settings);
    assert_eq!(reasons(&result), ["own_domain_dmarc_fail"], "{result:?}");

    // display_name_address: the twin with the address of the From domain in the display name.
    for (from, counts) in [
        ("From: \"bob@b.test\" <bob@b.test>", false),
        ("From: Bob at b.test <bob@b.test>", false),
        ("From: \"Bob (BOB@B.TEST)\" <bob@b.test>", false),
        ("From: \"Pay <pay@bank.test>\" <bob@b.test>", true),
        ("From: \"Service: help@Bank.Test\" <bob@b.test>", true),
    ] {
        let result = score(&with_from(from), &passing("b.test"), &none, &settings);
        assert_eq!(has(&result, "display_name_address"), counts, "{from}: {result:?}");
    }

    // many_recipients: 50 addresses do not count (strict "more than 50").
    let many = String::from_utf8(fixture("many-recipients.eml")).expect("UTF-8").replacen(", r51@c.test", "", 1);
    let result = score(many.as_bytes(), &passing("b.test"), &none, &settings);
    assert!(result.reasons.is_empty(), "50 recipients: {result:?}");

    // ip_link_only: an IPv6 literal and a user part before the address count; a link to a name, a link in other
    // text, and two links do not.
    for (body, counts) in [
        ("https://[2001:db8::7]/pay", true),
        ("HTTP://192.0.2.7", true),
        ("http://bank.test@192.0.2.7:8080/x", true),
        ("http://bank.test/login", false),
        ("Click http://192.0.2.7/login", false),
        ("http://192.0.2.7/a http://192.0.2.8/b", false),
        ("http://999.0.2.7/login", false),
        ("ftp://192.0.2.7/x", false),
    ] {
        let result = score(&with_body(body), &passing("b.test"), &none, &settings);
        assert_eq!(has(&result, "ip_link_only"), counts, "{body:?}: {result:?}");
    }
}

/// B2: the thresholds are strict "above": a sum of 6 is `accept`, 6.5 is `junk`, 15 is `junk`, 15.5 is `reject` with
/// the code `5.7.1`. The sums come from the heuristics and the DNSBL score; the settings `junkScore` and
/// `rejectScore` move the thresholds.
///
/// The built-in filter gives the raw score and applies no threshold (fix round 1, I1): the thresholds apply once, at the
/// end of the chain ([`apply_thresholds`]).
#[test]
fn the_thresholds() {
    // `own_domain_dmarc_fail` (5) and `no_date` (1): 6.
    let own = String::from_utf8(fixture("own-domain.eml")).expect("UTF-8").replacen("Date: Wed, 23 Dec 2026 10:00:00 +0000\n", "", 1);
    let auth = failing("a.test", DmarcPolicy::None);
    let six = finished(own.as_bytes(), &auth, &DnsblResult::default(), &settings(&[]));
    assert_eq!((six.verdict, six.score), (Verdict::Accept, 6.0), "{six:?}");

    let half = settings(&[("dnsbl.action", "score"), ("dnsbl.score", "0.5")]);
    let junk = finished(own.as_bytes(), &auth, &listed(&["bl.test"]), &half);
    assert_eq!((junk.verdict, junk.action, junk.score), (Verdict::Junk, Verdict::Accept, 6.5), "{junk:?}");
    assert_eq!((junk.smtp_code.as_deref(), junk.smtp_text.as_deref()), (None, None), "{junk:?}");

    let clean = fixture("clean.eml");
    let pass = passing("b.test");
    for (dnsbl_score, verdict) in [("6", Verdict::Accept), ("6.5", Verdict::Junk), ("15", Verdict::Junk), ("15.5", Verdict::Reject)] {
        let settings = settings(&[("dnsbl.action", "score"), ("dnsbl.score", dnsbl_score)]);
        let built_in = score(&clean, &pass, &listed(&["bl.test"]), &settings);
        assert_eq!((built_in.verdict, built_in.action), (Verdict::Accept, Verdict::Accept), "no threshold yet: {built_in:?}");
        assert_eq!(built_in.smtp_code, None, "{dnsbl_score}: {built_in:?}");
        let result = apply_thresholds(built_in, &settings);
        assert_eq!(result.verdict, verdict, "{dnsbl_score}: {result:?}");
        let code = (verdict == Verdict::Reject).then_some("5.7.1");
        assert_eq!(result.smtp_code.as_deref(), code, "{dnsbl_score}: {result:?}");
        let text = code.map(|_| SCORE_REJECT_TEXT);
        assert_eq!(result.smtp_text.as_deref(), text, "{dnsbl_score}: {result:?}");
    }

    // The settings move the thresholds: 6 is above a junkScore of 5.5 and above a rejectScore of 5.9.
    let result = finished(own.as_bytes(), &auth, &DnsblResult::default(), &settings(&[("junkScore", "5.5")]));
    assert_eq!(result.verdict, Verdict::Junk, "{result:?}");
    let result = finished(own.as_bytes(), &auth, &DnsblResult::default(), &settings(&[("rejectScore", "5.9")]));
    assert_eq!((result.verdict, result.smtp_code.as_deref()), (Verdict::Reject, Some("5.7.1")), "{result:?}");
}

/// Fix round 1, I1: a later step that replaces the score (rspamd, Task 9) decides with the new score, and an action
/// stays. A built-in score of 16 replaced by 2 is `accept`; a DMARC `junk` replaced by a score of 0 stays `junk`; a
/// DMARC `reject` with a score of 0 stays `reject` with its own text.
#[test]
fn a_later_score_replaces_the_built_in_score() {
    let settings = settings(&[("dnsbl.action", "score"), ("dnsbl.score", "16")]);
    let clean = fixture("clean.eml");
    let mut result = score(&clean, &passing("b.test"), &listed(&["bl.test"]), &settings);
    assert_eq!((result.action, result.score), (Verdict::Accept, 16.0), "{result:?}");
    result.score = 2.0;
    let result = apply_thresholds(result, &settings);
    assert_eq!((result.verdict, result.smtp_code.as_deref()), (Verdict::Accept, None), "{result:?}");

    let mut result = score(&clean, &failing("b.test", DmarcPolicy::Quarantine), &DnsblResult::default(), &settings);
    assert_eq!(result.action, Verdict::Junk, "{result:?}");
    result.score = 0.0;
    let result = apply_thresholds(result, &settings);
    assert_eq!(result.verdict, Verdict::Junk, "the action stays: {result:?}");

    let mut result = score(&clean, &failing("b.test", DmarcPolicy::Reject), &DnsblResult::default(), &settings);
    result.score = 0.0;
    let result = apply_thresholds(result, &settings);
    assert_eq!((result.verdict, result.smtp_code.as_deref()), (Verdict::Reject, Some("5.7.1")), "{result:?}");
    assert_eq!(result.smtp_text.as_deref(), Some("DMARC policy of b.test rejects the message"), "{result:?}");
}

/// Fix round 1, I1: a score above `rejectScore` with no action does not end the chain at the built-in filter (a later
/// step can still change the score); the final verdict is `reject` after the last step.
#[tokio::test]
async fn a_score_reject_does_not_end_the_chain() {
    let (h, inst) = instance(&[("dnsbl.action", "score"), ("dnsbl.score", "16")]).await;
    let steps = inst.filter_steps();
    let raw = fixture("clean.eml");
    let result = chain_with(&inst, &raw, &passing("b.test"), &listed(&["bl.test"]), InboundPath::Smtp).await;
    assert_eq!(*steps.borrow(), 3, "ClamAV, rspamd and the registry run");
    assert_eq!(
        (result.verdict, result.action, result.smtp_code.as_deref()),
        (Verdict::Reject, Verdict::Accept, Some("5.7.1")),
        "{result:?}"
    );
    assert_eq!(result.smtp_text.as_deref(), Some(SCORE_REJECT_TEXT), "{result:?}");
    drop(h);
}

/// B3: the DMARC action (ruling 15, 28; pre-flight F12; security C41).
#[test]
fn the_dmarc_action() {
    let clean = fixture("clean.eml");
    let none = DnsblResult::default();
    let reject = settings(&[]);
    let junk = settings(&[("dmarcReject", "junk")]);
    let text = "DMARC policy of b.test rejects the message";
    let refused = |result: &FilterResult, case: &str, reply: &str| {
        assert_eq!((result.verdict, result.action), (Verdict::Reject, Verdict::Reject), "{case}: {result:?}");
        assert_eq!(result.smtp_code.as_deref(), Some("5.7.1"), "{case}: {result:?}");
        assert_eq!(result.smtp_text.as_deref(), Some(reply), "{case}: {result:?}");
        assert_eq!(reasons(result), ["dmarc_reject"], "{case}: {result:?}");
    };
    let junked = |result: &FilterResult, case: &str, reason: &str| {
        assert_eq!(result.verdict, Verdict::Junk, "{case}: {result:?}");
        assert_eq!((result.smtp_code.as_deref(), result.smtp_text.as_deref()), (None, None), "{case}: {result:?}");
        assert_eq!(reasons(result), [reason], "{case}: {result:?}");
    };
    let unchanged = |result: &FilterResult, case: &str| {
        assert_eq!(result.verdict, Verdict::Accept, "{case}: {result:?}");
        assert!(result.reasons.is_empty(), "{case}: {result:?}");
        assert_eq!(result.smtp_code, None, "{case}: {result:?}");
    };

    // A fail: p=reject with dmarcReject = reject is `reject`; with junk it is `junk`; p=quarantine is `junk`; p=none
    // is no action.
    refused(&score(&clean, &failing("b.test", DmarcPolicy::Reject), &none, &reject), "fail, p=reject", text);
    junked(&score(&clean, &failing("b.test", DmarcPolicy::Reject), &none, &junk), "fail, p=reject, junk", "dmarc_reject");
    junked(&score(&clean, &failing("b.test", DmarcPolicy::Quarantine), &none, &reject), "fail, p=quarantine", "dmarc_quarantine");
    unchanged(&score(&clean, &failing("b.test", DmarcPolicy::None), &none, &reject), "fail, p=none");

    // No action for a pass, a `none` and a `permerror` with no cause.
    for result in [AuthResult::Pass, AuthResult::None, AuthResult::PermError] {
        let auth = auth("b.test", result, DmarcPolicy::Reject, None);
        unchanged(&score(&clean, &auth, &none, &reject), result.as_str());
    }

    // C41 as changed in mail-3: a `temperror` with p=reject, p=quarantine, or a policy that is not known is `tempfail`
    // (`451 4.7.1`) with the reason `dmarc_temperror`, with each dmarcReject. Twin: p=none with a known policy (also no
    // record) has no action. A trusted ARC pass clears it.
    let tempfailed = |result: &FilterResult, case: &str| {
        assert_eq!((result.verdict, result.action), (Verdict::Tempfail, Verdict::Tempfail), "{case}: {result:?}");
        assert_eq!(result.smtp_reply, Some(451), "{case}: {result:?}");
        assert_eq!(result.smtp_code.as_deref(), Some("4.7.1"), "{case}: {result:?}");
        assert_eq!(reasons(result), ["dmarc_temperror"], "{case}: {result:?}");
    };
    let temperror = |policy: DmarcPolicy, unknown: bool| {
        let mut auth = auth("b.test", AuthResult::TempError, policy, None);
        auth.dmarc.policy_unknown = unknown;
        auth
    };
    for settings in [&reject, &junk] {
        tempfailed(&score(&clean, &temperror(DmarcPolicy::Reject, false), &none, settings), "temperror, p=reject");
        tempfailed(&score(&clean, &temperror(DmarcPolicy::Quarantine, false), &none, settings), "temperror, p=quarantine");
        tempfailed(&score(&clean, &temperror(DmarcPolicy::None, true), &none, settings), "temperror, policy not known");
        unchanged(&score(&clean, &temperror(DmarcPolicy::None, false), &none, settings), "temperror, p=none");
    }
    let (log, _) = ferrobase_testlog::capture(|| score(&clean, &temperror(DmarcPolicy::Reject, false), &none, &reject));
    let lines: Vec<_> = log
        .events
        .iter()
        .filter(|line| line.field("event") == Some("mail_dmarc_temperror"))
        .map(|line| (line.level, line.field("id")))
        .collect();
    assert_eq!(lines, [(tracing::Level::INFO, Some("tx-1"))], "one info line with the message id");
    let mut arc = temperror(DmarcPolicy::Reject, false);
    arc.arc = ArcResult { result: AuthResult::Pass, sealers: vec!["list.test".to_string()] };
    let result = score(&clean, &arc, &none, &settings(&[("arcTrustedSealers", "list.test")]));
    assert_eq!((result.verdict, result.auth.dmarc.r#override), (Verdict::Accept, Some(DmarcOverride::Arc)), "{result:?}");

    // A cause `from` (permerror) or `internal` (temperror) is a fail with the kept policy of the index domain; the twin
    // with the policy `none` has no action.
    for (result, cause) in [(AuthResult::PermError, DmarcCause::From), (AuthResult::TempError, DmarcCause::Internal)] {
        let case = format!("{} {cause:?}", result.as_str());
        refused(&score(&clean, &auth("b.test", result, DmarcPolicy::Reject, Some(cause)), &none, &reject), &case, text);
        junked(&score(&clean, &auth("b.test", result, DmarcPolicy::Reject, Some(cause)), &none, &junk), &case, "dmarc_reject");
        junked(&score(&clean, &auth("b.test", result, DmarcPolicy::Quarantine, Some(cause)), &none, &reject), &case, "dmarc_quarantine");
        unchanged(&score(&clean, &auth("b.test", result, DmarcPolicy::None, Some(cause)), &none, &reject), &case);
    }

    // The cause `two_domains` is `reject` with each policy (also `none`) and each dmarcReject.
    for policy in [DmarcPolicy::None, DmarcPolicy::Quarantine, DmarcPolicy::Reject] {
        for settings in [&reject, &junk] {
            let auth = auth("b.test", AuthResult::PermError, policy, Some(DmarcCause::TwoDomains));
            let case = format!("two_domains, p={}, {:?}", policy.as_str(), settings.dmarc_reject);
            refused(&score(&clean, &auth, &none, settings), &case, "Multiple From domains");
        }
    }

    // A domain that is not a plain DNS name is not written into the reply text.
    let result = score(&clean, &failing("b.test\r\n250 ok", DmarcPolicy::Reject), &none, &reject);
    refused(&result, "a bad domain", "DMARC policy of the From domain rejects the message");
}

/// B3 on the chain: a `two_domains` refusal is `reject` on port 25 and `junk` on the webhook path (ruling 17).
#[tokio::test]
async fn two_domains_on_each_path() {
    let (h, inst) = instance(&[]).await;
    let raw = fixture("clean.eml");
    let auth = auth("b.test", AuthResult::PermError, DmarcPolicy::None, Some(DmarcCause::TwoDomains));
    let smtp = chain(&inst, &raw, &auth, InboundPath::Smtp).await;
    assert_eq!((smtp.verdict, smtp.smtp_code.as_deref()), (Verdict::Reject, Some("5.7.1")), "{smtp:?}");
    assert_eq!(smtp.smtp_text.as_deref(), Some("Multiple From domains"), "{smtp:?}");
    let webhook = chain(&inst, &raw, &auth, InboundPath::Webhook).await;
    assert_eq!((webhook.verdict, webhook.smtp_code.as_deref()), (Verdict::Junk, None), "{webhook:?}");
    assert_eq!(reasons(&webhook), ["dmarc_reject"], "{webhook:?}");
    drop(h);
}

/// B4: the ARC override. A DMARC fail with an ARC pass whose newest sealer is trusted has no action, and the chain
/// writes `override = arc` into the results that it gives. The twins: a sealer that is not trusted, a trusted sealer
/// that is not the newest, and an ARC fail keep the action. The cause `two_domains` is never overridden.
#[tokio::test]
async fn arc_override() {
    let raw = fixture("clean.eml");
    let none = DnsblResult::default();
    let with_arc = |result: AuthResult, sealers: &[&str]| {
        let mut auth = failing("b.test", DmarcPolicy::Reject);
        auth.arc = ArcResult { result, sealers: sealers.iter().map(|sealer| (*sealer).to_string()).collect() };
        auth
    };
    let trusted = settings(&[("arcTrustedSealers", "other.test, List.Test")]);

    let result = score(&raw, &with_arc(AuthResult::Pass, &["list.test"]), &none, &trusted);
    assert_eq!((result.verdict, result.reasons.is_empty()), (Verdict::Accept, true), "{result:?}");
    assert_eq!(result.auth.dmarc.r#override, Some(DmarcOverride::Arc), "{result:?}");

    let (h, inst) = instance(&[("arcTrustedSealers", "list.test")]).await;
    let result = chain(&inst, &raw, &with_arc(AuthResult::Pass, &["list.test", "old.test"]), InboundPath::Smtp).await;
    assert_eq!(result.verdict, Verdict::Accept, "{result:?}");
    assert_eq!(result.auth.dmarc.r#override, Some(DmarcOverride::Arc), "the chain gives the override: {result:?}");
    assert_eq!(result.auth.to_json()["dmarc"]["override"], json!("arc"), "the stored form");
    drop(h);

    for (auth, case) in [
        (with_arc(AuthResult::Pass, &["evil.test"]), "a sealer that is not trusted"),
        (with_arc(AuthResult::Pass, &["evil.test", "list.test"]), "a trusted sealer that is not the newest"),
        (with_arc(AuthResult::Fail, &["list.test"]), "an ARC fail"),
        (with_arc(AuthResult::None, &[]), "no ARC"),
    ] {
        let result = score(&raw, &auth, &none, &trusted);
        assert_eq!((result.verdict, result.smtp_code.as_deref()), (Verdict::Reject, Some("5.7.1")), "{case}: {result:?}");
        assert_eq!(result.auth.dmarc.r#override, None, "{case}: {result:?}");
    }

    // Fix round 1 (review M4): with `p=none` there is no action to turn off, so no override is written.
    let mut quiet = with_arc(AuthResult::Pass, &["list.test"]);
    quiet.dmarc.policy = DmarcPolicy::None;
    let result = score(&raw, &quiet, &none, &trusted);
    assert_eq!((result.verdict, result.auth.dmarc.r#override), (Verdict::Accept, None), "p=none: {result:?}");

    let mut two = with_arc(AuthResult::Pass, &["list.test"]);
    two.dmarc.result = AuthResult::PermError;
    two.dmarc.cause = Some(DmarcCause::TwoDomains);
    let result = score(&raw, &two, &none, &trusted);
    assert_eq!(result.verdict, Verdict::Reject, "two_domains: {result:?}");
    assert_eq!(result.auth.dmarc.r#override, None, "two_domains: {result:?}");
}

/// B5: the executable names: the last extension, in any case, of the list of spec 14.1 (`.iso` included).
#[test]
fn executable_names() {
    let settings = settings(&[]);
    let pass = passing("b.test");
    let none = DnsblResult::default();
    for (name, counts) in [
        ("a.EXE", true),
        ("b.pdf.scr", true),
        ("c.iso", true),
        ("e.lnk.", true),
        ("f.Js", true),
        ("d.exe.txt", false),
        ("exe", false),
        ("report.pdf", false),
    ] {
        let result = score(&with_attachment(name), &pass, &none, &settings);
        assert_eq!(has(&result, "executable_attachment"), counts, "{name}: {result:?}");
    }

    // Fix round 1 (review M2, M3): each name field of the part counts (the `filename` of Content-Disposition and the
    // `name` of Content-Type), RFC 2231 names are read decoded, a white space at the end does not hide the extension,
    // and a name longer than the index cap keeps its extension.
    let long = format!("{}.exe", "a".repeat(2_000));
    let cases = [
        ("name=\"a.exe\"".to_string(), "filename=\"a.txt\"".to_string(), true),
        ("name=\"a.txt\"".to_string(), "filename=\"a.exe\"".to_string(), true),
        ("name=\"a.txt\"".to_string(), "filename=\"a.exe \"".to_string(), true),
        ("name=\"a.txt\"".to_string(), "filename*=UTF-8''report%2Eexe".to_string(), true),
        ("name=\"a.txt\"".to_string(), "filename*0=\"rep\"; filename*1=\"ort.s\"; filename*2=\"cr\"".to_string(), true),
        ("name=\"a.txt\"".to_string(), format!("filename=\"{long}\""), true),
        ("name=\"a.txt\"".to_string(), "filename=\"b.pdf\"".to_string(), false),
        ("name*=UTF-8''a.txt".to_string(), "filename*0=\"a.ex\"; filename*1=\"e.txt\"".to_string(), false),
    ];
    for (type_params, disposition_params, counts) in cases {
        let raw = with_name_fields(&type_params, &disposition_params);
        let result = score(&raw, &pass, &none, &settings);
        let case = format!("{type_params} / {}", disposition_params.get(..80).unwrap_or(&disposition_params));
        assert_eq!(has(&result, "executable_attachment"), counts, "{case}: {result:?}");
    }
}

/// Task 9 (fold-in of the Task 8 review): each name field counts, also `name` on Content-Disposition and `filename` on
/// Content-Type; a decode error of mail-parser (a charset that it does not know, a bad `%` escape) keeps the name with
/// its extension. The twins: the same fields with a `.txt` name do not count.
#[test]
fn attachment_name_fields() {
    let settings = settings(&[]);
    let pass = passing("b.test");
    let none = DnsblResult::default();
    let cases = [
        ("name=\"a.txt\"", "filename=\"a.txt\"; name=\"a.exe\"", true, "a.exe"),
        ("name=\"a.txt\"; filename=\"a.exe\"", "filename=\"a.txt\"", true, "a.exe"),
        ("name=\"a.txt\"", "filename*=x-unknown-charset''report%2Eexe", true, ".exe"),
        ("name=\"a.txt\"", "filename*=UTF-8''report%ZZ.exe", true, ".exe"),
        ("name=\"a.txt\"", "filename=\"a.txt\"; name=\"b.txt\"", false, "b.txt"),
        ("name=\"a.txt\"; filename=\"b.txt\"", "filename=\"a.txt\"", false, "b.txt"),
        ("name=\"a.txt\"", "filename*=x-unknown-charset''report%2Etxt", false, ".txt"),
        ("name=\"a.txt\"", "filename*=UTF-8''report%ZZ.txt", false, ".txt"),
    ];
    // Each case is checked, and the wrong ones are named together, so that one run shows each case that fails.
    let mut wrong = Vec::new();
    for (type_params, disposition_params, counts, name_end) in cases {
        let raw = with_name_fields(type_params, disposition_params);
        let names = parse(&raw).file_names;
        let result = score(&raw, &pass, &none, &settings);
        let tripped = has(&result, "executable_attachment");
        if !names.iter().any(|name| name.ends_with(name_end)) || tripped != counts {
            wrong.push(format!("{type_params} / {disposition_params}: names {names:?}, executable_attachment {tripped}"));
        }
    }
    assert!(wrong.is_empty(), "the wrong cases:\n{}", wrong.join("\n"));
}

/// A message from `b.test` with one attachment whose Content-Type has the parameters `type_params` and whose
/// Content-Disposition has the parameters `disposition_params`.
fn with_name_fields(type_params: &str, disposition_params: &str) -> Vec<u8> {
    String::from_utf8(fixture("executable.eml"))
        .expect("UTF-8")
        .replacen("application/octet-stream; name=\"invoice.exe\"", &format!("application/octet-stream; {type_params}"), 1)
        .replacen("attachment; filename=\"invoice.exe\"", &format!("attachment; {disposition_params}"), 1)
        .into_bytes()
}

/// B6: a message that trips each heuristic, with 20 DNSBL zones, keeps 16 reasons in order; the score counts each one.
/// The reason of the DMARC action always has its place (fix round 1, review M1): it is the last of the 16. The twin
/// with no action keeps 16 reasons with no DMARC reason.
#[test]
fn reasons_are_capped() {
    assert_eq!(MAX_REASONS, 16);
    let zones: Vec<String> = (1..=20).map(|n| format!("bl{n}.test")).collect();
    let zone_names: Vec<&str> = zones.iter().map(String::as_str).collect();
    let settings = settings(&[("dnsbl.action", "score"), ("dnsbl.score", "1")]);
    let heuristics: Vec<String> = RULING_14.iter().map(|(name, _)| (*name).to_string()).collect();
    let dnsbl = |count: usize| zones.iter().take(count).map(|zone| format!("dnsbl_{}", zone.replace('.', "_"))).collect::<Vec<_>>();

    for (policy, action_reason) in
        [(DmarcPolicy::Reject, Some("dmarc_reject")), (DmarcPolicy::Quarantine, Some("dmarc_quarantine")), (DmarcPolicy::None, None)]
    {
        let result = score(&fixture("all.eml"), &failing("a.test", policy), &listed(&zone_names), &settings);
        let mut expected = heuristics.clone();
        let room = MAX_REASONS - RULING_14.len() - usize::from(action_reason.is_some());
        expected.extend(dnsbl(room));
        expected.extend(action_reason.map(str::to_string));
        assert_eq!(result.reasons, expected, "p={}: {result:?}", policy.as_str());
        assert_eq!(result.score, 18.0 + 20.0, "{result:?}");
    }
    let result = finished(&fixture("all.eml"), &failing("a.test", DmarcPolicy::None), &listed(&zone_names), &settings);
    assert_eq!((result.verdict, result.action), (Verdict::Reject, Verdict::Accept), "the score refuses at the end: {result:?}");
}

/// B7: on port 25 a `reject` action of the built-in filter ends the chain: no later step (ClamAV, rspamd, the registry)
/// starts. The twin: an accepted message starts each of the three steps.
///
/// Fix round 1, I2: on the webhook path the message is stored, so a built-in `reject` does not end the chain: the
/// later steps run (ClamAV scans the junk copy) and the copy is `junk`.
#[tokio::test]
async fn a_reject_ends_the_chain() {
    let (h, inst) = instance(&[]).await;
    let steps = inst.filter_steps();
    let raw = fixture("clean.eml");
    let result = chain(&inst, &raw, &failing("b.test", DmarcPolicy::Reject), InboundPath::Smtp).await;
    assert_eq!(result.verdict, Verdict::Reject, "{result:?}");
    assert_eq!(*steps.borrow(), 0, "no step after the built-in filter");

    let result = chain(&inst, &raw, &passing("b.test"), InboundPath::Smtp).await;
    assert_eq!(result.verdict, Verdict::Accept, "{result:?}");
    assert_eq!(*steps.borrow(), 3, "the twin: ClamAV, rspamd and the registry");

    let two = auth("b.test", AuthResult::PermError, DmarcPolicy::None, Some(DmarcCause::TwoDomains));
    for (auth, case) in [(failing("b.test", DmarcPolicy::Reject), "p=reject"), (two, "two_domains")] {
        let before = *steps.borrow();
        let result = chain(&inst, &raw, &auth, InboundPath::Webhook).await;
        assert_eq!((result.verdict, result.smtp_code.as_deref()), (Verdict::Junk, None), "{case}: {result:?}");
        assert_eq!(*steps.borrow() - before, 3, "{case}: the later steps run on the webhook path");
    }
    drop(h);
}

/// B8: with `dnsbl.action = score` a listing adds `dnsbl.score` and the reason `dnsbl_<zone>` (the zone in lower case,
/// `_` for each byte outside `[a-z0-9_]`, the code cut to 64 bytes; Task 9 fix round 2, N-1). The twin: with
/// `dnsbl.action = reject` the session refused the client already, so the filter adds nothing.
#[test]
fn dnsbl_score_adds() {
    let raw = fixture("clean.eml");
    let pass = passing("b.test");
    let result = score(&raw, &pass, &listed(&["bl.test"]), &settings(&[("dnsbl.action", "score"), ("dnsbl.score", "5")]));
    assert_eq!((result.verdict, result.score), (Verdict::Accept, 5.0), "{result:?}");
    assert_eq!(reasons(&result), ["dnsbl_bl_test"], "{result:?}");
    let long = format!("{}.Example-Zone.test", "x".repeat(70));
    let result = score(&raw, &pass, &listed(&["BL.Zen-1.test", &long]), &settings(&[("dnsbl.action", "score")]));
    let cut = format!("dnsbl_{}", "x".repeat(58));
    assert_eq!(reasons(&result), ["dnsbl_bl_zen_1_test", cut.as_str()], "{result:?}");

    let result = score(&raw, &pass, &listed(&["bl.test"]), &settings(&[("dnsbl.action", "reject"), ("dnsbl.score", "5")]));
    assert_eq!((result.score, result.reasons.is_empty()), (0.0, true), "{result:?}");
}

/// Ruling 28, review R2 of Task 7: the From domains of the index are in A-label form, so the Unicode form and the
/// punycode form of one domain are one domain (no `two_domains`). The twin: two real domains are two.
#[test]
fn from_domains_are_a_labels() {
    let raw = with_from("From: a@b\u{fc}cher.test, b@XN--BCHER-KVA.test.");
    let parsed = parse(&raw);
    assert_eq!(parsed.from_domains, ["xn--bcher-kva.test"], "{parsed:?}");
    let raw = with_from("From: a@b\u{fc}cher.test, b@b.test");
    let parsed = parse(&raw);
    assert_eq!(parsed.from_domains, ["xn--bcher-kva.test", "b.test"], "{parsed:?}");
}

/// A harness and an instance with the settings of [`settings`] and `more` (the chain reads `inst.settings`; the harness
/// reads its setting values as JSON, so a number text such as `16` would not be a text there).
async fn instance(more: &[(&str, &str)]) -> (MailHarness, Arc<MailInstance>) {
    let h = MailHarness::start(&[]).await;
    let dns = Arc::new(FakeDns::from_json(&json!({})).expect("an empty table"));
    let inst = MailInstance::new(Arc::clone(h.cx()), settings(more), dns as Arc<dyn Dns>);
    (h, inst)
}

/// The chain for `raw` with `auth` on `path`, with no DNSBL listing.
async fn chain(inst: &MailInstance, raw: &[u8], auth: &AuthResults, path: InboundPath) -> FilterResult {
    chain_with(inst, raw, auth, &DnsblResult::default(), path).await
}

/// The chain for `raw` with `auth` and `dnsbl` on `path`.
async fn chain_with(inst: &MailInstance, raw: &[u8], auth: &AuthResults, dnsbl: &DnsblResult, path: InboundPath) -> FilterResult {
    let parsed = parse(raw);
    let envelope = envelope();
    let ours = ours();
    let raw = &bytes::Bytes::copy_from_slice(raw);
    let input = FilterInput { id: "tx-1", envelope: &envelope, raw, parsed: &parsed, auth, dnsbl, our_domains: &ours };
    run_chain(inst, &input, path).await
}
