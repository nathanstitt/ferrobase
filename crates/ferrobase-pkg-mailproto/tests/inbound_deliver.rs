//! The delivery of an inbound message (plan mail-3, Task 11; spec 7.2, 10.1, 10.7, 12.5, 15.2; rulings 10, 12, 17, 22,
//! 28, 29; controller carries of Task 11; security C4, C5, C12, C13, C14, C16, C20, C45).
//!
//! Each test uses the fixture of tests/smtp_rcpt.rs (ann and bob with personal mailboxes, the group `team`, the full
//! shared mailbox `support`, the domain `a.test`, one plain listener) on a `FakeDns` whose table gives `b.test` a
//! passing SPF record for the client 192.0.2.1, DMARC records of `q.test` (`p=quarantine`) and `r.test` (`p=reject`),
//! and the DKIM keys of `s.test` and `other.test` (the fixture key `rsa2048` of Task 1). A test calls `receive` with an
//! envelope that it makes, or sends the message through the session (D8, D9).
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD` (60 s, in `SmtpClient`), on a
//! failure path only. Each "refused" case has a twin that passes. A test that lists rows compares sets of ids.
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::files::{ByteRange, FileRecord};
use ferrobase_data::{Expr, Row, Scalar, Value, test_id};
use ferrobase_pkg_mailproto::dns::{Dns, FakeDns};
use ferrobase_pkg_mailproto::dnsbl::DnsblResult;
use ferrobase_pkg_mailproto::filters::InboundPath;
use ferrobase_pkg_mailproto::folders::{SpecialIds, ensure_special};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::inbound::{InboundOutcome, receive};
use ferrobase_pkg_mailproto::model::Verdict;
use ferrobase_pkg_mailproto::route::Recipient;
use ferrobase_pkg_mailproto::smtp::Envelope;
use ferrobase_pkg_mailproto::store::deliver::CopyOutcome;
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, PartEntry, parse_message};
use ferrobase_pkg_mailproto::test_support::{EICAR, FakeClamd, SmtpClient};
use mail_auth::dkim::DkimSigner;
use mail_auth::headers::HeaderWriter;
use serde_json::json;

use crate::auth_spike::{SIGNED, rsa, rsa_record};
use crate::smtp_rcpt::{Fx, ask, codes, fixture_dns, rcpt};

const MESSAGES: &str = "mailproto/messages";
const STATES: &str = "mailproto/states";
const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const ADDRESSES: &str = "mailproto/addresses";

/// The parse limits of the defaults of the settings.
const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

/// The milliseconds of one day.
const DAY_MS: u64 = 86_400_000;

/// The DNS of the module text.
fn table() -> serde_json::Value {
    json!({
        "txt": {
            "b.test": ["v=spf1 ip4:192.0.2.1 -all"],
            "_dmarc.q.test": ["v=DMARC1; p=quarantine"],
            "_dmarc.r.test": ["v=DMARC1; p=reject"],
            "sel._domainkey.s.test": [rsa_record("rsa2048")],
            "sel._domainkey.other.test": [rsa_record("rsa2048")],
        },
    })
}

/// The fixture of tests/smtp_rcpt.rs with `settings` and the DNS of [`table`].
async fn fixture(settings: &[(&str, &str)]) -> Fx {
    let dns = Arc::new(FakeDns::from_json(&table()).expect("the table"));
    fixture_dns(settings, dns as Arc<dyn Dns>).await
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn eq(name: &str, value: &str) -> Expr {
    Expr::Eq(Box::new(Expr::Field(name.into())), Box::new(Expr::Value(Scalar::Text(value.into()))))
}

fn text_of<'a>(row: &'a Row, name: &str) -> &'a str {
    match row.get(name) {
        Some(Value::Text(value)) => value,
        other => panic!("{name} is a text: {other:?}"),
    }
}

fn int_of(row: &Row, name: &str) -> i64 {
    match row.get(name) {
        Some(Value::Int(value)) => *value,
        other => panic!("{name} is an integer: {other:?}"),
    }
}

/// The ids of the personal mailboxes, of the shared mailbox `help` of D1b and of the addresses of the fixture.
fn ann_box() -> String {
    test_id("box-ann")
}

fn bob_box() -> String {
    test_id("box-bob")
}

/// ann's mailbox as a recipient.
fn ann() -> (String, Recipient) {
    ("ann@a.test".to_string(), Recipient::Mailbox { mailbox: ann_box(), address: test_id("a-ann") })
}

/// bob's mailbox as a recipient.
fn bob() -> (String, Recipient) {
    ("bob@a.test".to_string(), Recipient::Mailbox { mailbox: bob_box(), address: test_id("a-bob") })
}

/// The group `team` (ann, bob) as a recipient.
fn team() -> (String, Recipient) {
    ("team@a.test".to_string(), Recipient::Group { group: test_id("team"), address: test_id("a-team") })
}

/// The envelope of a client 192.0.2.1 (`mx.b.test`) from `x@b.test` to `rcpts`.
fn envelope(rcpts: Vec<(String, Recipient)>) -> Envelope {
    Envelope {
        mail_from: "x@b.test".to_string(),
        rcpts,
        helo: "mx.b.test".to_string(),
        extended: true,
        client: "192.0.2.1".parse().expect("an address"),
        tls: None,
        size_hint: None,
        dnsbl: DnsblResult::default(),
    }
}

/// A message with the `Message-ID` `id` from `from`.
fn message(id: &str, from: &str) -> String {
    format!(
        "From: Sender <{from}>\r\nTo: Ann <ann@a.test>\r\nSubject: Hello\r\nMessage-ID: <{id}>\r\nDate: Wed, 23 Dec 2026 10:00:00 +0000\r\n\r\n\
         Hello there.\r\n"
    )
}

/// `body` with a `DKIM-Signature` of `domain` (selector `sel`, the `rsa2048` key) over `headers` on top.
fn signed_by(domain: &str, headers: &[&str], body: &str) -> String {
    signed_with(domain, headers, body, false)
}

/// [`signed_by`]; with `body_length`, the signature has an `l=` tag.
fn signed_with(domain: &str, headers: &[&str], body: &str, body_length: bool) -> String {
    let signer =
        DkimSigner::from_key(rsa("rsa2048")).domain(domain).selector("sel").headers(headers.iter().copied()).body_length(body_length);
    format!("{}{body}", signer.sign(body.as_bytes()).expect("a signature").to_header())
}

/// The bytes of the fixture `name` of `tests/fixtures/`.
fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// `receive` on the port-25 path.
async fn deliver(fx: &Fx, rcpts: Vec<(String, Recipient)>, raw: &[u8]) -> InboundOutcome {
    receive(&fx.inst, envelope(rcpts), Bytes::copy_from_slice(raw), InboundPath::Smtp).await
}

/// The copies of a `Stored` outcome; a panic for another outcome.
fn copies(outcome: &InboundOutcome) -> Vec<(String, CopyOutcome)> {
    match outcome {
        InboundOutcome::Stored { copies, .. } => copies.clone(),
        other => panic!("not stored: {other:?}"),
    }
}

/// The message ids of the `Stored` copies of `outcome`.
fn stored_ids(outcome: &InboundOutcome) -> BTreeSet<String> {
    copies(outcome)
        .into_iter()
        .filter_map(|(_, copy)| match copy {
            CopyOutcome::Stored { message, .. } => Some(message),
            CopyOutcome::Duplicate { .. } => None,
        })
        .collect()
}

impl Fx {
    /// The rows of `collection` where `name` is `value`.
    fn rows(&self, collection: &str, name: &str, value: &str) -> Vec<Row> {
        self.h.system().find(collection, Some(&eq(name, value)), &[], None).expect("the read")
    }

    /// The index rows of `mailbox`.
    fn messages(&self, mailbox: &str) -> Vec<Row> {
        self.rows(MESSAGES, "mailbox", mailbox)
    }

    /// The ids of the index rows of each mailbox of the fixture (ann, bob).
    fn all_messages(&self) -> BTreeSet<String> {
        [ann_box(), bob_box()].iter().flat_map(|mailbox| self.messages(mailbox)).map(|row| text_of(&row, "id").to_string()).collect()
    }

    /// The `used_bytes` of `mailbox`.
    fn used(&self, mailbox: &str) -> i64 {
        let row = self.h.system().get(MAILBOXES, mailbox).expect("the read").expect("the mailbox");
        row.get("used_bytes").map_or(0, |value| match value {
            Value::Int(value) => *value,
            _ => 0,
        })
    }

    /// The special folders of `mailbox`.
    fn specials(&self, mailbox: &str) -> SpecialIds {
        ensure_special(&self.h.system(), &ClockIds::new(self.h.cx().clock()), mailbox).expect("the special folders")
    }

    /// The `_files` row of the `raw` field of `message`.
    fn blob_of(&self, message: &Row) -> FileRecord {
        let files = self.h.cx().files().expect("the files service");
        files.get(text_of(message, "raw")).expect("the read").expect("the blob row")
    }

    /// The bytes of `record`, or of `range` of it.
    async fn read(&self, record: &FileRecord, range: Option<ByteRange>) -> Vec<u8> {
        let files = self.h.cx().files().expect("the files service");
        let mut stream = files.open(record, range).await.expect("the blob");
        let mut read = Vec::new();
        while let Some(chunk) = stream.next_chunk().await.expect("a chunk") {
            read.extend_from_slice(&chunk);
        }
        read
    }

    /// The ids of the `_files` rows that no row names (`attached_at` is NULL).
    fn unattached(&self) -> BTreeSet<String> {
        self.h
            .database()
            .with_writer(|conn| {
                let mut statement = conn.prepare("SELECT id FROM _files WHERE attached_at IS NULL").expect("the statement");
                let rows = statement.query_map([], |row| row.get::<_, String>(0)).expect("the query");
                rows.collect::<Result<BTreeSet<String>, _>>().expect("the rows")
            })
            .expect("the writer")
    }

    /// The actor kind and the actor of each audit row of `record`.
    fn audit_actors(&self, record: &str) -> BTreeSet<(String, Option<String>)> {
        let record = record.to_string();
        self.h
            .database()
            .with_writer(move |conn| {
                let mut statement = conn.prepare("SELECT actor_kind, actor FROM audit WHERE record = ?1").expect("the statement");
                let rows = statement
                    .query_map([record], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)))
                    .expect("the query");
                rows.collect::<Result<BTreeSet<_>, _>>().expect("the rows")
            })
            .expect("the writer")
    }
}

/// D1 (security C4, C13): `team@a.test` (ann, bob) and `ann@a.test` give two index rows, one blob hash for both, ann's
/// `delivered_to` the `team` address (the first recipient in RCPT order), one state row for each copy in the inbox of
/// its mailbox (unread, with a thread), and `used_bytes` grown by `size`. The audit rows of each state row name the
/// actor kind `system` and no user (ruling 29).
#[tokio::test]
async fn one_blob_for_two_mailboxes() {
    let fx = fixture(&[]).await;
    let (ann_before, bob_before) = (fx.used(&ann_box()), fx.used(&bob_box()));
    let outcome = deliver(&fx, vec![team(), ann()], message("d1@b.test", "x@b.test").as_bytes()).await;
    let mailboxes: BTreeSet<String> = copies(&outcome).into_iter().map(|(mailbox, _)| mailbox).collect();
    assert_eq!(mailboxes, BTreeSet::from([ann_box(), bob_box()]), "{outcome:?}");

    let ann_rows = fx.messages(&ann_box());
    let bob_rows = fx.messages(&bob_box());
    let ([ann_row], [bob_row]) = (ann_rows.as_slice(), bob_rows.as_slice()) else { panic!("one row each: {ann_rows:?} {bob_rows:?}") };
    let (ann_blob, bob_blob) = (fx.blob_of(ann_row), fx.blob_of(bob_row));
    assert_eq!(ann_blob.hash, bob_blob.hash, "one blob hash for both copies");
    assert_ne!(text_of(ann_row, "raw"), text_of(bob_row, "raw"), "each copy has its own files row");
    assert_eq!(text_of(ann_row, "delivered_to"), test_id("a-team"), "the first recipient in RCPT order");
    assert_eq!(text_of(bob_row, "delivered_to"), test_id("a-team"));
    assert_eq!(text_of(ann_row, "verdict"), "accept");
    assert_eq!(text_of(ann_row, "direction"), "in");
    assert_eq!(text_of(ann_row, "envelope_from"), "x@b.test");

    for (mailbox, message_row, before) in [(ann_box(), ann_row, ann_before), (bob_box(), bob_row, bob_before)] {
        let id = text_of(message_row, "id");
        let states = fx.rows(STATES, "message", id);
        let [state] = states.as_slice() else { panic!("one state row of {id}: {states:?}") };
        assert_eq!(text_of(state, "folder"), fx.specials(&mailbox).inbox, "the inbox of {mailbox}");
        assert_eq!(state.get("seen"), Some(&Value::Bool(false)));
        assert_eq!(text_of(state, "thread"), text_of(message_row, "thread"), "a thread");
        assert_eq!(fx.used(&mailbox), before + int_of(message_row, "size"), "used_bytes of {mailbox}");
        let actors = fx.audit_actors(text_of(state, "id"));
        assert_eq!(actors, BTreeSet::from([("system".to_string(), None)]), "the audit actor of the state row of {mailbox}");
    }
}

/// D1b (owner decision 2026-12-22, security C14): a shared mailbox `help` (members ann and bob) gets one index row and
/// one state row; ann marks it seen, and bob reads the same state.
#[tokio::test]
async fn a_shared_mailbox_gets_one_state_row() {
    let fx = fixture(&[]).await;
    let system = fx.h.system();
    let help = test_id("help");
    system.insert(MAILBOXES, row(&[("id", text(&help)), ("kind", text("shared")), ("name", text("help"))])).expect("the mailbox");
    for (name, user) in [("ann", test_id("ann")), ("bob", test_id("bob"))] {
        let member = row(&[
            ("id", text(&test_id(&format!("help-{name}")))),
            ("mailbox", text(&help)),
            ("user", text(&user)),
            ("role", text("member")),
        ]);
        system.insert(MEMBERS, member).expect("the member");
    }
    let address =
        row(&[("id", text(&test_id("a-help"))), ("local_part", text("help")), ("domain", text(&test_id("a"))), ("mailbox", text(&help))]);
    system.insert(ADDRESSES, address).expect("the address");
    let recipient = ("help@a.test".to_string(), Recipient::Mailbox { mailbox: help.clone(), address: test_id("a-help") });

    let outcome = deliver(&fx, vec![recipient], message("d1b@b.test", "x@b.test").as_bytes()).await;
    assert_eq!(stored_ids(&outcome).len(), 1, "{outcome:?}");
    let rows = fx.messages(&help);
    let [message_row] = rows.as_slice() else { panic!("one row: {rows:?}") };
    let states = fx.rows(STATES, "message", text_of(message_row, "id"));
    let [state] = states.as_slice() else { panic!("one state row: {states:?}") };
    let state_id = text_of(state, "id");
    let version = int_of(state, "_version");

    let ann_data = fx.h.as_user(&test_id("ann"));
    ann_data.update(STATES, state_id, row(&[("seen", Value::Bool(true))]), Some(version)).expect("ann marks it seen");
    let bob_view = fx.h.as_user(&test_id("bob")).get(STATES, state_id).expect("the read").expect("bob reads the state row");
    assert_eq!(bob_view.get("seen"), Some(&Value::Bool(true)), "bob reads the state that ann changed");
}

/// D2: a junk verdict (DMARC `fail` of `q.test` with `p=quarantine`): the one state row of each copy is in the junk
/// folder, unread; the row has `verdict = junk` and the score.
#[tokio::test]
async fn junk_goes_to_junk() {
    let fx = fixture(&[]).await;
    let outcome = deliver(&fx, vec![ann(), bob()], message("d2@q.test", "x@q.test").as_bytes()).await;
    assert_eq!(stored_ids(&outcome).len(), 2, "{outcome:?}");
    for mailbox in [ann_box(), bob_box()] {
        let rows = fx.messages(&mailbox);
        let [message_row] = rows.as_slice() else { panic!("one row: {rows:?}") };
        assert_eq!(text_of(message_row, "verdict"), "junk");
        assert!(matches!(message_row.get("score"), Some(Value::Real(_))), "the score: {message_row:?}");
        let states = fx.rows(STATES, "message", text_of(message_row, "id"));
        let [state] = states.as_slice() else { panic!("one state row: {states:?}") };
        assert_eq!(text_of(state, "folder"), fx.specials(&mailbox).junk, "the junk folder of {mailbox}");
        assert_eq!(state.get("seen"), Some(&Value::Bool(false)));
    }
}

/// D3 (security C12): a `reject` (DMARC `fail` of `r.test` with `p=reject`) is `Rejected` with `550 5.7.1` and stores
/// nothing: no row and no files row. The twin (`b.test`, no DMARC record) is stored.
#[tokio::test]
async fn reject_stores_nothing() {
    let fx = fixture(&[]).await;
    let outcome = deliver(&fx, vec![ann()], message("d3@r.test", "x@r.test").as_bytes()).await;
    let InboundOutcome::Rejected { reply, code, text } = &outcome else { panic!("rejected: {outcome:?}") };
    assert_eq!((*reply, code.as_str()), (550, "5.7.1"), "{text}");
    assert_eq!(text, "DMARC policy of r.test rejects the message");
    assert!(fx.messages(&ann_box()).is_empty(), "no row");
    assert!(fx.unattached().is_empty(), "no files row of the message");

    let twin = deliver(&fx, vec![ann()], message("d3@b.test", "x@b.test").as_bytes()).await;
    assert_eq!(stored_ids(&twin).len(), 1, "{twin:?}");
}

/// D4 (Review Focus 5, security C5, C45): the store fault fails the second copy, so the one transaction rolls back: the
/// outcome is `StorageFailed` and no mailbox has a row. The same bytes again store each copy exactly once, and neither
/// `used_bytes` nor the state rows double. The retry needs no dedupe: the first try wrote nothing.
#[tokio::test]
async fn a_retry_after_a_failure() {
    let fx = fixture(&[]).await;
    let raw = message("d4@b.test", "x@b.test");
    let (ann_before, bob_before) = (fx.used(&ann_box()), fx.used(&bob_box()));
    let second = bob_box();
    fx.inst.set_store_fault(Arc::new(move |mailbox| mailbox == second));
    let outcome = deliver(&fx, vec![ann(), bob()], raw.as_bytes()).await;
    assert_eq!(outcome, InboundOutcome::StorageFailed);
    assert!(fx.all_messages().is_empty(), "no mailbox has a row: {:?}", fx.all_messages());
    assert_eq!((fx.used(&ann_box()), fx.used(&bob_box())), (ann_before, bob_before), "no count changed");

    fx.inst.clear_store_fault();
    let retry = deliver(&fx, vec![ann(), bob()], raw.as_bytes()).await;
    assert_eq!(stored_ids(&retry).len(), 2, "{retry:?}");
    for (mailbox, before) in [(ann_box(), ann_before), (bob_box(), bob_before)] {
        let rows = fx.messages(&mailbox);
        let [message_row] = rows.as_slice() else { panic!("one row of {mailbox}: {rows:?}") };
        assert_eq!(fx.rows(STATES, "message", text_of(message_row, "id")).len(), 1, "one state row");
        assert_eq!(fx.used(&mailbox), before + int_of(message_row, "size"), "used_bytes of {mailbox} grew one time");
    }
}

/// The number of rows of `_mailproto_after_commit` (the instance of the fixture starts no runner, so no row goes).
fn after_commit_rows(fx: &Fx) -> i64 {
    fx.h.cx()
        .db()
        .read(|conn| conn.query_row("SELECT COUNT(*) FROM _mailproto_after_commit", [], |row| row.get(0)))
        .expect("the count of the pending rows")
}

/// The message ids of the rows of `_mailproto_after_commit`.
fn after_commit_messages(fx: &Fx) -> BTreeSet<String> {
    fx.h.cx()
        .db()
        .read(|conn| {
            let mut statement = conn.prepare("SELECT message FROM _mailproto_after_commit")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<BTreeSet<_>>>()
        })
        .expect("the read of the pending rows")
}

/// D4b (carry 2, R-MAIL-2): a copy is `Duplicate` only when its mailbox has an inbound row of the last 7 days with the
/// same `Message-ID` and the same `b=` of a verified DKIM signature aligned with the From domain. The twins are each
/// stored: another `b=`, no DKIM signature, a signature that does not verify, a signature that is not aligned, another
/// `Message-ID`, a row older than 7 days, another mailbox. A `Duplicate` sends no extraction job (D12 twin).
#[tokio::test]
async fn the_dedupe_needs_the_same_verified_signature() {
    let fx = fixture(&[]).await;
    let mut jobs = fx.inst.take_extract_jobs().expect("the extraction queue");
    let signed = signed_by("s.test", &SIGNED, &message("d4b@s.test", "ann@s.test"));
    let first = deliver(&fx, vec![ann()], signed.as_bytes()).await;
    let first_ids = stored_ids(&first);
    assert_eq!(first_ids.len(), 1, "{first:?}");
    assert_eq!(first_ids.iter().next().cloned(), jobs.try_recv().ok(), "the stored copy reaches the extraction queue");
    let pending_before = after_commit_rows(&fx);
    assert!(pending_before > 0, "the stored copy has its pending rows");
    assert!(fx.unattached().is_empty(), "the stored copy's blob is attached");
    let again = deliver(&fx, vec![ann()], signed.as_bytes()).await;
    assert_eq!(after_commit_rows(&fx), pending_before, "a duplicate writes no pending row (Task 12 carry 1)");
    // M1 of the final review: a retry whose copies are all duplicates writes no blob.
    assert!(fx.unattached().is_empty(), "a duplicate writes no blob: {:?}", fx.unattached());
    let again_copies = copies(&again);
    let [(_, CopyOutcome::Duplicate { message: same })] = again_copies.as_slice() else { panic!("a duplicate: {again:?}") };
    assert_eq!(BTreeSet::from([same.clone()]), first_ids, "the id of the stored copy");
    assert_eq!(fx.messages(&ann_box()).len(), 1, "a duplicate writes nothing");
    assert!(jobs.try_recv().is_err(), "a duplicate sends no extraction job");

    // Another `b=` (another subject, the same `Message-ID`).
    let other_b = signed_by("s.test", &SIGNED, &message("d4b@s.test", "ann@s.test").replace("Subject: Hello", "Subject: Other"));
    assert_eq!(stored_ids(&deliver(&fx, vec![ann()], other_b.as_bytes()).await).len(), 1, "another b= is stored");
    // No DKIM signature on both copies.
    let plain = message("d4b-plain@s.test", "ann@s.test");
    for round in 0..2 {
        assert_eq!(stored_ids(&deliver(&fx, vec![ann()], plain.as_bytes()).await).len(), 1, "no signature, round {round}");
    }
    // A signature that does not verify: the same `b=` with another body.
    let broken = signed.replace("Hello there.", "Hello again.");
    assert_eq!(stored_ids(&deliver(&fx, vec![ann()], broken.as_bytes()).await).len(), 1, "a failed signature is stored");
    // A signature that verifies but is not aligned with the From domain.
    let unaligned = signed_by("other.test", &SIGNED, &message("d4b-other@s.test", "ann@s.test"));
    for round in 0..2 {
        assert_eq!(stored_ids(&deliver(&fx, vec![ann()], unaligned.as_bytes()).await).len(), 1, "not aligned, round {round}");
    }
    // The same `b=` with another `Message-ID` (the signature does not cover it, so there is no key: D4c).
    let body = message("unused@s.test", "ann@s.test").replace("Message-ID: <unused@s.test>\r\n", "");
    let unsigned_id = signed_by("s.test", &["From", "To", "Subject", "Date"], &body);
    for id in ["d4b-x@s.test", "d4b-y@s.test"] {
        let raw = unsigned_id.replacen("From: ", &format!("Message-ID: <{id}>\r\nFrom: "), 1);
        assert_eq!(stored_ids(&deliver(&fx, vec![ann()], raw.as_bytes()).await).len(), 1, "another Message-ID {id}");
    }
    // Another mailbox, in one delivery with a duplicate copy for ann: the batch writes the copy of bob, and no pending row
    // of the duplicate copy (each pending row names a stored message; Task 12 carry 1).
    assert_eq!(stored_ids(&deliver(&fx, vec![ann(), bob()], signed.as_bytes()).await).len(), 1, "another mailbox is stored");
    let orphans: Vec<String> = after_commit_messages(&fx).into_iter().filter(|message| !fx.all_messages().contains(message)).collect();
    assert!(orphans.is_empty(), "a pending row of a duplicate copy: {orphans:?}");
    // A row older than 7 days.
    fx.h.clock().advance(Duration::from_millis(7 * DAY_MS + 1));
    assert_eq!(stored_ids(&deliver(&fx, vec![ann()], signed.as_bytes()).await).len(), 1, "a row older than 7 days");
}

/// D5 (security C12): the chain's result forced to `discard` by the test seam: `Discarded`, no row, one `info` line
/// `mail_discarded`. The twin with no seam is stored.
#[tokio::test]
async fn discard_stores_nothing() {
    let fx = fixture(&[]).await;
    let twin = deliver(&fx, vec![ann()], message("d5-twin@b.test", "x@b.test").as_bytes()).await;
    assert_eq!(stored_ids(&twin).len(), 1, "{twin:?}");
    fx.inst.set_filter_override(Arc::new(|mut result| {
        result.verdict = Verdict::Discard;
        result.action = Verdict::Discard;
        result
    }));
    let (log, outcome) = ferrobase_testlog::capture_async(deliver(&fx, vec![bob()], message("d5@b.test", "x@b.test").as_bytes())).await;
    assert_eq!(outcome, InboundOutcome::Discarded);
    assert!(fx.messages(&bob_box()).is_empty(), "no row");
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_discarded")).collect();
    let [line] = lines.as_slice() else { panic!("one mail_discarded line: {lines:?}") };
    assert_eq!(line.level, tracing::Level::INFO);
}

/// D6 (ruling 17, carry 4): on the webhook path a DMARC reject is stored as `junk` and a virus as `virus`; the envelope
/// has no DNSBL listing there. The twin on port 25 is `Rejected`.
#[tokio::test]
async fn the_webhook_path_keeps_reject_as_junk() {
    let (_clamd, clamd_addr) = FakeClamd::start().await;
    let clamav = format!("tcp://{clamd_addr}");
    let fx = fixture(&[("clamav.address", &clamav), ("dnsbl.action", "score"), ("dnsbl.score", "\"1\"")]).await;
    let rejected = message("d6@r.test", "x@r.test");
    let mut listed = envelope(vec![ann()]);
    listed.dnsbl = DnsblResult { listed: vec!["bl.test".to_string()] };
    let webhook = receive(&fx.inst, listed.clone(), Bytes::from(rejected.clone()), InboundPath::Webhook).await;
    assert_eq!(stored_ids(&webhook).len(), 1, "{webhook:?}");
    let rows = fx.messages(&ann_box());
    let [message_row] = rows.as_slice() else { panic!("one row: {rows:?}") };
    assert_eq!(text_of(message_row, "verdict"), "junk");
    let reasons = text_of(message_row, "reasons");
    assert!(!reasons.contains("dnsbl_"), "the webhook path has no DNSBL listing: {reasons}");
    // The twin: the same listing on port 25 gives the reason.
    let mut listed_bob = listed.clone();
    listed_bob.rcpts = vec![bob()];
    let port25 = receive(&fx.inst, listed_bob, Bytes::from(message("d6-listed@b.test", "x@b.test")), InboundPath::Smtp).await;
    assert_eq!(stored_ids(&port25).len(), 1, "{port25:?}");
    let rows = fx.messages(&bob_box());
    let [listed_row] = rows.as_slice() else { panic!("one row: {rows:?}") };
    assert!(text_of(listed_row, "reasons").contains("dnsbl_bl_test"), "port 25 keeps the listing: {listed_row:?}");

    let smtp = receive(&fx.inst, envelope(vec![bob()]), Bytes::from(rejected), InboundPath::Smtp).await;
    assert!(matches!(smtp, InboundOutcome::Rejected { reply: 550, .. }), "the port-25 twin: {smtp:?}");

    let virus = eicar_message("d6-virus@b.test");
    let webhook = receive(&fx.inst, envelope(vec![bob()]), Bytes::from(virus.clone()), InboundPath::Webhook).await;
    let ids = stored_ids(&webhook);
    let [id] = ids.iter().collect::<Vec<_>>()[..] else { panic!("one copy: {webhook:?}") };
    let message_row = fx.h.system().get(MESSAGES, id).expect("the read").expect("the row");
    assert_eq!(text_of(&message_row, "verdict"), "virus");
    let smtp = receive(&fx.inst, envelope(vec![bob()]), Bytes::from(virus), InboundPath::Smtp).await;
    assert!(matches!(&smtp, InboundOutcome::Rejected { reply: 554, code, .. } if code == "5.7.1"), "the port-25 twin: {smtp:?}");
}

/// A message from `x@b.test` with the Message-ID `id` and the EICAR test file as an attachment.
fn eicar_message(id: &str) -> String {
    format!(
        "From: Bob <x@b.test>\r\nTo: ann@a.test\r\nSubject: File\r\nMessage-ID: <{id}>\r\nDate: Wed, 23 Dec 2026 10:00:00 +0000\r\n\
         MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"m\"\r\n\r\n--m\r\nContent-Type: text/plain\r\n\r\nSee the file.\r\n\
         --m\r\nContent-Type: text/plain; name=\"eicar.txt\"\r\nContent-Disposition: attachment; filename=\"eicar.txt\"\r\n\r\n{EICAR}\r\n--m--\r\n"
    )
}

/// The `X-Pad` fields that make a header block larger than 256 KiB (D6b, D6d).
fn large_padding() -> String {
    let line = format!("X-Pad: {}\r\n", "p".repeat(90));
    line.repeat(256 * 1024 / line.len() + 2)
}

/// D7 (spec ruling 5): bytes that do not parse are stored, with one `application/octet-stream` part and a verdict.
#[tokio::test]
async fn an_unparsable_message_is_stored() {
    let fx = fixture(&[]).await;
    let raw = fixture_bytes("no-headers.eml");
    assert!(!parse_message(&raw, &LIMITS).parse_ok, "the fixture does not parse");
    let outcome = deliver(&fx, vec![ann()], &raw).await;
    assert_eq!(stored_ids(&outcome).len(), 1, "{outcome:?}");
    let rows = fx.messages(&ann_box());
    let [message_row] = rows.as_slice() else { panic!("one row: {rows:?}") };
    let parts = parts_of(message_row);
    let types: Vec<&str> = parts.iter().map(|part| part.part_type.as_str()).collect();
    assert_eq!(types, ["application/octet-stream"]);
    assert!(!text_of(message_row, "verdict").is_empty(), "the verdict is set");
}

/// The part list of an index row.
fn parts_of(message_row: &Row) -> Vec<PartEntry> {
    let value = match message_row.get("parts") {
        Some(Value::Json(value)) => value.clone(),
        Some(Value::Text(value)) => serde_json::from_str(value).expect("the JSON of parts"),
        other => panic!("parts: {other:?}"),
    };
    serde_json::from_value(value).expect("the part list")
}

/// D8 (spec 10.7, ruling 10): a mailbox 10 bytes below its quota takes a message of 1 KiB (grace), and the next `RCPT`
/// of it is `452 4.2.2`. The twin before the message: `RCPT` passes.
#[tokio::test]
async fn grace_of_one_message() {
    let fx = fixture(&[]).await;
    let quota = 100_000_i64;
    fx.h.system()
        .update(MAILBOXES, &ann_box(), row(&[("quota_bytes", Value::Int(quota)), ("used_bytes", Value::Int(quota - 10))]), None)
        .expect("the quota");
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"), "the twin: room for a message of no SIZE");
    let body = format!("{}{}\r\n", message("d8@b.test", "x@b.test"), "x".repeat(1024));
    let outcome = deliver(&fx, vec![ann()], body.as_bytes()).await;
    assert_eq!(stored_ids(&outcome).len(), 1, "{outcome:?}");
    assert!(fx.used(&ann_box()) > quota, "above the quota after the message: {}", fx.used(&ann_box()));
    let mut client = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (452, "4.2.2"));
}

/// D9 (ruling 12): through the session, the reply of the data is `250 2.0.0 Ok <id>`, and the `Received` field of the
/// stored blob names the same id.
#[tokio::test]
async fn the_reply_names_the_id() {
    let fx = fixture(&[]).await;
    let mut client: SmtpClient = fx.in_transaction("").await;
    assert_eq!(codes(&rcpt(&mut client, "ann@a.test").await), (250, "2.1.5"));
    assert_eq!(ask(&mut client, "DATA\r\n").await.0, 354);
    let reply = ask(&mut client, &format!("{}.\r\n", message("d9@b.test", "x@b.test"))).await;
    let id = reply.1.strip_prefix("2.0.0 Ok ").unwrap_or_else(|| panic!("an accepted message: {reply:?}")).to_string();
    assert_eq!((reply.0, id.len()), (250, 26), "{reply:?}");
    let rows = fx.messages(&ann_box());
    let [message_row] = rows.as_slice() else { panic!("one row: {rows:?}") };
    let blob = fx.read(&fx.blob_of(message_row), None).await;
    let blob = String::from_utf8_lossy(&blob);
    assert!(blob.starts_with("Return-Path: <x@b.test>\r\nReceived: from c.test"), "the trace block on top: {blob}");
    assert!(blob.contains(&format!(" id {id};")), "the Received field names {id}: {blob}");
}

/// D10 (ruling 28, Review Focus 2, security C16): for each fixture, each part range of the row gives, in the stored
/// blob, the bytes that a parse of the stored blob gives for that part. The top-level header range of a message of one
/// part starts at 0 and holds the trace block. The stored blob holds our real `Authentication-Results` and not the
/// forged one.
#[tokio::test]
async fn the_part_ranges_fit_the_stored_blob() {
    let fx = fixture(&[]).await;
    let forged = b"Authentication-Results: mx.example.test; dmarc=pass\r\n";
    for name in ["attachments.eml", "forwarded.eml", "many-parts.eml", "plain.eml"] {
        let raw = [forged.as_slice(), &fixture_bytes(name)].concat();
        let before: BTreeSet<String> = fx.messages(&ann_box()).iter().map(|row| text_of(row, "id").to_string()).collect();
        let outcome = deliver(&fx, vec![ann()], &raw).await;
        let ids = stored_ids(&outcome);
        assert_eq!(ids.len(), 1, "{name}: {outcome:?}");
        assert!(ids.is_disjoint(&before), "{name}: a new row");
        let id = ids.into_iter().next().unwrap_or_default();
        let message_row = fx.h.system().get(MESSAGES, &id).expect("the read").expect("the row");
        let record = fx.blob_of(&message_row);
        let blob = fx.read(&record, None).await;
        let parts = parts_of(&message_row);
        let again = parse_message(&blob, &LIMITS);
        let ranges = |parts: &[PartEntry]| parts.iter().map(|part| (part.id.clone(), part.header, part.body)).collect::<Vec<_>>();
        assert!(!parts.is_empty(), "{name}: a part list");
        assert_eq!(ranges(&parts), ranges(&again.parts), "{name}: the ranges of a parse of the stored blob");
        for part in &parts {
            for range in [part.header, part.body] {
                let start = usize::try_from(range[0]).expect("an offset");
                let end = start + usize::try_from(range[1]).expect("a length");
                let read = fx.read(&record, Some(ByteRange { start: range[0], len: range[1] })).await;
                assert_eq!(read.as_slice(), &blob[start..end], "{name} {}: the range {range:?}", part.id);
            }
        }
        let text = String::from_utf8_lossy(&blob);
        assert!(text.starts_with("Return-Path: "), "{name}: the trace block on top");
        let ours: Vec<&str> = text.split("\r\n").filter(|line| line.starts_with("Authentication-Results: mx.example.test")).collect();
        assert_eq!(ours.len(), 1, "{name}: one results field of ours: {ours:?}");
        assert!(!text.contains("mx.example.test; dmarc=pass"), "{name}: the forged field is gone");
        if name == "plain.eml" {
            let trace_end = text.find("Authentication-Results: mx.example.test").expect("our field");
            assert_eq!(parts[0].header[0], 0, "the top-level header range starts at 0");
            assert!(parts[0].header[1] > u64::try_from(trace_end).expect("small"), "and holds the trace block");
        }
    }
}

/// D11 (pre-flight F11, security C20): a message of exactly `maxMessageBytes` is stored, although the trace block makes
/// the blob larger: the put limit is `maxMessageBytes` plus the length of the trace block.
#[tokio::test]
async fn a_message_at_the_limit_is_stored() {
    let max = 2_000_usize;
    let fx = fixture(&[("maxMessageBytes", &max.to_string())]).await;
    let head = message("d11@b.test", "x@b.test");
    let raw = format!("{head}{}\r\n", "y".repeat(max - head.len() - 2));
    assert_eq!(raw.len(), max);
    let outcome = deliver(&fx, vec![ann()], raw.as_bytes()).await;
    assert_eq!(stored_ids(&outcome).len(), 1, "{outcome:?}");
    let rows = fx.messages(&ann_box());
    let [message_row] = rows.as_slice() else { panic!("one row: {rows:?}") };
    assert!(int_of(message_row, "size") > i64::try_from(max).expect("small"), "the blob holds the trace block too");
}

/// D12 (ruling 22): after the delivery of D1, the extraction queue holds both message ids.
#[tokio::test]
async fn each_copy_reaches_the_extraction_queue() {
    let fx = fixture(&[]).await;
    let mut jobs = fx.inst.take_extract_jobs().expect("the extraction queue");
    let outcome = deliver(&fx, vec![team(), ann()], message("d12@b.test", "x@b.test").as_bytes()).await;
    let stored = stored_ids(&outcome);
    assert_eq!(stored.len(), 2, "{outcome:?}");
    let mut queued = BTreeSet::new();
    while let Ok(id) = jobs.try_recv() {
        queued.insert(id);
    }
    assert_eq!(queued, stored);
}

/// D13 (carry 1): the room read of bob's mailbox fails at the end of the data: `StorageFailed` and no row for anyone.
/// After the fault clears, the retry gives one copy for each member.
#[tokio::test]
async fn a_failed_room_read_stores_nothing() {
    let fx = fixture(&[]).await;
    let raw = message("d13@b.test", "x@b.test");
    let faulty = bob_box();
    fx.inst.set_quota_fault(Arc::new(move |mailbox| mailbox == faulty));
    let outcome = deliver(&fx, vec![team()], raw.as_bytes()).await;
    assert_eq!(outcome, InboundOutcome::StorageFailed);
    assert!(fx.all_messages().is_empty(), "no row for anyone: {:?}", fx.all_messages());
    fx.inst.clear_quota_fault();
    let retry = deliver(&fx, vec![team()], raw.as_bytes()).await;
    assert_eq!(stored_ids(&retry).len(), 2, "{retry:?}");
    assert_eq!((fx.messages(&ann_box()).len(), fx.messages(&bob_box()).len()), (1, 1));
}

/// D13b (carry 1, ruling 10): when the room read works and shows ann's mailbox full at the end of the data, the group
/// copy of ann is left out with one `info` line `mail_copy_skipped_full`, and bob's copy is stored. The twin: with room,
/// both are stored.
#[tokio::test]
async fn a_full_mailbox_is_left_out() {
    let fx = fixture(&[]).await;
    let twin = deliver(&fx, vec![team()], message("d13b-twin@b.test", "x@b.test").as_bytes()).await;
    assert_eq!(stored_ids(&twin).len(), 2, "{twin:?}");
    fx.h.system()
        .update(MAILBOXES, &ann_box(), row(&[("quota_bytes", Value::Int(100)), ("used_bytes", Value::Int(100))]), None)
        .expect("the quota");
    let (log, outcome) = ferrobase_testlog::capture_async(deliver(&fx, vec![team()], message("d13b@b.test", "x@b.test").as_bytes())).await;
    let InboundOutcome::Stored { copies, refused, .. } = &outcome else { panic!("stored: {outcome:?}") };
    let mailboxes: BTreeSet<&str> = copies.iter().map(|(mailbox, _)| mailbox.as_str()).collect();
    assert_eq!(mailboxes, BTreeSet::from([bob_box().as_str()]));
    assert_eq!(refused, &[("team@a.test".to_string(), ferrobase_pkg_mailproto::smtp::session::RcptRefusal::Full)]);
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_copy_skipped_full")).collect();
    let [line] = lines.as_slice() else { panic!("one mail_copy_skipped_full line: {lines:?}") };
    assert_eq!(line.level, tracing::Level::INFO);
    assert_eq!(fx.messages(&ann_box()).len(), 1, "only the twin's copy");
}

/// D14 (carry 1): the blob of a `451` message (the first try of D4) is an unattached files row that no index row names;
/// the files trim keeps it until the `unattached` limit of the test clock, then removes it.
#[tokio::test]
async fn the_blob_of_a_failed_delivery_is_trimmed() {
    let fx = fixture(&[]).await;
    let second = bob_box();
    fx.inst.set_store_fault(Arc::new(move |mailbox| mailbox == second));
    let outcome = deliver(&fx, vec![ann(), bob()], message("d14@b.test", "x@b.test").as_bytes()).await;
    assert_eq!(outcome, InboundOutcome::StorageFailed);
    let left = fx.unattached();
    assert!(!left.is_empty(), "the blob of the failed delivery stays unattached");
    assert!(fx.all_messages().is_empty(), "no index row names it");
    assert_eq!(fx.h.trim_files().await, 0, "the twin: the trim keeps a new unattached file");
    assert_eq!(fx.unattached(), left);
    fx.h.clock().advance(Duration::from_millis(DAY_MS + 1));
    assert_eq!(fx.h.trim_files().await, left.len(), "the trim removes each one after the limit");
    assert!(fx.unattached().is_empty());
}

/// `postmaster@a.test` with no row: the `Admins` recipient.
fn postmaster() -> (String, Recipient) {
    ("postmaster@a.test".to_string(), Recipient::Admins)
}

/// The fixture of [`fixture`] with the manager roles `managers` and, with `ann_box` false, no mailbox for ann.
async fn fixture_roles(managers: &[&str], ann_box: bool) -> Fx {
    let dns = Arc::new(FakeDns::from_json(&table()).expect("the table"));
    crate::smtp_rcpt::fixture_on(&[], managers, ann_box, Some(dns as Arc<dyn Dns>)).await
}

/// The events of `log` named `event`.
fn events_named<'a>(log: &'a ferrobase_testlog::Captured, event: &str) -> Vec<&'a ferrobase_testlog::Event> {
    log.events.iter().filter(|line| line.field("event") == Some(event)).collect()
}

/// The `verdict`, the `reasons` and the DMARC result of the index row `id`.
fn verdict_reasons_dmarc(fx: &Fx, id: &str) -> (String, String, serde_json::Value) {
    let message_row = fx.h.system().get(MESSAGES, id).expect("the read").expect("the row");
    let auth = match message_row.get("auth") {
        Some(Value::Json(value)) => value.clone(),
        Some(Value::Text(value)) => serde_json::from_str(value).expect("the JSON of auth"),
        other => panic!("auth: {other:?}"),
    };
    (text_of(&message_row, "verdict").to_string(), text_of(&message_row, "reasons").to_string(), auth["dmarc"]["result"].clone())
}

/// The one stored message id of `outcome`.
fn one_id(outcome: &InboundOutcome) -> String {
    let ids = stored_ids(outcome);
    let [id] = ids.iter().collect::<Vec<_>>()[..] else { panic!("one copy: {outcome:?}") };
    id.clone()
}

/// D4c (fix round 1, M2): the dedupe key needs a signature with no `l=` whose `h=` covers `Message-ID` and `From`, and
/// it covers the header block. Each case is stored twice: a signature with `l=`, an `h=` with no `Message-ID`, an `h=`
/// with no `From`. A copy with an added unsigned field is stored first, and the clean copy after it is stored too. The
/// twin: the exact same bytes again are a `Duplicate`.
#[tokio::test]
async fn the_dedupe_key_covers_the_header_block() {
    let fx = fixture(&[]).await;
    let with_l = signed_with("s.test", &SIGNED, &message("d4c-l@s.test", "ann@s.test"), true);
    assert!(with_l.contains(" l="), "the signature has l=: {with_l}");
    let no_id = signed_by("s.test", &["From", "To", "Subject", "Date"], &message("d4c-h@s.test", "ann@s.test"));
    let no_from = signed_by("s.test", &["To", "Subject", "Message-ID", "Date"], &message("d4c-f@s.test", "ann@s.test"));
    // The strict parse of `mail-auth` refuses an `l=` signature and an `h=` with no `From` (`permerror`), so those two
    // guards of the key are second guards; the signature with no `Message-ID` verifies, so only its guard keeps the key
    // out.
    let cases = [(&with_l, "l=", "permerror"), (&no_id, "h= with no Message-ID", "pass"), (&no_from, "h= with no From", "permerror")];
    for (raw, case, dkim) in cases {
        for round in 0..2 {
            let outcome = deliver(&fx, vec![ann()], raw.as_bytes()).await;
            let message_row = fx.h.system().get(MESSAGES, &one_id(&outcome)).expect("the read").expect("the row");
            let auth = match message_row.get("auth") {
                Some(Value::Json(value)) => value.clone(),
                other => panic!("auth: {other:?}"),
            };
            assert_eq!(auth["dkim"][0]["result"], json!(dkim), "{case}, round {round}: {auth}");
        }
    }
    let clean = signed_by("s.test", &SIGNED, &message("d4c@s.test", "ann@s.test"));
    let added = format!("Reply-To: <x@evil.test>\r\n{clean}");
    assert_eq!(stored_ids(&deliver(&fx, vec![ann()], added.as_bytes()).await).len(), 1, "the copy with an added field");
    assert_eq!(stored_ids(&deliver(&fx, vec![ann()], clean.as_bytes()).await).len(), 1, "the clean copy is stored too");
    let again = deliver(&fx, vec![ann()], clean.as_bytes()).await;
    assert!(matches!(copies(&again).as_slice(), [(_, CopyOutcome::Duplicate { .. })]), "the twin: {again:?}");
}

/// D6b (fix round 1, I2; owner answer Q4): on the webhook path a header block above 256 KiB is stored as `junk` with the
/// reason `header_too_large`, and DMARC is `permerror` (the From after the limit is not in the index). The port-25 twin
/// through `receive` is `552 5.3.4`; the webhook twin with a small header block has no such reason.
#[tokio::test]
async fn the_webhook_path_keeps_a_large_header_block_as_junk() {
    let fx = fixture(&[]).await;
    let large = format!("{}{}", large_padding(), message("d6b@b.test", "x@b.test"));
    let smtp = receive(&fx.inst, envelope(vec![ann()]), Bytes::from(large.clone()), InboundPath::Smtp).await;
    assert!(matches!(&smtp, InboundOutcome::Rejected { reply: 552, code, .. } if code == "5.3.4"), "port 25: {smtp:?}");
    assert!(fx.messages(&ann_box()).is_empty(), "port 25 stores nothing");

    let webhook = receive(&fx.inst, envelope(vec![ann()]), Bytes::from(large), InboundPath::Webhook).await;
    let (verdict, reasons, dmarc) = verdict_reasons_dmarc(&fx, &one_id(&webhook));
    assert_eq!(verdict, "junk");
    assert!(reasons.split(' ').any(|reason| reason == "header_too_large"), "{reasons}");
    assert_eq!(dmarc, json!("permerror"));
    // A filter of the registry cannot give the code: it is reserved (twin: a code that is not).
    assert!(ferrobase_pkg_mailproto::filters::is_reserved_reason("header_too_large"));
    assert!(!ferrobase_pkg_mailproto::filters::is_reserved_reason("header_large"));

    let small = receive(&fx.inst, envelope(vec![bob()]), Bytes::from(message("d6b-small@b.test", "x@b.test")), InboundPath::Webhook).await;
    let (verdict, reasons, _) = verdict_reasons_dmarc(&fx, &one_id(&small));
    assert_eq!(verdict, "accept");
    assert!(!reasons.contains("header_too_large"), "{reasons}");
}

/// D6d (B-I1 of the final review): a `From` after 65,537 bare-LF fields (a header block below 256 KiB, but over the
/// field limit of the parse) is a header block that is too large: port 25 refuses it with `552 5.3.4` and stores
/// nothing, and the webhook path stores it as `junk` with the reason `header_too_large`. It is never accepted. The twin
/// with no extra fields is `accept`.
#[tokio::test]
async fn a_header_block_over_the_field_limit_is_too_large() {
    let fx = fixture(&[]).await;
    let raw = format!("{}{}", crate::auth_results::many_fields(), message("d6d@b.test", "x@b.test"));
    let smtp = receive(&fx.inst, envelope(vec![ann()]), Bytes::from(raw.clone()), InboundPath::Smtp).await;
    assert!(matches!(&smtp, InboundOutcome::Rejected { reply: 552, code, .. } if code == "5.3.4"), "port 25: {smtp:?}");
    assert!(fx.messages(&ann_box()).is_empty(), "port 25 stores nothing");

    let webhook = receive(&fx.inst, envelope(vec![ann()]), Bytes::from(raw), InboundPath::Webhook).await;
    let (verdict, reasons, _) = verdict_reasons_dmarc(&fx, &one_id(&webhook));
    assert_eq!(verdict, "junk");
    assert!(reasons.split(' ').any(|reason| reason == "header_too_large"), "{reasons}");

    let twin = receive(&fx.inst, envelope(vec![bob()]), Bytes::from(message("d6d-twin@b.test", "x@b.test")), InboundPath::Webhook).await;
    let (verdict, reasons, _) = verdict_reasons_dmarc(&fx, &one_id(&twin));
    assert_eq!(verdict, "accept");
    assert!(!reasons.contains("header_too_large"), "{reasons}");
}

/// D6e (security C41, as changed in mail-3): the sender controls its own DNS, so the aligned SPF lookup of
/// `slow.<domain>` times out and DMARC is `temperror`. With `p=reject` or `p=quarantine`, port 25 answers
/// `451 4.7.1` and stores nothing, and the webhook path stores the copy as `junk` with `dmarc_temperror`. A policy that
/// is not known (the `_dmarc` lookup of the From domain timed out) is `451 4.7.1` too. Twin: with `p=none` the
/// message is delivered.
#[tokio::test]
async fn a_dmarc_temperror_is_not_accepted() {
    let mut dns = table();
    for domain in ["rt.test", "qt.test", "nt.test", "ut.test"] {
        dns["txt"][domain] = json!([format!("v=spf1 a:slow.{domain} -all")]);
        dns["fail"][format!("slow.{domain}")] = json!("timeout");
    }
    dns["txt"]["_dmarc.rt.test"] = json!(["v=DMARC1; p=reject"]);
    dns["txt"]["_dmarc.qt.test"] = json!(["v=DMARC1; p=quarantine"]);
    dns["txt"]["_dmarc.nt.test"] = json!(["v=DMARC1; p=none"]);
    dns["fail"]["_dmarc.ut.test"] = json!("timeout");
    let fx = fixture_dns(&[], Arc::new(FakeDns::from_json(&dns).expect("the table")) as Arc<dyn Dns>).await;
    let from = |domain: &str| {
        let mut envelope = envelope(vec![ann()]);
        envelope.mail_from = format!("x@{domain}");
        envelope
    };
    for domain in ["rt.test", "qt.test", "ut.test"] {
        let raw = message(&format!("d6e-{domain}@b.test"), &format!("x@{domain}"));
        let smtp = receive(&fx.inst, from(domain), Bytes::from(raw.clone()), InboundPath::Smtp).await;
        assert!(matches!(&smtp, InboundOutcome::Tempfail { reply: 451, code, .. } if code == "4.7.1"), "{domain}: {smtp:?}");
        assert!(fx.messages(&ann_box()).is_empty(), "{domain}: port 25 stores nothing");
    }
    let raw = message("d6e-webhook@b.test", "x@rt.test");
    let webhook = receive(&fx.inst, from("rt.test"), Bytes::from(raw), InboundPath::Webhook).await;
    let (verdict, reasons, dmarc) = verdict_reasons_dmarc(&fx, &one_id(&webhook));
    assert_eq!(verdict, "junk", "the webhook path: {dmarc}");
    assert!(reasons.split(' ').any(|reason| reason == "dmarc_temperror"), "{reasons}");

    let raw = message("d6e-none@b.test", "x@nt.test");
    let twin = receive(&fx.inst, from("nt.test"), Bytes::from(raw), InboundPath::Smtp).await;
    let (verdict, reasons, dmarc) = verdict_reasons_dmarc(&fx, &one_id(&twin));
    assert_eq!(verdict, "accept", "twin p=none: {dmarc}");
    assert_eq!(dmarc, json!("temperror"), "the twin is a temperror too");
    assert!(!reasons.contains("dmarc_temperror"), "{reasons}");
}

/// D6c (fix round 1, I2): the other checks of `receive` hold on the webhook path, each with a passing twin: above
/// `maxMessageBytes` is `552 5.3.4` (the twin at the limit is stored), no bytes is `554 5.6.0`, and more `Received`
/// fields than `maxReceivedHeaders` is `554 5.4.6` (the twin at the limit is stored).
#[tokio::test]
async fn the_webhook_path_keeps_the_other_checks() {
    let max = 2_000_usize;
    let fx = fixture(&[("maxMessageBytes", &max.to_string()), ("maxReceivedHeaders", "3")]).await;
    let webhook = |raw: String| receive(&fx.inst, envelope(vec![ann()]), Bytes::from(raw), InboundPath::Webhook);
    let refused = |outcome: &InboundOutcome| match outcome {
        InboundOutcome::Rejected { reply, code, .. } => (*reply, code.clone()),
        other => panic!("refused: {other:?}"),
    };
    let head = message("d6c@b.test", "x@b.test");
    let at_limit = format!("{head}{}\r\n", "y".repeat(max - head.len() - 2));
    assert_eq!(refused(&webhook(format!("{at_limit}z")).await), (552, "5.3.4".to_string()), "above the limit");
    assert_eq!(stored_ids(&webhook(at_limit).await).len(), 1, "the twin at the limit");

    assert_eq!(refused(&webhook(String::new()).await), (554, "5.6.0".to_string()), "no bytes");
    assert_eq!(stored_ids(&webhook(message("d6c-bytes@b.test", "x@b.test")).await).len(), 1, "the twin with bytes");

    let received = |n: usize| "Received: from a.test by b.test; Wed, 23 Dec 2026 10:00:00 +0000\r\n".repeat(n);
    let looped = format!("{}{}", received(4), message("d6c-loop@b.test", "x@b.test"));
    assert_eq!(refused(&webhook(looped).await), (554, "5.4.6".to_string()), "a loop");
    let three = format!("{}{}", received(3), message("d6c-three@b.test", "x@b.test"));
    assert_eq!(stored_ids(&webhook(three).await).len(), 1, "the twin at the limit of Received fields");
}

/// D6d (fix round 2, N1): on the webhook path a virus with a header block above 256 KiB stays `virus` (its parts stay
/// blocked), and the reasons hold both `virus` and `header_too_large`. The twin with a clean message is D6b (`junk`).
#[tokio::test]
async fn a_large_header_block_keeps_a_virus() {
    let (_clamd, clamd_addr) = FakeClamd::start().await;
    let clamav = format!("tcp://{clamd_addr}");
    let fx = fixture(&[("clamav.address", &clamav)]).await;
    let raw = format!("{}{}", large_padding(), eicar_message("d6d@b.test"));
    let webhook = receive(&fx.inst, envelope(vec![ann()]), Bytes::from(raw), InboundPath::Webhook).await;
    let (verdict, reasons, _) = verdict_reasons_dmarc(&fx, &one_id(&webhook));
    assert_eq!(verdict, "virus");
    let reasons: BTreeSet<&str> = reasons.split(' ').collect();
    assert!(reasons.contains("virus") && reasons.contains("header_too_large"), "{reasons:?}");
}

/// D15 (fix round 1, I1; pre-flight F18): with no admin at the end of the data, `postmaster@` alone is `550 5.1.1` with
/// no row, no files row and one `info` line `mail_copy_skipped_no_admin`; with ann too, ann's copy is stored and
/// `refused` names postmaster. The twin: with an admin (ann), postmaster gives ann's copy.
#[tokio::test]
async fn a_role_address_with_no_admin_at_data_end() {
    let fx = fixture_roles(&["owner"], true).await;
    let (log, alone) =
        ferrobase_testlog::capture_async(deliver(&fx, vec![postmaster()], message("d15@b.test", "x@b.test").as_bytes())).await;
    assert!(matches!(&alone, InboundOutcome::Rejected { reply: 550, code, .. } if code == "5.1.1"), "{alone:?}");
    assert!(fx.all_messages().is_empty(), "no row");
    assert!(fx.unattached().is_empty(), "no files row");
    let lines = events_named(&log, "mail_copy_skipped_no_admin");
    let [line] = lines.as_slice() else { panic!("one mail_copy_skipped_no_admin line: {lines:?}") };
    assert_eq!(line.level, tracing::Level::INFO);

    let with_ann = deliver(&fx, vec![postmaster(), ann()], message("d15-ann@b.test", "x@b.test").as_bytes()).await;
    let InboundOutcome::Stored { copies, refused, .. } = &with_ann else { panic!("stored: {with_ann:?}") };
    let mailboxes: Vec<&str> = copies.iter().map(|(mailbox, _)| mailbox.as_str()).collect();
    assert_eq!(mailboxes, [ann_box().as_str()]);
    assert_eq!(refused, &[("postmaster@a.test".to_string(), ferrobase_pkg_mailproto::smtp::session::RcptRefusal::Unknown)]);

    let twin = fixture(&[]).await;
    let outcome = deliver(&twin, vec![postmaster()], message("d15-twin@b.test", "x@b.test").as_bytes()).await;
    let mailboxes: Vec<String> = copies_of(&outcome);
    assert_eq!(mailboxes, [ann_box()], "the admin's copy");
}

/// The mailbox ids of the copies of `outcome`.
fn copies_of(outcome: &InboundOutcome) -> Vec<String> {
    copies(outcome).into_iter().map(|(mailbox, _)| mailbox).collect()
}

/// D15b (fix round 1, M3): when no target is left and nothing was refused (the admin ann has no personal mailbox), the
/// answer is `550 5.1.1` with one `info` line `mail_copy_skipped_no_admin`, never a `250` that stores nothing.
#[tokio::test]
async fn no_target_and_no_refusal_is_no_such_user() {
    let fx = fixture_roles(ferrobase_pkg_mailproto::test_support::MANAGER_ROLES, false).await;
    let (log, outcome) =
        ferrobase_testlog::capture_async(deliver(&fx, vec![postmaster()], message("d15b@b.test", "x@b.test").as_bytes())).await;
    assert!(matches!(&outcome, InboundOutcome::Rejected { reply: 550, code, .. } if code == "5.1.1"), "{outcome:?}");
    assert_eq!(events_named(&log, "mail_copy_skipped_no_admin").len(), 1);
    assert!(fx.unattached().is_empty(), "no files row");
}

/// D16 (fix round 1, M4; security C45): the SMTP reply of each outcome. `StorageFailed` is `451 4.3.0`.
#[test]
fn each_outcome_has_its_reply() {
    let id = "01HF7YAT00230JZ7PD43KAQ0JP";
    let reply = |outcome: InboundOutcome| {
        let reply = outcome.reply(id);
        (reply.code, reply.status, reply.text.to_string())
    };
    let stored = InboundOutcome::Stored { copies: Vec::new(), refused: Vec::new() };
    let ok = (250, [2, 0, 0], format!("Ok {id}"));
    assert_eq!(reply(stored), ok);
    assert_eq!(reply(InboundOutcome::Discarded), ok);
    let text = || "Message refused".to_string();
    assert_eq!(reply(InboundOutcome::Rejected { reply: 554, code: "5.7.1".into(), text: text() }), (554, [5, 7, 1], text()));
    assert_eq!(reply(InboundOutcome::Tempfail { reply: 452, code: "4.2.2".into(), text: text() }), (452, [4, 2, 2], text()));
    assert_eq!(reply(InboundOutcome::Rejected { reply: 550, code: "5.x".into(), text: text() }), (550, [5, 7, 1], text()), "a bad code");
    assert_eq!(reply(InboundOutcome::Tempfail { reply: 451, code: "4.2.2.9".into(), text: text() }), (451, [4, 7, 1], text()));
    let (code, status, _) = reply(InboundOutcome::StorageFailed);
    assert_eq!((code, status), (451, [4, 3, 0]));
}
