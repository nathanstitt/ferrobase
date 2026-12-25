//! The work after the commit of an SMTP message in a server (plan mail-3, Tasks 12 and 13, ruling T12-a; spec 22.2,
//! 23.2; Review Focus 6): the push of new mail reaches the capture file of the push service, `mailproto.delivered`
//! entries of the app get their input, two messages in one batch are one push, and a failing entry keeps the mail.
//!
//! Each test starts `ferrobase-test serve` (the push transport is `capture`, its default; the file is
//! `<data>/captured-push.jsonl`) with the domain `example.test`, the users `mgr` and `ann`, and the bind
//! `mailproto.smtp=127.0.0.1:0/plain`. The JS package `filterapp` of the app (the harness option `js_server`, the same
//! option as in `mail_filters_registry.rs`) has a `mailproto.delivered` entry. A test waits for the after-commit work
//! with the test route `GET /api/mailproto/_test/after-commit`.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each bind
//! uses port 0.
use crate::mailproto_server::{InboundScene, MailServerOptions, empty_net, message};

use serde_json::{Value, json};

const SMTP_PLAIN: &str = "mailproto.smtp=127.0.0.1:0/plain";
const ANN: &str = "ann@example.test";

/// A `mailproto.delivered` entry that writes its input into a row `delivered` of `filterapp/calls`.
const DELIVERED_CODE: &str = "import { newId, registries } from 'ferrobase:server'
registries.provide('mailproto.delivered', async (input, ctx) => {
    await ctx.db.create('filterapp/calls', { id: newId(), kind: 'delivered', body: JSON.stringify(input) })
    return null
})
";

/// A `mailproto.delivered` entry that throws an error whose text must not reach the log.
const THROWING_CODE: &str = "import { registries } from 'ferrobase:server'
registries.provide('mailproto.delivered', async () => {
    throw new Error('SECRET-THROW-TEXT the delivered entry fails')
})
";

/// The options of a server with `notifyBatch = batch`, the bind of `smtp`, the empty test network and the server code
/// `code` of `filterapp` (none for `None`).
fn options(batch: &str, code: Option<&str>) -> MailServerOptions {
    MailServerOptions {
        binds: vec![SMTP_PLAIN.to_string()],
        net: Some(empty_net()),
        env: vec![("FERROBASE_PKG_MAILPROTO_NOTIFY_BATCH".to_string(), batch.to_string())],
        js_server: code.map(str::to_string),
        ..MailServerOptions::default()
    }
}

/// Sends the message `id` with `subject` to ann; it must be accepted.
fn send(s: &InboundScene, id: &str, subject: &str) {
    let (code, text) = s.server.send_mail(ANN, &message(id, ANN, subject, "Hello Ann."));
    assert_eq!(code, 250, "{id}: {text}");
}

/// The rows of `filterapp/calls` of `kind`, as ann reads them.
fn calls(s: &InboundScene, kind: &str) -> Vec<Value> {
    s.rows("filterapp/calls").into_iter().filter(|row| row["kind"] == kind).collect()
}

/// N4 (B6 at server level; N4c, N4d): an SMTP message to ann, who has one device, with `notifyBatch = 0s`: the capture
/// file gets one push with the collapse key `mail` and the data `{ mailbox, message }`, and the `mailproto.delivered`
/// entry gets `{ message, mailbox, thread, users: [ann], verdict: 'accept' }` (a real `PackagePush::send` and a real
/// registry call).
#[test]
fn delivery_pushes_and_calls_delivered() {
    let s = InboundScene::start(options("0s", Some(DELIVERED_CODE)));
    s.server.add_device(&s.ann);
    send(&s, "n4", "Pushed");
    let counts = s.server.after_commit(1, 1, 1);
    assert_eq!(counts["pushed"], 1, "{counts}");
    let messages = s.rows("mailproto/messages");
    let [row] = messages.as_slice() else { panic!("one message: {messages:?}") };
    let (id, mailbox, thread) = (row["id"].clone(), row["mailbox"].clone(), row["thread"].clone());

    let pushes = s.server.captured_push();
    let [push] = pushes.as_slice() else { panic!("one push: {} lines", pushes.len()) };
    assert_eq!(push["payload"]["headers"]["apns-collapse-id"], "mail");
    assert_eq!((&push["payload"]["body"]["mailbox"], &push["payload"]["body"]["message"]), (&mailbox, &id));
    assert_eq!(push["user"], s.ann_id.as_str());

    let delivered = calls(&s, "delivered");
    let [call] = delivered.as_slice() else { panic!("one delivered call: {delivered:?}") };
    let input: Value = serde_json::from_str(call["body"].as_str().unwrap_or_default()).expect("the input as JSON");
    assert_eq!(input, json!({ "message": id, "mailbox": mailbox, "thread": thread, "users": [s.ann_id], "verdict": "accept" }));
    drop(s.server.stop());
}

/// N5 (ruling 23): with `notifyBatch = 1h` two messages to ann go into the batch, and one drain (the test route) sends
/// one push `2 new messages`. No push comes before the drain.
#[test]
fn two_messages_are_one_push() {
    let s = InboundScene::start(options("1h", None));
    s.server.add_device(&s.ann);
    send(&s, "n5-a", "First");
    send(&s, "n5-b", "Second");
    let counts = s.server.after_commit(0, 2, 0);
    assert_eq!(counts["batched"], 2, "{counts}");
    assert!(s.server.captured_push().is_empty(), "no push before the drain");
    assert_eq!(s.server.drain(), 1);
    let pushes = s.server.captured_push();
    let [push] = pushes.as_slice() else { panic!("one push: {} lines", pushes.len()) };
    assert_eq!(push["payload"]["body"]["aps"]["alert"]["title"], "2 new messages");
    drop(s.server.stop());
}

/// N6 (N6c at server level; security C50): the `mailproto.delivered` entry throws. The message is stored, the row of the
/// work goes, and the log has one `warn` line `mail_delivered_failed` that names the package, and no text of the throw.
/// The twin of the stored message is N4.
#[test]
fn a_failing_delivered_entry_keeps_the_mail() {
    let s = InboundScene::start(options("1h", Some(THROWING_CODE)));
    send(&s, "n6", "Kept");
    s.server.after_commit(1, 1, 0);
    assert_eq!(s.rows("mailproto/messages").len(), 1, "the message is stored");
    let log = s.server.stop();
    let failed: Vec<&str> = log.lines().filter(|line| line.contains("mail_delivered_failed")).collect();
    assert_eq!(failed.len(), 1, "{log}");
    assert!(failed[0].contains("WARN") && failed[0].contains("filterapp"), "{}", failed[0]);
    assert!(!log.contains("SECRET-THROW-TEXT"), "no text of the throw in the log");
}
