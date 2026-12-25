//! The `mailproto.filters` step of the filter chain (plan mail-3, Task 10; spec 23.1; rulings 16, 20, 21, M-2, M-c;
//! pre-flight F5; security C15, C18, C26, C43): the answers of the entries, a failed entry and `filterFailure`, a virus
//! that no filter can clear, and the caps of the input.
//!
//! The entries are JS code of the app `crm` in a real pool ([`MailHarness::with_registry`]); each entry picks its
//! answer by the `Subject` of the message. The chain runs through [`run_chain`], the function that the end of the data
//! calls from Task 11 on.
//!
//! Test rules: no sleep, no poll, no random input. clamd is the in-process fake of `test_support` on loopback, port 0.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ferrobase_data::test_id;
use ferrobase_pkg_mailproto::EXTRACT;
use ferrobase_pkg_mailproto::auth_results::{
    Aligned, ArcResult, AuthResult, AuthResults, DkimResult, DmarcPolicy, DmarcResult, IprevResult, SpfResult,
};
use ferrobase_pkg_mailproto::dns::{Dns, FakeDns};
use ferrobase_pkg_mailproto::dnsbl::DnsblResult;
use ferrobase_pkg_mailproto::filters::builtin::score_message;
use ferrobase_pkg_mailproto::filters::registry::{FILTER_REJECT_TEXT, MAX_INPUT_HEADER_BYTES, MAX_INPUT_TEXT_BYTES, filter_input};
use ferrobase_pkg_mailproto::filters::{FilterInput, FilterResult, InboundPath, run_chain};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::instance::MailInstance;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::route::Recipient;
use ferrobase_pkg_mailproto::settings::MailSettings;
use ferrobase_pkg_mailproto::smtp::Envelope;
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, ParsedMessage, parse_message};
use ferrobase_pkg_mailproto::test_support::{EICAR, FakeClamd, MailHarness};
use serde_json::{Value, json};

/// The parse limits of the one parse (the defaults of the settings).
const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

/// The transaction id of each test.
const ID: &str = "01JTESTTRANSACTION000000010";

/// The filters of the app: the first entry answers by the subject; the second entry refuses a message with the subject
/// `virus`, and throws too for the subject `throw`. `sizes` gives the byte counts of `headers` (name and value bytes;
/// the test values are ASCII) and of `text`. For `secret-q4-salaries` the first entry throws an error that holds the
/// subject; for `secret-q4-invalid` it answers an unknown key that holds the subject (the result check refuses it, and
/// the path of the fault quotes the key). For `loop-headers` and `loop-none` it answers a reason that shows the `auto-submitted` and
/// `x-tinycld-loop` values (`undef` for no key; the count, then the values) and whether a name has an upper-case letter.
const FILTERS: &str = "import { registries } from 'ferrobase:server'
const subject = (input) => (input.headers.subject || [''])[0]
const part = (values) => values === undefined ? 'undef' : values.length + '_' + values.join('_').replace(/-/g, '_')
const loopReason = (h) => 'g7_' + part(h['auto-submitted']) + '_' + part(h['x-tinycld-loop']) + '_'
    + (Object.keys(h).some((name) => name !== name.toLowerCase()) ? 'upper' : 'lower')
registries.provide('mailproto.filters', (input) => {
    switch (subject(input)) {
        case 'secret-q4-salaries': throw new Error('SECRET-BODY-TEXT ' + subject(input))
        case 'secret-q4-invalid': return { ['SECRET-BODY-TEXT ' + subject(input)]: 1 }
        case 'loop-headers':
        case 'loop-none': return { reason: loopReason(input.headers) }
        case 'reject-me': return { verdict: 'reject', smtpCode: '5.7.1', reason: 'app_rule' }
        case 'reject-code': return { verdict: 'reject', smtpCode: '5.7.26' }
        case 'tempfail-me': return { verdict: 'tempfail', smtpCode: '4.7.0' }
        case 'discard-me': return { verdict: 'discard' }
        case 'throw': throw new Error('the filter fails')
        case 'bad-reason': return { reason: 'rspamd_reject' }
        case 'junk-me': return { verdict: 'junk', score: 9, reason: 'app_rule' }
        case 'nothing': return undefined
        case 'clear-me': return { verdict: 'accept', score: 0 }
        case 'raise-score': return { score: 20 }
        case 'sizes': {
            let headers = 0
            for (const [name, values] of Object.entries(input.headers)) {
                for (const value of values) headers += name.length + value.length
            }
            return { reason: 'h_' + headers + '_t_' + input.text.length }
        }
        default: return { verdict: 'accept', score: 0, reason: 'app_saw_' + input.verdict }
    }
})
registries.provide('mailproto.filters', (input) => {
    if (subject(input) === 'throw') throw new Error('the second filter fails')
    return subject(input) === 'virus' ? { verdict: 'reject', smtpCode: '5.7.1', reason: 'app_drop' } : undefined
})
";

/// The settings of the defaults and `more` (each value a text, as the declaration has them).
fn settings(more: &[(&str, &str)]) -> MailSettings {
    let mut map: BTreeMap<String, Option<Value>> =
        BTreeMap::from([("hostname".to_string(), Some(json!("mx.a.test"))), ("outbound".to_string(), Some(json!("direct")))]);
    for (key, value) in more {
        map.insert((*key).to_string(), Some(json!(value)));
    }
    MailSettings::from_map(&map).expect("the settings parse")
}

/// An instance of the context of `h` with the settings `more`.
fn instance_of(h: &MailHarness, more: &[(&str, &str)]) -> Arc<MailInstance> {
    let dns = Arc::new(FakeDns::from_json(&json!({})).expect("an empty table"));
    MailInstance::new(Arc::clone(h.cx()), settings(more), dns as Arc<dyn Dns>)
}

/// A harness with the filters of [`FILTERS`] and an instance with the settings `more`.
async fn with_filters(more: &[(&str, &str)]) -> (MailHarness, Arc<MailInstance>) {
    let h = MailHarness::with_registry(&[], FILTERS).await;
    let inst = instance_of(&h, more);
    (h, inst)
}

/// A clean message from `b.test` with `subject` and the body `body`.
fn message_with(subject: &str, body: &str) -> Vec<u8> {
    format!(
        "Message-ID: <reg-1@b.test>\r\nDate: Wed, 23 Dec 2026 10:00:00 +0000\r\nFrom: Bob Sender <bob@b.test>\r\nTo: Ann <ann@a.test>\r\n\
         Subject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

/// A clean message with `subject`.
fn message(subject: &str) -> Vec<u8> {
    message_with(subject, "Hello Ann.")
}

/// A message with the subject `virus` and the EICAR test text as the body of an attachment.
fn eicar() -> Vec<u8> {
    format!(
        "Message-ID: <reg-eicar@b.test>\nDate: Wed, 23 Dec 2026 10:00:00 +0000\nFrom: Bob Sender <bob@b.test>\nTo: Ann <ann@a.test>\n\
         Subject: virus\nMIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=\"mix\"\n\n--mix\n\
         Content-Type: text/plain; charset=utf-8\n\nThe file is attached.\n--mix\nContent-Type: text/plain; name=\"eicar.txt\"\n\
         Content-Disposition: attachment; filename=\"eicar.txt\"\nContent-Transfer-Encoding: 7bit\n\n{EICAR}\n--mix--\n"
    )
    .into_bytes()
}

/// The envelope of a client of `b.test` with the recipient `ann@a.test`.
fn envelope() -> Envelope {
    Envelope {
        mail_from: "bob@b.test".to_string(),
        rcpts: vec![("ann@a.test".to_string(), Recipient::Mailbox { mailbox: "ann".to_string(), address: "addr-ann".to_string() })],
        helo: "mx.b.test".to_string(),
        extended: true,
        client: "192.0.2.1".parse().expect("an address"),
        tls: None,
        size_hint: None,
        dnsbl: DnsblResult::default(),
    }
}

/// The auth results of a message that passes SPF, DKIM and DMARC.
fn passing() -> AuthResults {
    AuthResults {
        spf: SpfResult { result: AuthResult::Pass, domain: "b.test".to_string() },
        dkim: vec![DkimResult { result: AuthResult::Pass, domain: "b.test".to_string(), selector: "sel".to_string() }],
        dmarc: DmarcResult {
            result: AuthResult::Pass,
            policy: DmarcPolicy::Reject,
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

/// The parse of `raw`.
fn parse(raw: &[u8]) -> ParsedMessage {
    let parsed = parse_message(raw, &LIMITS);
    assert!(parsed.parse_ok, "the parse of the test message");
    parsed
}

/// The chain for `raw` on `path`.
async fn chain(inst: &MailInstance, raw: &[u8], path: InboundPath) -> FilterResult {
    let parsed = parse(raw);
    let envelope = envelope();
    let auth = passing();
    let dnsbl = DnsblResult::default();
    let ours = vec!["a.test".to_string()];
    let raw = &bytes::Bytes::copy_from_slice(raw);
    let input = FilterInput { id: ID, envelope: &envelope, raw, parsed: &parsed, auth: &auth, dnsbl: &dnsbl, our_domains: &ours };
    run_chain(inst, &input, path).await
}

/// The verdict, the action and the reply of `result`.
fn reply(result: &FilterResult) -> (Verdict, Verdict, Option<u16>, Option<&str>, Option<&str>) {
    (result.verdict, result.action, result.smtp_reply, result.smtp_code.as_deref(), result.smtp_text.as_deref())
}

/// The reason codes of `result` as texts.
fn reasons(result: &FilterResult) -> Vec<String> {
    result.reasons.iter().map(ToString::to_string).collect()
}

/// G2 (spec 23.1, ruling 20): a `reject` of a filter is `550` with the code of the answer, and adds its reason. The
/// twins: `accept` (the entry saw the verdict `accept`) and `undefined` change nothing. A `tempfail` is `451` with its
/// code on port 25, and `junk` on the webhook path.
#[tokio::test]
async fn a_js_filter_rejects() {
    let (_h, inst) = with_filters(&[]).await;

    let rejected = chain(&inst, &message("reject-me"), InboundPath::Smtp).await;
    assert_eq!(reply(&rejected), (Verdict::Reject, Verdict::Reject, Some(550), Some("5.7.1"), Some(FILTER_REJECT_TEXT)), "{rejected:?}");
    assert_eq!(reasons(&rejected), ["app_rule"]);
    let coded = chain(&inst, &message("reject-code"), InboundPath::Smtp).await;
    assert_eq!(reply(&coded), (Verdict::Reject, Verdict::Reject, Some(550), Some("5.7.26"), Some(FILTER_REJECT_TEXT)), "{coded:?}");

    let ok = chain(&inst, &message("ok"), InboundPath::Smtp).await;
    assert_eq!(reply(&ok), (Verdict::Accept, Verdict::Accept, None, None, None), "{ok:?}");
    assert_eq!(reasons(&ok), ["app_saw_accept"]);
    let nothing = chain(&inst, &message("nothing"), InboundPath::Smtp).await;
    assert_eq!(reply(&nothing), (Verdict::Accept, Verdict::Accept, None, None, None), "{nothing:?}");
    assert!(nothing.reasons.is_empty(), "{nothing:?}");

    let tempfail = chain(&inst, &message("tempfail-me"), InboundPath::Smtp).await;
    assert_eq!(
        reply(&tempfail),
        (Verdict::Tempfail, Verdict::Tempfail, Some(451), Some("4.7.0"), Some("Temporary failure of the message filters, try again later")),
        "{tempfail:?}"
    );
    let webhook = chain(&inst, &message("tempfail-me"), InboundPath::Webhook).await;
    assert_eq!(reply(&webhook), (Verdict::Junk, Verdict::Tempfail, None, None, None), "{webhook:?}");

    let discarded = chain(&inst, &message("discard-me"), InboundPath::Smtp).await;
    assert_eq!(reply(&discarded), (Verdict::Discard, Verdict::Discard, None, None, None), "{discarded:?}");
}

/// G3 (ruling 20, M-c; security C43; pre-flight F5): a filter that throws follows `filterFailure`. With the default
/// `accept` the message goes on with the reason `registry_error`, and the log has one `error` line
/// `mail_filter_failed` for each failed entry that names the package and the code; two failed entries give the reason
/// one time. With `tempfail` it is `451 4.7.1` with the reason `registry_tempfail`. An answer that the result check
/// refuses (security C18) is a failure too. With no pool (an app with no server code) the step changes nothing, also
/// with `tempfail`.
#[tokio::test]
async fn a_throw_follows_filter_failure() {
    let (_h, inst) = with_filters(&[]).await;
    let (log, accepted) = ferrobase_testlog::capture_async(chain(&inst, &message("throw"), InboundPath::Smtp)).await;
    assert_eq!(reply(&accepted), (Verdict::Accept, Verdict::Accept, None, None, None), "{accepted:?}");
    // Both entries throw: each one has its line, and the row has the reason one time (review M-4).
    assert_eq!(reasons(&accepted), ["registry_error"]);
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_filter_failed")).collect();
    assert_eq!(lines.len(), 2, "{:?}", log.events);
    for line in lines {
        assert_eq!(line.level, tracing::Level::ERROR);
        assert_eq!(line.field("package"), Some("crm"));
        assert_eq!(line.field("code"), Some("registry_entry_failed"));
        assert_eq!(line.field("id"), Some(ID));
    }

    let (_h, inst) = with_filters(&[("filterFailure", "tempfail")]).await;
    let tempfail = chain(&inst, &message("throw"), InboundPath::Smtp).await;
    assert_eq!(
        reply(&tempfail),
        (Verdict::Tempfail, Verdict::Tempfail, Some(451), Some("4.7.1"), Some("Temporary failure of the message filters, try again later")),
        "{tempfail:?}"
    );
    assert_eq!(reasons(&tempfail), ["registry_tempfail"]);
    let (log, invalid) = ferrobase_testlog::capture_async(chain(&inst, &message("bad-reason"), InboundPath::Smtp)).await;
    assert_eq!(invalid.verdict, Verdict::Tempfail, "{invalid:?}");
    assert_eq!(reasons(&invalid), ["registry_tempfail"], "the refused reason rspamd_reject is not stored");
    let codes: Vec<_> =
        log.events.iter().filter(|event| event.field("event") == Some("mail_filter_failed")).map(|event| event.field("code")).collect();
    assert_eq!(codes, [Some("registry_result_invalid")]);

    let h = MailHarness::with_secrets(&[], &[]).await;
    let no_pool = instance_of(&h, &[("filterFailure", "tempfail")]);
    let unchanged = chain(&no_pool, &message("throw"), InboundPath::Smtp).await;
    assert_eq!(reply(&unchanged), (Verdict::Accept, Verdict::Accept, None, None, None), "{unchanged:?}");
    assert!(unchanged.reasons.is_empty(), "{unchanged:?}");
}

/// G3b (security C50): the log of a filter that throws holds the package and a fixed code, never the text of the throw.
/// The entry throws `SECRET-BODY-TEXT` and the subject: the capture has one line `mail_filter_failed` that names `crm`,
/// and no event (its message, a field or a field of a span) and no span holds the text or the subject.
#[tokio::test]
async fn a_throw_logs_no_message_text() {
    let (_h, inst) = with_filters(&[]).await;
    let (log, result) = ferrobase_testlog::capture_async(chain(&inst, &message("secret-q4-salaries"), InboundPath::Smtp)).await;
    assert_eq!(reasons(&result), ["registry_error"], "{result:?}");
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_filter_failed")).collect();
    assert_eq!(lines.len(), 1, "{:?}", log.events);
    assert_eq!(lines[0].field("package"), Some("crm"));
    assert_eq!(lines[0].field("code"), Some("registry_entry_failed"));
    for needle in ["SECRET-BODY-TEXT", "secret-q4-salaries"] {
        assert!(!holds(&log, needle), "a captured line holds {needle}: {:?}", log.events);
    }
}

/// Whether an event or a span of `log` holds `needle`: in the message of an event, a field or a field of a span.
fn holds(log: &ferrobase_testlog::Captured, needle: &str) -> bool {
    let in_map = |map: &BTreeMap<String, String>| map.values().any(|value| value.contains(needle));
    log.events
        .iter()
        .any(|event| event.message.contains(needle) || in_map(&event.fields) || event.spans.iter().any(|(_, fields)| in_map(fields)))
        || log.spans.iter().any(|span| in_map(&span.fields))
}

/// G3c (security C50): a refused answer of a filter logs a fixed code, never the path or the reason of the fault. The
/// answer has a key that holds `SECRET-BODY-TEXT` and the subject: the capture has one line `mail_filter_failed` with
/// the code `registry_result_invalid`, and no captured line holds the text or the subject.
#[tokio::test]
async fn an_invalid_answer_logs_no_message_text() {
    let (_h, inst) = with_filters(&[]).await;
    let (log, result) = ferrobase_testlog::capture_async(chain(&inst, &message("secret-q4-invalid"), InboundPath::Smtp)).await;
    assert_eq!(reasons(&result), ["registry_error"], "{result:?}");
    let codes: Vec<_> =
        log.events.iter().filter(|event| event.field("event") == Some("mail_filter_failed")).map(|event| event.field("code")).collect();
    assert_eq!(codes, [Some("registry_result_invalid")], "{:?}", log.events);
    for needle in ["SECRET-BODY-TEXT", "secret-q4-invalid"] {
        assert!(!holds(&log, needle), "a captured line holds {needle}: {:?}", log.events);
    }
}

/// G7 (security C50 review; spec 23.1): an entry reads the loop headers. `Auto-Submitted: auto-replied` gives
/// `['auto-replied']`, two `X-TinyCld-Loop` fields give `['a', 'b']` in message order, and each name is in lower case.
/// The twin with neither field has no key (`undefined` in JS).
#[tokio::test]
async fn an_entry_reads_loop_headers() {
    let (_h, inst) = with_filters(&[]).await;
    let raw = "Message-ID: <reg-loop@b.test>\r\nDate: Wed, 23 Dec 2026 10:00:00 +0000\r\nFrom: Bob Sender <bob@b.test>\r\n\
               To: Ann <ann@a.test>\r\nSubject: loop-headers\r\nAuto-Submitted: auto-replied\r\nX-TinyCld-Loop: a\r\n\
               MIME-Version: 1.0\r\nX-TinyCld-Loop: b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello Ann.\r\n";
    let result = chain(&inst, raw.as_bytes(), InboundPath::Smtp).await;
    assert_eq!(reasons(&result), ["g7_1_auto_replied_2_a_b_lower"], "{result:?}");

    let twin = chain(&inst, &message("loop-none"), InboundPath::Smtp).await;
    assert_eq!(reasons(&twin), ["g7_undef_undef_lower"], "{twin:?}");
}

/// Review I-4 (ruling 20, pre-flight F5; security C43): a `RegistryError` follows `filterFailure`. The catalogue of the
/// pool has only `mailproto.extract`, so the call of `mailproto.filters` is `unknown_registry`: with `tempfail` the
/// message is `451 4.7.1` with the reason `registry_tempfail`, with `accept` it goes on with `registry_error`. Each
/// case has one `error` line `mail_filter_failed` with the code `unknown_registry`.
#[tokio::test]
async fn a_registry_error_follows_filter_failure() {
    let code = "import { registries } from 'ferrobase:server'\nvoid registries\n";
    for (failure, verdict, reply_code, reason) in
        [("tempfail", Verdict::Tempfail, Some(451), "registry_tempfail"), ("accept", Verdict::Accept, None, "registry_error")]
    {
        let h = MailHarness::with_registry_catalogue(&[], code, &[EXTRACT]).await;
        let inst = instance_of(&h, &[("filterFailure", failure)]);
        let (log, result) = ferrobase_testlog::capture_async(chain(&inst, &message("ok"), InboundPath::Smtp)).await;
        assert_eq!((result.verdict, result.smtp_reply), (verdict, reply_code), "{failure}: {result:?}");
        assert_eq!(reasons(&result), [reason], "{failure}");
        let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_filter_failed")).collect();
        assert_eq!(lines.len(), 1, "{failure}: {:?}", log.events);
        assert_eq!(lines[0].level, tracing::Level::ERROR);
        assert_eq!(lines[0].field("code"), Some("unknown_registry"));
        assert_eq!(lines[0].field("id"), Some(ID));
    }
}

/// Review I-3 (ruling T10-d): a filter's score never lowers the score. A message with no `Date` has the score 1, which
/// is above `junkScore = 0.5`: `{ verdict: 'accept', score: 0 }` keeps the score 1 and the verdict `junk`. The twin: a
/// higher score replaces the score, and the thresholds read it (20 is above `rejectScore = 15`).
#[tokio::test]
async fn a_filter_score_never_lowers_the_score() {
    let (_h, inst) = with_filters(&[("junkScore", "0.5")]).await;
    let raw = b"Message-ID: <reg-nodate@b.test>\r\nFrom: Bob Sender <bob@b.test>\r\nTo: Ann <ann@a.test>\r\nSubject: clear-me\r\n\
                MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello Ann.\r\n";
    let kept = chain(&inst, raw, InboundPath::Smtp).await;
    assert_eq!(reply(&kept), (Verdict::Junk, Verdict::Accept, None, None, None), "{kept:?}");
    assert!((kept.score - 1.0).abs() < f64::EPSILON, "{kept:?}");
    assert_eq!(reasons(&kept), ["no_date"]);

    let raised = chain(&inst, &message("raise-score"), InboundPath::Smtp).await;
    assert_eq!(
        reply(&raised),
        (Verdict::Reject, Verdict::Accept, Some(550), Some("5.7.1"), Some("Message refused by the spam filter")),
        "{raised:?}"
    );
    assert!((raised.score - 20.0).abs() < f64::EPSILON, "{raised:?}");
}

/// G4 (ruling 20): `{ verdict: 'junk', score: 9, reason: 'app_rule' }` gives the verdict `junk`, the score 9 and the
/// reason `app_rule` as the filter gave it (no prefix, ruling M-2), and the index row of the stored copy has them.
#[tokio::test]
async fn junk_and_score() {
    let (h, inst) = with_filters(&[]).await;
    let raw = message("junk-me");
    let result = chain(&inst, &raw, InboundPath::Smtp).await;
    assert_eq!(reply(&result), (Verdict::Junk, Verdict::Junk, None, None, None), "{result:?}");
    assert!((result.score - 9.0).abs() < f64::EPSILON, "{result:?}");
    assert_eq!(reasons(&result), ["app_rule"]);

    let user = h.make_user("ann", "member");
    let mailbox = test_id("box-ann");
    let text = |value: &str| ferrobase_data::Value::Text(value.to_string());
    let insert = |collection: &str, fields: &[(&str, ferrobase_data::Value)]| {
        let row: ferrobase_data::Row = fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect();
        h.system().insert(collection, row).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    };
    insert("mailproto/mailboxes", &[("id", text(&mailbox)), ("kind", text("personal")), ("name", text("ann")), ("owner", text(&user))]);
    insert(
        "mailproto/members",
        &[("id", text(&test_id("own-ann"))), ("mailbox", text(&mailbox)), ("user", text(&user)), ("role", text("owner"))],
    );
    let files = h.cx().files().expect("the files service");
    let blob = put_raw(&files, None, RawSource::Bytes(bytes::Bytes::from(raw.clone())), 26_214_400).await.expect("the blob");
    let settings = MailSettings::from_context(h.cx()).expect("the settings");
    let ids = ClockIds::new(h.cx().clock());
    let system = h.system();
    let store = Store { data: &system, files: &files, settings: &settings, ids: &ids };
    let target =
        CopyTarget { mailbox, delivered_to: None, state: StateTarget { folder: SpecialFolder::Junk, seen: false, flagged: false } };
    let meta = CopyMeta {
        id: test_id("junk-me"),
        direction: Direction::In,
        verdict: result.verdict,
        score: result.score,
        reasons: reasons(&result),
        auth: None,
        envelope_from: Some("bob@b.test".to_string()),
        sent_by: None,
        received_at: 1_800_000_000_000,
        quota: QuotaMode::Grace,
    };
    let stored = store_copy(store, &blob, &parse(&raw), &target, &meta, &[]);
    assert!(matches!(stored, Ok(CopyOutcome::Stored { .. })), "{stored:?}");
    let row = system.get("mailproto/messages", &meta.id).expect("the read").expect("the row");
    assert_eq!(row.get("verdict"), Some(&text("junk")));
    assert_eq!(row.get("reasons"), Some(&text("app_rule")));
    let score = match row.get("score") {
        Some(ferrobase_data::Value::Real(score)) => *score,
        other => panic!("a real score: {other:?}"),
    };
    assert!((score - 9.0).abs() < f64::EPSILON, "{score}");
}

/// G5 (spec 14.1 item 4, ruling 16; security C15): a filter cannot clear a virus. On port 25 the EICAR message is
/// `554 5.7.1 Virus found` before the registry runs: no entry adds its reason. On the webhook path both entries run
/// (one answers `accept` with the score 0, the other `reject`), and the verdict stays `virus`: on the webhook path a
/// `reject` would be stored as `junk`.
#[tokio::test]
async fn a_filter_cannot_clear_a_virus() {
    let (_fake, addr) = FakeClamd::start().await;
    let clamav = format!("tcp://{addr}");
    let (_h, inst) = with_filters(&[("clamav.address", &clamav)]).await;

    let smtp = chain(&inst, &eicar(), InboundPath::Smtp).await;
    assert_eq!(reply(&smtp), (Verdict::Reject, Verdict::Virus, Some(554), Some("5.7.1"), Some("Virus found")), "{smtp:?}");
    assert_eq!(reasons(&smtp), ["virus"], "no entry ran");

    let webhook = chain(&inst, &eicar(), InboundPath::Webhook).await;
    assert_eq!(reply(&webhook), (Verdict::Virus, Verdict::Virus, None, None, None), "{webhook:?}");
    assert_eq!(reasons(&webhook), ["virus", "app_saw_virus", "app_drop"], "both entries ran");
}

/// G6 (ruling 20; security C26): a message with 100 KiB of headers and 100 KiB of text. The entry sees `headers` of at
/// most 64 KiB (and more than 64 KiB less one field: the fields fill it in order) and `text` of 64 KiB. The input has
/// the keys of `MailprotoFilterInput`.
#[tokio::test]
async fn the_input_is_capped() {
    let pad = "a".repeat(1000);
    let fields: String = (0..100).map(|n| format!("X-Pad-{n:03}: {pad}\r\n")).collect();
    let line = format!("{}\r\n", "b".repeat(98));
    let body = line.repeat(1024);
    let raw = format!(
        "Message-ID: <reg-big@b.test>\r\nDate: Wed, 23 Dec 2026 10:00:00 +0000\r\nFrom: Bob Sender <bob@b.test>\r\nTo: Ann <ann@a.test>\r\n\
         Subject: sizes\r\n{fields}MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}"
    )
    .into_bytes();
    let (_h, inst) = with_filters(&[]).await;

    let result = chain(&inst, &raw, InboundPath::Smtp).await;
    let seen = reasons(&result);
    let sizes: Vec<&str> = seen.first().map_or_default(|code| code.split('_').collect());
    let [_, headers, _, text] = sizes.as_slice() else { panic!("the sizes: {seen:?}") };
    let headers: usize = headers.parse().expect("a header count");
    let text: usize = text.parse().expect("a text count");
    assert!(headers <= MAX_INPUT_HEADER_BYTES && headers > MAX_INPUT_HEADER_BYTES - 1010, "{headers}");
    assert_eq!(text, MAX_INPUT_TEXT_BYTES);

    let parsed = parse(&raw);
    let envelope = envelope();
    let auth = passing();
    let dnsbl = DnsblResult::default();
    let ours = vec!["a.test".to_string()];
    let raw = bytes::Bytes::copy_from_slice(&raw);
    let input = FilterInput { id: ID, envelope: &envelope, raw: &raw, parsed: &parsed, auth: &auth, dnsbl: &dnsbl, our_domains: &ours };
    let current = score_message(&input, &inst.settings);
    let value = filter_input(&input, &current);
    let keys = |value: &Value| value.as_object().map_or_default(|object| object.keys().cloned().collect::<BTreeSet<_>>());
    let want = |names: &[&str]| names.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
    assert_eq!(keys(&value), want(&["envelope", "headers", "auth", "verdict", "score", "reasons", "size", "parts", "text"]));
    assert_eq!(keys(&value["envelope"]), want(&["from", "to", "clientAddress", "helo", "tls"]));
    assert_eq!(keys(&value["parts"][0]), want(&["type", "name", "size"]));
    assert_eq!(value["envelope"]["to"], json!(["ann@a.test"]));
    assert_eq!(value["size"], json!(raw.len()));
    assert_eq!(value["headers"]["subject"], json!(["sizes"]));
    assert_eq!(value["headers"]["x-pad-000"], json!([pad]));
    assert!(value["headers"].get("x-pad-099").is_none(), "the last fields do not fit");
    assert!(value["headers"].get("mime-version").is_none(), "a field after one that does not fit is left out");
}
