//! The `mailproto.filters` registry on port 25 of a server (plan mail-3, Task 10, ruling T10-a, moved to Task 13; spec
//! 23.1; Review Focus 4; security C15, C43, C50): the answer of a JS entry decides the reply to the end of the data, a
//! throw follows `filterFailure` and leaves no text in the log, a junk answer gives a junk copy with its reason, and a
//! virus is refused before any entry runs.
//!
//! Each test starts `ferrobase-test serve` with the domain `example.test`, the users `mgr` and `ann`, and the bind
//! `mailproto.smtp=127.0.0.1:0/plain`. The JS package `filterapp` of the app (the harness option `js_server`, the same
//! option as in `mail_push.rs`) has one `mailproto.filters` entry that picks its answer by the `Subject`, and writes one
//! row `filter` into `filterapp/calls` at each call.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each bind
//! uses port 0; clamd is the in-process fake of the package on loopback, port 0.
use crate::mailproto_server::{InboundScene, MailServerOptions, empty_net, message};

use ferrobase_pkg_mailproto::test_support::{EICAR, FakeClamd};
use serde_json::Value;

const SMTP_PLAIN: &str = "mailproto.smtp=127.0.0.1:0/plain";
const ANN: &str = "ann@example.test";

/// The filter entry of `filterapp`: one row `filter` with the subject for each call, then the answer of the subject.
const FILTERS_CODE: &str = "import { newId, registries } from 'ferrobase:server'
const subject = (input) => (input.headers.subject || [''])[0]
registries.provide('mailproto.filters', async (input, ctx) => {
    await ctx.db.create('filterapp/calls', { id: newId(), kind: 'filter', body: subject(input) })
    switch (subject(input)) {
        case 'reject-me': return { verdict: 'reject', smtpCode: '5.7.26', reason: 'app_rule' }
        case 'throw': throw new Error('SECRET-THROW-TEXT the filter fails')
        case 'junk-me': return { verdict: 'junk', score: 9, reason: 'app_rule' }
        default: return undefined
    }
})
";

/// The options of a server with the filters of [`FILTERS_CODE`], the bind of `smtp`, the empty test network and the
/// env values `env`.
fn options(env: &[(&str, &str)]) -> MailServerOptions {
    MailServerOptions {
        binds: vec![SMTP_PLAIN.to_string()],
        net: Some(empty_net()),
        env: env.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect(),
        js_server: Some(FILTERS_CODE.to_string()),
        ..MailServerOptions::default()
    }
}

/// The reply to the end of the data of the message `id` to ann with `subject` and the body line `body`.
fn send(s: &InboundScene, id: &str, subject: &str, body: &str) -> (u16, String) {
    s.server.send_mail(ANN, &message(id, ANN, subject, body))
}

/// The subjects of the `filter` rows of `filterapp/calls`, as ann reads them, sorted (one subject for each call).
fn filter_calls(s: &InboundScene) -> Vec<String> {
    let rows = s.rows("filterapp/calls");
    let mut subjects: Vec<String> =
        rows.iter().filter(|row| row["kind"] == "filter").map(|row| row["body"].as_str().unwrap_or_default().to_string()).collect();
    subjects.sort();
    subjects
}

/// G2: the subject `reject-me` is `550 5.7.26` (the `smtp_reply` of the filter result, with the `smtpCode` of the entry,
/// which is not the default `5.7.1`) and no message is stored; the twin with the subject `ok` is `250` and stored.
#[test]
fn a_js_filter_rejects() {
    let s = InboundScene::start(options(&[]));
    let (code, text) = send(&s, "g2-a", "reject-me", "Refused.");
    assert_eq!(code, 550, "{text}");
    assert!(text.starts_with("5.7.26 "), "the code of the entry reaches the reply: {text}");
    assert!(s.rows("mailproto/messages").is_empty(), "the refused message is not stored");
    let (code, text) = send(&s, "g2-b", "ok", "Accepted.");
    assert_eq!(code, 250, "{text}");
    assert_eq!(s.rows("mailproto/messages").len(), 1);
    assert_eq!(filter_calls(&s), ["ok", "reject-me"], "the entry ran one time for each message");
    drop(s.server.stop());
}

/// G3 (security C43, C50): a throw with the default `filterFailure = accept` delivers the message, and the log has one
/// `mail_filter_failed` line that names `filterapp` and no text of the throw (the withheld call); with
/// `filterFailure = tempfail` the same message is `451 4.7.1` and not stored.
#[test]
fn a_throw_follows_filter_failure() {
    let s = InboundScene::start(options(&[]));
    let (code, text) = send(&s, "g3-a", "throw", "Thrown.");
    assert_eq!(code, 250, "{text}");
    assert_eq!(s.rows("mailproto/messages").len(), 1, "the message is delivered");
    let log = s.server.stop();
    let failed: Vec<&str> = log.lines().filter(|line| line.contains("mail_filter_failed")).collect();
    assert_eq!(failed.len(), 1, "{log}");
    assert!(failed[0].contains("filterapp"), "{}", failed[0]);
    assert!(!log.contains("SECRET-THROW-TEXT"), "no text of the throw in the log");

    let s = InboundScene::start(options(&[("FERROBASE_PKG_MAILPROTO_FILTER_FAILURE", "tempfail")]));
    let (code, text) = send(&s, "g3-b", "throw", "Thrown.");
    assert_eq!(code, 451, "{text}");
    assert!(text.starts_with("4.7.1 "), "{text}");
    assert!(s.rows("mailproto/messages").is_empty(), "the tempfailed message is not stored");
    drop(s.server.stop());
}

/// G4: `{ verdict: 'junk', score: 9, reason: 'app_rule' }` gives a copy in the junk folder of ann's mailbox, with the
/// verdict `junk`, the score 9 and the reason `app_rule` on the index row. The twin of the folder is the inbox copy of G2.
#[test]
fn junk_and_score() {
    let s = InboundScene::start(options(&[]));
    let (code, text) = send(&s, "g4", "junk-me", "Junk.");
    assert_eq!(code, 250, "{text}");
    let messages = s.rows("mailproto/messages");
    let [row] = messages.as_slice() else { panic!("one message: {messages:?}") };
    assert_eq!((&row["verdict"], row["score"].as_f64()), (&Value::from("junk"), Some(9.0)), "{row}");
    let reasons = row["reasons"].as_str().unwrap_or_default();
    assert!(reasons.split(' ').any(|reason| reason == "app_rule"), "{row}");
    let states = s.rows("mailproto/states");
    let [state] = states.as_slice() else { panic!("one state row: {states:?}") };
    let junk = s.folder(row["mailbox"].as_str().unwrap_or_default(), "junk");
    assert_eq!(state["folder"].as_str(), Some(junk.as_str()), "{state}");
    drop(s.server.stop());
}

/// G5 (security C15): with clamd on, a message with EICAR is `554 5.7.1` and the entry never runs (no `filter` row);
/// the twin, a clean message, is `250` and the entry runs one time.
#[test]
fn a_filter_cannot_clear_a_virus() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("a runtime");
    let (_clamd, address) = runtime.block_on(FakeClamd::start());
    let clamd = format!("tcp://{address}");
    let s = InboundScene::start(options(&[("FERROBASE_PKG_MAILPROTO_CLAMAV_ADDRESS", &clamd)]));
    let (code, text) = send(&s, "g5-a", "ok", EICAR);
    assert_eq!(code, 554, "{text}");
    assert!(text.starts_with("5.7.1 "), "{text}");
    assert!(filter_calls(&s).is_empty(), "the entry did not run for the virus");
    let (code, text) = send(&s, "g5-b", "ok", "Clean.");
    assert_eq!(code, 250, "{text}");
    assert_eq!(filter_calls(&s), ["ok"], "the entry ran for the clean message");
    drop(s.server.stop());
}
