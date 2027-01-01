//! One copy: blob, index, thread, states and quota, with private rows in its transaction (plan mail-2, Task 7; spec 10.1,
//! 10.7, 15.2, 15.4, 17; rulings 13, 14, 15, 31, 39 and 40).
//!
//! Each test starts a `MailHarness` with the users `ann` and `bob` (members) and a personal mailbox for each with its
//! owner's `owner` row. The messages are the fixtures of Task 5, or small messages that a test builds.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each "refused" case has a twin that passes.
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};

use bytes::Bytes;
use ferrobase_data::files::{FileRecord, PutError};
use ferrobase_data::{Expr, Row, Scalar, Value, test_id};
use ferrobase_packages::package_data::{DataError, PackageData, PackageFiles};
use ferrobase_pkg_mailproto::MailSettings;
use ferrobase_pkg_mailproto::folders::{SpecialIds, ensure_special};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::store::blob::{RawError, RawSource, put_message, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{
    CopyMeta, CopyOutcome, CopyTarget, MAX_REASON_CHARS, MAX_REASONS, MAX_RETRIES, QuotaMode, StateTarget, Store, StoreError,
    delete_message, delete_message_with_hook, store_copy, store_copy_with_hook,
};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, ParsedMessage, PartEntry, parse_message};
use ferrobase_pkg_mailproto::store::pending::{KIND_DELIVERED, PrivateWrite, row as pending_row};
use ferrobase_pkg_mailproto::store::sent::recent_sent_copy;
use ferrobase_pkg_mailproto::store::states::{MAX_KEYWORDS, set_keywords};
use ferrobase_pkg_mailproto::store::trace::strip_own_auth_results;
use ferrobase_pkg_mailproto::test_support::MailHarness;

const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const THREADS: &str = "mailproto/threads";
const MESSAGES: &str = "mailproto/messages";
const STATES: &str = "mailproto/states";
const THREAD_STATES: &str = "mailproto/thread_states";

/// The limits of production (`maxIndexedParts` 256, `maxMessageBytes` 25 MiB) and 1 MiB of body text.
const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

/// The most bytes of a raw blob in these tests.
const LIMIT: u64 = 26_214_400;

/// The time of the first copy of each test.
const T0: i64 = 1_800_000_000_000;

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 86_400_000;

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn eq(name: &str, value: &str) -> Expr {
    Expr::Eq(Box::new(Expr::Field(name.into())), Box::new(Expr::Value(Scalar::Text(value.into()))))
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// A small message. `reply` is the `In-Reply-To` id; `refs` the ids of `References`, oldest first.
fn message(id: &str, subject: &str, reply: Option<&str>, refs: &[&str], body: &str) -> Vec<u8> {
    message_with(id, subject, reply, refs, "Ann <ann@example.test>", body)
}

/// A small message from `from` (the text of its `From` header). `reply` is the `In-Reply-To` id.
fn message_from(id: &str, subject: &str, reply: Option<&str>, from: &str, body: &str) -> Vec<u8> {
    message_with(id, subject, reply, &[], from, body)
}

fn message_with(id: &str, subject: &str, reply: Option<&str>, refs: &[&str], from: &str, body: &str) -> Vec<u8> {
    let mut text = format!("Message-ID: <{id}>\r\nDate: Tue, 15 Dec 2026 10:00:00 +0000\r\nFrom: {from}\r\n");
    text.push_str("To: bob@example.test\r\n");
    text.push_str(&format!("Subject: {subject}\r\n"));
    if let Some(reply) = reply {
        text.push_str(&format!("In-Reply-To: <{reply}>\r\n"));
    }
    if !refs.is_empty() {
        let refs: Vec<String> = refs.iter().map(|id| format!("<{id}>")).collect();
        text.push_str(&format!("References: {}\r\n", refs.join(" ")));
    }
    text.push_str(&format!("\r\n{body}\r\n"));
    text.into_bytes()
}

fn int_of(row: &Row, name: &str) -> i64 {
    match row.get(name) {
        Some(Value::Int(value)) => *value,
        other => panic!("{name} is an integer: {other:?}"),
    }
}

fn text_of<'a>(row: &'a Row, name: &str) -> &'a str {
    match row.get(name) {
        Some(Value::Text(value)) => value,
        other => panic!("{name} is a text: {other:?}"),
    }
}

/// The JSON of the `senders` field of a thread row (a read row holds the stored text of a json field).
fn senders_of(row: &Row) -> serde_json::Value {
    serde_json::to_value(row.get("senders")).expect("the JSON of the senders")
}

/// The addresses of the `senders` field of a thread row, in order.
fn sender_addresses(row: &Row) -> Vec<String> {
    let senders = senders_of(row);
    let list = senders.as_array().unwrap_or_else(|| panic!("senders is an array: {senders}"));
    list.iter().map(|entry| entry["address"].as_str().expect("an address").to_string()).collect()
}

fn size_i64(blob: &FileRecord) -> i64 {
    i64::try_from(blob.size).expect("a small blob")
}

struct Fx {
    h: MailHarness,
    settings: MailSettings,
    files: PackageFiles,
    ids: ClockIds,
    ann: String,
    bob: String,
    ann_box: String,
    bob_box: String,
}

impl Fx {
    fn system(&self) -> PackageData {
        self.h.system()
    }

    fn insert(&self, collection: &str, fields: &[(&str, Value)]) {
        self.system().insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    }

    async fn put(&self, raw: &[u8]) -> FileRecord {
        put_raw(&self.files, None, RawSource::Bytes(Bytes::copy_from_slice(raw)), LIMIT).await.expect("the blob")
    }

    /// A copy of `raw` to `target`, from a new blob of the bytes.
    async fn copy(&self, raw: &[u8], target: &CopyTarget, meta: &CopyMeta) -> Result<CopyOutcome, StoreError> {
        let blob = self.put(raw).await;
        self.copy_blob(&blob, raw, target, meta, &[])
    }

    fn copy_blob(
        &self,
        blob: &FileRecord,
        raw: &[u8],
        target: &CopyTarget,
        meta: &CopyMeta,
        extra: &[PrivateWrite],
    ) -> Result<CopyOutcome, StoreError> {
        let system = self.system();
        let store = Store { data: &system, files: &self.files, settings: &self.settings, ids: &self.ids };
        store_copy(store, blob, &parse_message(raw, &LIMITS), target, meta, extra)
    }

    fn rows(&self, collection: &str, filter: Expr) -> Vec<Row> {
        self.system().find(collection, Some(&filter), &[], None).expect("the rows")
    }

    fn one(&self, collection: &str, filter: Expr) -> Row {
        let rows = self.rows(collection, filter);
        assert_eq!(rows.len(), 1, "one row of {collection}: {rows:?}");
        rows.into_iter().next().expect("one row")
    }

    fn get(&self, collection: &str, id: &str) -> Option<Row> {
        self.system().get(collection, id).expect("the read")
    }

    fn mailbox(&self, id: &str) -> Row {
        self.get(MAILBOXES, id).expect("the mailbox")
    }

    fn specials(&self, mailbox: &str) -> SpecialIds {
        ensure_special(&self.system(), &self.ids, mailbox).expect("the special folders")
    }

    fn thread_of(&self, outcome: &CopyOutcome) -> String {
        match outcome {
            CopyOutcome::Stored { thread: Some(thread), .. } => thread.clone(),
            other => panic!("a stored copy: {other:?}"),
        }
    }

    fn attached(&self, file: &str) -> bool {
        self.files.get(file).expect("the files read").is_some_and(|record| record.attached_at.is_some())
    }

    /// The rows of `_mailproto_after_commit`: (kind, message, mailbox, user).
    fn pending(&self) -> Vec<(String, String, String, String)> {
        let rows = self.h.database().with_writer(|conn| {
            let mut statement = conn.prepare("SELECT kind, message, mailbox, user FROM _mailproto_after_commit ORDER BY message")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
            rows.collect::<Result<Vec<_>, rusqlite::Error>>()
        });
        rows.expect("the writer").expect("the pending rows")
    }

    /// The number of `_files` rows.
    fn file_rows(&self) -> i64 {
        let count = self.h.database().with_writer(|conn| conn.query_row("SELECT count(*) FROM _files", [], |row| row.get::<_, i64>(0)));
        count.expect("the writer").expect("the count")
    }
}

/// The target of a copy to `mailbox` in `folder`.
fn target_in(mailbox: &str, folder: SpecialFolder, seen: bool) -> CopyTarget {
    CopyTarget { mailbox: mailbox.to_string(), delivered_to: None, state: StateTarget { folder, seen, flagged: false } }
}

/// The target of a copy to `mailbox` with one unread inbox state.
fn inbox(mailbox: &str) -> CopyTarget {
    target_in(mailbox, SpecialFolder::Inbox, false)
}

/// The meta of an inbound copy with the id `id` at `received_at`.
fn meta(id: &str, received_at: i64) -> CopyMeta {
    CopyMeta {
        id: test_id(id),
        direction: Direction::In,
        verdict: Verdict::Accept,
        score: 0.5,
        reasons: Vec::new(),
        auth: Some(serde_json::json!({"spf": "pass"})),
        envelope_from: Some("ann@example.test".into()),
        sent_by: None,
        received_at,
        quota: QuotaMode::Grace,
    }
}

async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    let settings = MailSettings::from_context(h.cx()).expect("the settings");
    let files = h.cx().files().expect("the files service");
    let ids = ClockIds::new(h.cx().clock());
    h.clock().set(T0);
    let fx = Fx {
        ann: h.make_user("ann", "member"),
        bob: h.make_user("bob", "member"),
        h,
        settings,
        files,
        ids,
        ann_box: test_id("box-ann"),
        bob_box: test_id("box-bob"),
    };
    for (id, user, name) in [(&fx.ann_box, &fx.ann, "ann"), (&fx.bob_box, &fx.bob, "bob")] {
        fx.insert(MAILBOXES, &[("id", text(id)), ("kind", text("personal")), ("name", text(name)), ("owner", text(user))]);
        let member = test_id(&format!("own-{name}"));
        fx.insert(MEMBERS, &[("id", text(&member)), ("mailbox", text(id)), ("user", text(user)), ("role", text("owner"))]);
    }
    fx
}

/// S1: a copy writes the index row, the thread, the state, the `thread_states` row and the counters.
#[tokio::test]
async fn a_copy_has_its_rows() {
    let fx = fixture().await;
    let raw = fixture_bytes("alternative.eml");
    let parsed: ParsedMessage = parse_message(&raw, &LIMITS);
    let blob = fx.put(&raw).await;
    let meta = CopyMeta { reasons: vec!["spf_pass".into(), "bayes_ham".into()], ..meta("m1", T0) };
    let outcome = fx.copy_blob(&blob, &raw, &inbox(&fx.ann_box), &meta, &[]).expect("the copy");
    let thread = fx.thread_of(&outcome);
    assert_eq!(outcome, CopyOutcome::Stored { message: meta.id.clone(), thread: Some(thread.clone()) });

    let message = fx.get(MESSAGES, &meta.id).expect("the message row");
    assert_eq!(text_of(&message, "mailbox"), fx.ann_box);
    assert_eq!(text_of(&message, "thread"), thread);
    assert_eq!(text_of(&message, "raw"), blob.id);
    assert!(fx.attached(&blob.id), "the raw blob is attached");
    assert_eq!(int_of(&message, "size"), size_i64(&blob));
    assert_eq!(text_of(&message, "direction"), "in");
    assert_eq!(text_of(&message, "message_id"), "alternative-1@example.test");
    assert_eq!(text_of(&message, "reference_ids"), parsed.references.join(" "));
    assert_eq!(text_of(&message, "subject"), "The plan");
    assert_eq!(text_of(&message, "from_name"), parsed.from_name);
    assert_eq!(text_of(&message, "from_address"), "ann@example.test");
    assert_eq!(text_of(&message, "to_text"), parsed.to_text);
    assert_eq!(Some(int_of(&message, "date")), parsed.date);
    assert_eq!(int_of(&message, "received_at"), T0);
    assert_eq!(text_of(&message, "snippet"), parsed.snippet);
    assert_eq!(text_of(&message, "body_text"), parsed.body_text);
    assert_eq!(text_of(&message, "verdict"), "accept");
    assert_eq!(text_of(&message, "reasons"), "spf_pass bayes_ham");
    assert_eq!(message.get("score"), Some(&Value::Real(0.5)));
    assert_eq!(message.get("auth"), Some(&Value::Json(serde_json::json!({"spf": "pass"}))));
    assert_eq!(text_of(&message, "envelope_from"), "ann@example.test");
    // A read row holds the stored text of a json field; its JSON is the value.
    let parts = serde_json::to_value(message.get("parts").expect("the parts")).expect("the JSON of the parts");
    let parts: Vec<PartEntry> = serde_json::from_value(parts).expect("the part list");
    assert!(!parts.is_empty(), "the part list has entries");
    assert_eq!(parts, parsed.parts);

    let thread_row = fx.get(THREADS, &thread).expect("the thread row");
    assert_eq!(int_of(&thread_row, "message_count"), 1);
    assert_eq!(int_of(&thread_row, "latest_at"), T0);
    assert_eq!(text_of(&thread_row, "snippet"), parsed.snippet);
    assert_eq!(text_of(&thread_row, "participants"), "ann@example.test");
    assert_eq!(text_of(&thread_row, "subject"), "the plan");
    assert_eq!(text_of(&thread_row, "latest_subject"), "The plan");
    assert_eq!(senders_of(&thread_row), serde_json::json!([{"address": "ann@example.test", "name": parsed.from_name}]));

    let state = fx.one(STATES, eq("message", &meta.id));
    assert_eq!(text_of(&state, "folder"), fx.specials(&fx.ann_box).inbox);
    assert_eq!(text_of(&state, "mailbox"), fx.ann_box);
    assert_eq!(text_of(&state, "thread"), thread);
    assert_eq!(int_of(&state, "received_at"), T0);
    assert_eq!(state.get("seen"), Some(&Value::Bool(false)));

    let summary = fx.one(THREAD_STATES, eq("thread", &thread));
    assert_eq!(text_of(&summary, "mailbox"), fx.ann_box);
    assert_eq!((int_of(&summary, "unread"), int_of(&summary, "total"), int_of(&summary, "flagged")), (1, 1, 0));
    assert_eq!(text_of(&summary, "folders"), "inbox");
    assert_eq!(int_of(&summary, "latest_at"), T0);

    let mailbox = fx.mailbox(&fx.ann_box);
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (size_i64(&blob), 1));
}

/// S2: the thread of a copy (ruling 15): `In-Reply-To`, then `References` (the newest known first), then a prefixed
/// subject in the window; an empty key never joins.
#[tokio::test]
async fn threading() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let copy = |raw: Vec<u8>, id: &'static str, at: i64| {
        let target = target.clone();
        let fx = &fx;
        async move { fx.thread_of(&fx.copy(&raw, &target, &meta(id, at)).await.expect("the copy")) }
    };
    let budget = copy(message("t1@x", "Budget", None, &[], "one"), "t1", T0).await;
    let other = copy(message("b1@x", "Other", None, &[], "two"), "b1", T0).await;
    assert_ne!(budget, other, "two subjects with no ids: two threads");

    let reply = copy(message("t2@x", "Something else", Some("t1@x"), &[], "three"), "t2", T0).await;
    assert_eq!(reply, budget, "In-Reply-To joins");
    let by_refs = copy(message("t3@x", "No prefix", None, &["t1@x", "unknown@x"], "four"), "t3", T0).await;
    assert_eq!(by_refs, budget, "References: the newest known id");
    let newest = copy(message("t4@x", "No prefix", None, &["t1@x", "b1@x"], "five"), "t4", T0).await;
    assert_eq!(newest, other, "References: the newest id wins");
    let unknown = copy(message("t5@x", "Lone", Some("none@x"), &["nothing@x"], "six"), "t5", T0).await;
    assert!(![budget.clone(), other.clone()].contains(&unknown), "unknown ids: a new thread");

    let sixty = copy(message("t7@x", "Re: [list] RE[2]: Budget", None, &[], "eight"), "t7", T0 + 60 * DAY_MS).await;
    assert_eq!(sixty, budget, "a prefixed subject within 60 days joins");
    let no_prefix = copy(message("t6@x", "budget", None, &[], "seven"), "t6", T0 + 60 * DAY_MS).await;
    assert_ne!(no_prefix, budget, "the same key with no prefix does not join");

    let plans = copy(message("p1@x", "Plans", None, &[], "nine"), "p1", T0).await;
    let late = copy(message("p2@x", "Re: Plans", None, &[], "ten"), "p2", T0 + 61 * DAY_MS).await;
    assert_ne!(late, plans, "at 61 days: a new thread");
    let in_window = copy(message("p3@x", "Re: Plans", None, &[], "eleven"), "p3", T0 + 61 * DAY_MS).await;
    assert_eq!(in_window, late, "the newest thread with the key joins");

    let empty = copy(message("e1@x", "Re:", None, &[], "twelve"), "e1", T0).await;
    let empty_again = copy(message("e2@x", "Re:", None, &[], "thirteen"), "e2", T0).await;
    assert_ne!(empty, empty_again, "an empty key never joins");

    let joined = fx.get(THREADS, &budget).expect("the thread");
    assert_eq!(int_of(&joined, "message_count"), 4, "t1, t2, t3 and t7");
    assert_eq!(int_of(&joined, "latest_at"), T0 + 60 * DAY_MS);
    let summary = fx.one(THREAD_STATES, eq("thread", &budget));
    assert_eq!((int_of(&summary, "unread"), int_of(&summary, "total")), (4, 4));
}

/// S3: a retry of the same bytes is a duplicate; other bytes with the same id are stored; the scan reads at most 64
/// candidates (ruling 14).
#[tokio::test]
async fn a_retry_is_a_duplicate() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let first = message("dup@x", "Hello", None, &[], "the first bytes");
    let stored = fx.copy(&first, &target, &meta("d1", T0)).await.expect("the first copy");
    assert!(matches!(stored, CopyOutcome::Stored { .. }));
    let again = fx.copy(&first, &target, &meta("d2", T0 + 1)).await.expect("the retry");
    assert_eq!(again, CopyOutcome::Duplicate { message: test_id("d1") });
    assert!(fx.get(MESSAGES, &test_id("d2")).is_none(), "a duplicate writes no row");
    let other = fx.copy(&message("dup@x", "Hello", None, &[], "other bytes"), &target, &meta("d3", T0 + 2)).await.expect("other bytes");
    assert!(matches!(other, CopyOutcome::Stored { .. }), "the same id with other bytes is stored: {other:?}");
    assert_eq!(fx.rows(MESSAGES, eq("message_id", "dup@x")).len(), 2);
    let mailbox = fx.mailbox(&fx.ann_box);
    assert_eq!(int_of(&mailbox, "message_count"), 2, "the duplicate counted nothing");

    let bob = inbox(&fx.bob_box);
    let original = message("cap@x", "Many", None, &[], "the original");
    fx.copy(&original, &bob, &meta("c0", T0)).await.expect("the original");
    for number in 1..64 {
        let raw = message("cap@x", "Many", None, &[], &format!("copy {number}"));
        fx.copy(&raw, &bob, &meta(&format!("c{number}"), T0 + i64::from(number))).await.expect("a copy");
    }
    let sixty_fourth = fx.copy(&original, &bob, &meta("r64", T0 + 100)).await.expect("the 64th candidate");
    assert_eq!(sixty_fourth, CopyOutcome::Duplicate { message: test_id("c0") }, "the original is the 64th newest");
    let raw = message("cap@x", "Many", None, &[], "copy 64");
    fx.copy(&raw, &bob, &meta("c64", T0 + 101)).await.expect("one more copy");
    let past = fx.copy(&original, &bob, &meta("r65", T0 + 102)).await.expect("the 65th candidate");
    assert!(matches!(past, CopyOutcome::Stored { .. }), "past 64 candidates the copy is stored: {past:?}");
}

/// The bytes of `plain.eml` with the `Message-ID` and the subject of number `number`.
fn plain_number(number: usize) -> Vec<u8> {
    let raw = String::from_utf8(fixture_bytes("plain.eml")).expect("ASCII text");
    let raw = raw.replace("Message-ID: <plain-1@example.test>", &format!("Message-ID: <plain-{number}@example.test>"));
    let raw = raw.replace("Subject: =?UTF-8?Q?Re:_Caf=C3=A9_meeting?=", &format!("Subject: Topic {number}"));
    assert!(raw.contains(&format!("Topic {number}")), "the subject was replaced");
    raw.into_bytes()
}

/// S4: 16 copies to one mailbox at one time: the counters are exact and each copy has its thread (ruling 13; the bound of
/// 32 retries holds).
#[tokio::test]
async fn counters_are_exact_under_concurrency() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let mut work = Vec::new();
    for number in 0..16 {
        let raw = plain_number(number);
        work.push((fx.put(&raw).await, raw));
    }
    let barrier = Arc::new(Barrier::new(work.len()));
    let threads: Vec<_> = work
        .into_iter()
        .enumerate()
        .map(|(number, (blob, raw))| {
            let (system, files, settings, ids) = (fx.system(), fx.files.clone(), fx.settings.clone(), fx.ids.clone());
            let (barrier, target, meta) =
                (Arc::clone(&barrier), target.clone(), meta(&format!("n{number}"), T0 + i64::try_from(number).expect("small")));
            ferrobase_spawn::spawn_thread(move || {
                let parsed = parse_message(&raw, &LIMITS);
                barrier.wait();
                let store = Store { data: &system, files: &files, settings: &settings, ids: &ids };
                store_copy(store, &blob, &parsed, &target, &meta, &[])
            })
        })
        .collect();
    for thread in threads {
        let outcome = thread.join().expect("the thread");
        assert!(matches!(outcome, Ok(CopyOutcome::Stored { .. })), "each copy is stored: {outcome:?}");
    }
    let rows = fx.rows(MESSAGES, eq("mailbox", &fx.ann_box));
    assert_eq!(rows.len(), 16);
    let sum: i64 = rows.iter().map(|row| int_of(row, "size")).sum();
    let mailbox = fx.mailbox(&fx.ann_box);
    assert_eq!(int_of(&mailbox, "used_bytes"), sum, "used_bytes is the sum of size");
    assert_eq!(int_of(&mailbox, "message_count"), 16);
    let threads: BTreeSet<String> = fx.rows(THREADS, eq("mailbox", &fx.ann_box)).iter().map(|row| text_of(row, "id").to_string()).collect();
    assert_eq!(threads.len(), 16, "one thread for each subject");
}

/// S5: a mailbox at its quota: `Grace` stores, `Strict` is `OverQuota` and writes nothing; the blob stays unattached.
#[tokio::test]
async fn quota_modes() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let set = |quota: i64, used: i64| {
        let fields = row(&[("quota_bytes", Value::Int(quota)), ("used_bytes", Value::Int(used))]);
        fx.system().update(MAILBOXES, &fx.ann_box, fields, None).expect("the update");
    };
    set(10_000, 10_000);
    let raw = message("q1@x", "Quota", None, &[], "grace");
    let grace = fx.copy(&raw, &target, &meta("q1", T0)).await.expect("a grace copy");
    assert!(matches!(grace, CopyOutcome::Stored { .. }));

    let blob_raw = message("q2@x", "Quota", None, &[], "strict");
    let blob = fx.put(&blob_raw).await;
    let strict = CopyMeta { quota: QuotaMode::Strict, ..meta("q2", T0 + 1) };
    let refused = fx.copy_blob(&blob, &blob_raw, &target, &strict, &[]);
    assert!(matches!(refused, Err(StoreError::OverQuota)), "{refused:?}");
    assert!(fx.get(MESSAGES, &strict.id).is_none(), "no row after OverQuota");
    assert!(!fx.attached(&blob.id), "the blob of a refused copy stays unattached");
    assert!(fx.files.get(&blob.id).expect("the files read").is_some(), "the blob row is there, for the trim");

    let used = int_of(&fx.mailbox(&fx.ann_box), "used_bytes");
    set(used + size_i64(&blob), used);
    let fits = fx.copy_blob(&blob, &blob_raw, &target, &strict, &[]).expect("a strict copy that fits");
    assert!(matches!(fits, CopyOutcome::Stored { .. }), "the twin: a strict copy that fits is stored");
    assert!(fx.attached(&blob.id));
}

/// S6: a delete gives the bytes back: the row and its state go, the counters and the thread go down, the summary of the
/// thread is computed again; the last message of a thread deletes the thread.
#[tokio::test]
async fn delete_gives_the_bytes_back() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let first_raw = message("x1@x", "Delete", None, &[], "first");
    let first = fx.put(&first_raw).await;
    let thread = fx.thread_of(&fx.copy_blob(&first, &first_raw, &target, &meta("x1", T0), &[]).expect("the first"));
    let seen = target_in(&fx.ann_box, SpecialFolder::Inbox, true);
    let second_raw = message("x2@x", "Re: Delete", Some("x1@x"), &[], "second message, longer");
    let second = fx.put(&second_raw).await;
    fx.copy_blob(&second, &second_raw, &seen, &meta("x2", T0 + MINUTE_MS), &[]).expect("the second");
    assert_eq!(int_of(&fx.get(THREADS, &thread).expect("the thread"), "message_count"), 2);
    let summary = fx.one(THREAD_STATES, eq("thread", &thread));
    assert_eq!((int_of(&summary, "unread"), int_of(&summary, "total")), (1, 2), "one summary of the thread");

    delete_message(&fx.system(), &test_id("x2"), &fx.ann).expect("the delete");
    assert!(fx.get(MESSAGES, &test_id("x2")).is_none(), "the row is gone");
    assert!(fx.rows(STATES, eq("message", &test_id("x2"))).is_empty(), "its states are gone");
    assert!(!fx.attached(&second.id), "the delete frees the blob (ruling 31)");
    let mailbox = fx.mailbox(&fx.ann_box);
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (size_i64(&first), 1));
    let thread_row = fx.get(THREADS, &thread).expect("the thread stays");
    assert_eq!((int_of(&thread_row, "message_count"), int_of(&thread_row, "latest_at")), (1, T0));
    let summary = fx.one(THREAD_STATES, eq("thread", &thread));
    assert_eq!((int_of(&summary, "unread"), int_of(&summary, "total"), int_of(&summary, "latest_at")), (1, 1, T0), "{summary:?}");

    delete_message(&fx.system(), &test_id("x1"), &fx.ann).expect("the last delete");
    assert!(fx.get(THREADS, &thread).is_none(), "the last message deletes the thread");
    assert!(fx.rows(THREAD_STATES, eq("thread", &thread)).is_empty());
    let mailbox = fx.mailbox(&fx.ann_box);
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (0, 0));
    let again = delete_message(&fx.system(), &test_id("x1"), &fx.ann);
    assert!(matches!(again, Err(StoreError::Data(DataError::NotFound))), "{again:?}");
}

/// M1 (whole-branch review): a state change on another message of the thread that commits between the reads of a delete
/// and its write is not lost from the summary. The thread has `x1` and `x2`, both unread. The delete of `x2` reads the
/// state rows; then (the seam) a writer marks `x1` seen; then the delete writes. In the server, the thread task of the
/// follower also puts the change in. No thread task runs in this test, so the test holds the second guard alone: the
/// compute after the commit, which closes the window while the thread task is behind. The summary has `unread` 0 and
/// `total` 1. The seam runs one time.
#[tokio::test]
async fn a_delete_keeps_a_state_change_made_during_it() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let first_raw = message("x1@x", "Delete", None, &[], "first");
    let first = fx.put(&first_raw).await;
    let thread = fx.thread_of(&fx.copy_blob(&first, &first_raw, &target, &meta("x1", T0), &[]).expect("the first"));
    let second_raw = message("x2@x", "Re: Delete", Some("x1@x"), &[], "second");
    let second = fx.put(&second_raw).await;
    fx.copy_blob(&second, &second_raw, &target, &meta("x2", T0 + MINUTE_MS), &[]).expect("the second");
    let summary = fx.one(THREAD_STATES, eq("thread", &thread));
    assert_eq!((int_of(&summary, "unread"), int_of(&summary, "total")), (2, 2), "both are unread");
    let x1_state = text_of(&fx.one(STATES, eq("message", &test_id("x1"))), "id").to_string();

    let system = fx.system();
    let mut tries = Vec::new();
    let mut mark_seen = |number: usize| {
        tries.push(number);
        if number == 0 {
            system.update(STATES, &x1_state, row(&[("seen", Value::Bool(true))]), None).map_err(StoreError::Data)?;
        }
        Ok(())
    };
    delete_message_with_hook(&fx.system(), &test_id("x2"), &fx.ann, &mut mark_seen).expect("the delete");
    assert_eq!(tries, vec![0], "the seam ran for the one try");
    assert!(fx.get(MESSAGES, &test_id("x2")).is_none(), "the row is gone");
    let summary = fx.one(THREAD_STATES, eq("thread", &thread));
    assert_eq!((int_of(&summary, "unread"), int_of(&summary, "total")), (0, 1), "the change of x1 is in the summary: {summary:?}");
}

/// S7: copies to two mailboxes share one blob: two `_files` rows with one hash; each mailbox counts the size.
#[tokio::test]
async fn two_mailboxes_one_blob() {
    let fx = fixture().await;
    let raw = fixture_bytes("alternative.eml");
    let blob = fx.put(&raw).await;
    fx.copy_blob(&blob, &raw, &inbox(&fx.ann_box), &meta("a1", T0), &[]).expect("ann's copy");
    let duplicate = fx.files.duplicate(&blob).expect("the duplicate");
    fx.copy_blob(&duplicate, &raw, &inbox(&fx.bob_box), &meta("b1", T0), &[]).expect("bob's copy");
    assert_ne!(duplicate.id, blob.id, "two file rows");
    assert_eq!(duplicate.hash, blob.hash, "one hash");
    assert!(fx.attached(&blob.id) && fx.attached(&duplicate.id));
    for mailbox in [&fx.ann_box, &fx.bob_box] {
        let row = fx.mailbox(mailbox);
        assert_eq!((int_of(&row, "used_bytes"), int_of(&row, "message_count")), (size_i64(&blob), 1));
    }
}

/// S8: a `Junk` target is in `junk`, unread; a sent copy is in `sent`, read; the summary names both specials.
#[tokio::test]
async fn junk_and_sent_folders() {
    let fx = fixture().await;
    let junk = target_in(&fx.ann_box, SpecialFolder::Junk, false);
    let junk_meta = CopyMeta { verdict: Verdict::Junk, ..meta("j1", T0) };
    let thread = fx.thread_of(&fx.copy(&message("j1@x", "Offer", None, &[], "junk"), &junk, &junk_meta).await.expect("the junk copy"));
    let sent = target_in(&fx.ann_box, SpecialFolder::Sent, true);
    let sent_meta = CopyMeta { direction: Direction::Out, sent_by: Some(fx.ann.clone()), auth: None, ..meta("s1", T0 + 1) };
    let reply = fx.copy(&message("s1@x", "Re: Offer", Some("j1@x"), &[], "sent"), &sent, &sent_meta).await.expect("the sent copy");
    assert_eq!(fx.thread_of(&reply), thread);

    let specials = fx.specials(&fx.ann_box);
    let junk_state = fx.one(STATES, eq("message", &test_id("j1")));
    assert_eq!((text_of(&junk_state, "folder"), junk_state.get("seen")), (specials.junk.as_str(), Some(&Value::Bool(false))));
    let sent_state = fx.one(STATES, eq("message", &test_id("s1")));
    assert_eq!((text_of(&sent_state, "folder"), sent_state.get("seen")), (specials.sent.as_str(), Some(&Value::Bool(true))));
    let message = fx.get(MESSAGES, &test_id("s1")).expect("the sent row");
    assert_eq!((text_of(&message, "direction"), text_of(&message, "sent_by")), ("out", fx.ann.as_str()));
    assert_eq!(text_of(&fx.get(MESSAGES, &test_id("j1")).expect("the junk row"), "verdict"), "junk");
    let summary = fx.one(THREAD_STATES, eq("thread", &thread));
    assert_eq!(text_of(&summary, "folders"), "sent junk");
    assert_eq!((int_of(&summary, "unread"), int_of(&summary, "total")), (1, 2));
}

/// S9: a Sent copy of the same user and mailbox from the last 10 minutes is found; an older one, another user and another
/// mailbox are not.
#[tokio::test]
async fn recent_sent_copy_window() {
    let fx = fixture().await;
    let sent = target_in(&fx.ann_box, SpecialFolder::Sent, true);
    let sent_meta = CopyMeta { direction: Direction::Out, sent_by: Some(fx.ann.clone()), auth: None, ..meta("m1", T0) };
    fx.copy(&message("sent1@x", "Report", None, &[], "sent"), &sent, &sent_meta).await.expect("the sent copy");
    let system = fx.system();
    let find = |user: &str, mailbox: &str, at: i64| recent_sent_copy(&system, user, mailbox, "sent1@x", at).expect("the read");
    assert_eq!(find(&fx.ann, &fx.ann_box, T0 + 9 * MINUTE_MS), Some(test_id("m1")));
    assert_eq!(find(&fx.ann, &fx.ann_box, T0 + 11 * MINUTE_MS), None, "older than 10 minutes");
    assert_eq!(find(&fx.bob, &fx.ann_box, T0 + MINUTE_MS), None, "another user");
    assert_eq!(find(&fx.ann, &fx.bob_box, T0 + MINUTE_MS), None, "another mailbox");
    assert_eq!(recent_sent_copy(&system, &fx.ann, &fx.ann_box, "other@x", T0 + MINUTE_MS), Ok(None), "another Message-ID");
}

/// S10: the private rows of `extra` commit with the copy, in its transaction (rulings 39, 40).
#[tokio::test]
async fn extra_rows_commit_with_the_copy() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let raw = message("e1@x", "Extra", None, &[], "one");
    let blob = fx.put(&raw).await;
    let first = meta("e1", T0);
    let pending = pending_row(&fx.ids, KIND_DELIVERED, &first.id, &fx.ann_box, None, T0).expect("the pending row");
    let outcome = fx.copy_blob(&blob, &raw, &target, &first, &[pending.clone(), pending]).expect("the copy");
    assert!(matches!(&outcome, CopyOutcome::Stored { message, .. } if *message == first.id), "{outcome:?}");
    assert!(fx.get(MESSAGES, &first.id).is_some(), "the message has the id of meta.id");
    let expected = (KIND_DELIVERED.to_string(), first.id.clone(), fx.ann_box.clone(), String::new());
    assert_eq!(fx.pending(), vec![expected.clone()], "one row for a repeat, with user ''");

    let again = meta("e2", T0 + 1);
    let pending = pending_row(&fx.ids, KIND_DELIVERED, &again.id, &fx.ann_box, None, T0).expect("the pending row");
    let blob_again = fx.put(&raw).await;
    let duplicate = fx.copy_blob(&blob_again, &raw, &target, &again, &[pending]).expect("the retry");
    assert_eq!(duplicate, CopyOutcome::Duplicate { message: first.id.clone() });
    assert_eq!(fx.pending(), vec![expected.clone()], "a duplicate writes no row");

    let strict = CopyMeta { quota: QuotaMode::Strict, ..meta("e3", T0 + 2) };
    let raw_strict = message("e3@x", "Extra", None, &[], "three");
    let blob_strict = fx.put(&raw_strict).await;
    let used = int_of(&fx.mailbox(&fx.ann_box), "used_bytes");
    fx.system().update(MAILBOXES, &fx.ann_box, row(&[("quota_bytes", Value::Int(used))]), None).expect("the quota");
    let pending = pending_row(&fx.ids, KIND_DELIVERED, &strict.id, &fx.ann_box, None, T0).expect("the pending row");
    let refused = fx.copy_blob(&blob_strict, &raw_strict, &target, &strict, &[pending]);
    assert!(matches!(refused, Err(StoreError::OverQuota)), "{refused:?}");
    assert!(fx.get(MESSAGES, &strict.id).is_none());
    assert_eq!(fx.pending(), vec![expected.clone()], "OverQuota writes no row");
    fx.system().update(MAILBOXES, &fx.ann_box, row(&[("quota_bytes", Value::Int(0))]), None).expect("no quota");

    let failing = meta("e4", T0 + 3);
    let foreign = PrivateWrite { sql: "INSERT INTO \"_other_notes\" (\"id\") VALUES (?1)", values: vec![serde_json::json!("x")] };
    let raw_failing = message("e4@x", "Extra", None, &[], "four");
    let blob_failing = fx.put(&raw_failing).await;
    let failed = fx.copy_blob(&blob_failing, &raw_failing, &target, &failing, &[foreign]);
    assert!(matches!(failed, Err(StoreError::Data(DataError::Storage(_)))), "{failed:?}");
    assert!(fx.get(MESSAGES, &failing.id).is_none(), "a failing extra statement leaves no message");
    assert!(!fx.attached(&blob_failing.id));
    assert_eq!(int_of(&fx.mailbox(&fx.ann_box), "message_count"), 1, "the counters rolled back");
}

/// S11: `put_raw` streams a file: the hash of a 3 MiB file is the hash of the same bytes; a file above the limit is
/// `TooLarge` and leaves no file row.
#[tokio::test]
async fn put_raw_streams_a_file() {
    let fx = fixture().await;
    let dir = ferrobase_testlog::private_tempdir();
    let bytes: Vec<u8> = (0..3 * 1024 * 1024).map(|index: u32| u8::try_from(index % 251).expect("a byte")).collect();
    let path = dir.path().join("spool");
    std::fs::File::create(&path).and_then(|mut file| file.write_all(&bytes)).expect("the spool file");
    let open = || std::fs::File::open(&path).expect("the open");
    let from_file = put_raw(&fx.files, None, RawSource::File(open()), LIMIT).await.expect("the file put");
    let from_bytes = put_raw(&fx.files, None, RawSource::Bytes(Bytes::from(bytes.clone())), LIMIT).await.expect("the bytes put");
    assert_eq!(from_file.hash, from_bytes.hash);
    assert_eq!(from_file.size, 3 * 1024 * 1024);

    let before = fx.file_rows();
    let limit = 1024 * 1024;
    let too_large = put_raw(&fx.files, None, RawSource::File(open()), limit).await;
    assert_eq!(too_large.err(), Some(PutError::TooLarge { limit }));
    let too_large = put_raw(&fx.files, None, RawSource::Bytes(Bytes::from(bytes)), limit).await;
    assert_eq!(too_large.err(), Some(PutError::TooLarge { limit }));
    assert_eq!(fx.file_rows(), before, "a refused put leaves no file row");
}

/// Task 5 carry: the store, the hash and the parse read the bytes after the removal of our own results headers; a
/// message with no bytes left is refused as malformed.
#[tokio::test]
async fn the_blob_is_the_stripped_bytes() {
    let fx = fixture().await;
    let raw = fixture_bytes("own-ar.eml");
    let stripped = strip_own_auth_results(&raw, "mx.example.test").into_owned();
    assert_ne!(stripped, raw, "the fixture has our header");
    let stored = put_message(&fx.files, None, &raw, "mx.example.test", LIMIT, LIMITS).await.expect("the store");
    let mut stream = fx.files.open(&stored.record, None).await.expect("the blob");
    let mut read = Vec::new();
    while let Some(chunk) = stream.next_chunk().await.expect("a chunk") {
        read.extend_from_slice(&chunk);
    }
    assert_eq!(read, stripped, "the blob is the stripped bytes");
    assert_eq!(stored.record.size, u64::try_from(stripped.len()).expect("small"));
    assert_eq!(stored.parsed, parse_message(&stripped, &LIMITS), "the parse reads the stripped bytes");
    let same = put_raw(&fx.files, None, RawSource::Bytes(Bytes::from(stripped)), LIMIT).await.expect("the stripped put");
    assert_eq!(same.hash, stored.record.hash, "the hash is of the stripped bytes");

    let ours = b"Authentication-Results: mx.example.test; spf=pass\r\n";
    let refused = put_message(&fx.files, None, ours, "mx.example.test", LIMIT, LIMITS).await;
    assert_eq!(refused.err(), Some(RawError::Malformed));
    let theirs = b"Authentication-Results: other.test; spf=pass\r\n";
    let kept = put_message(&fx.files, None, theirs, "mx.example.test", LIMIT, LIMITS).await.expect("the twin");
    assert_eq!(kept.record.size, u64::try_from(theirs.len()).expect("small"));
}

/// The keywords of a state row: at most 32 (spec 9.1). A change with 33 is refused and writes nothing; 32 are written.
#[tokio::test]
async fn keywords_are_at_most_32() {
    let fx = fixture().await;
    fx.copy(&message("k1@x", "Keywords", None, &[], "one"), &inbox(&fx.ann_box), &meta("k1", T0)).await.expect("the copy");
    let state = text_of(&fx.one(STATES, eq("message", &test_id("k1"))), "id").to_string();
    let names = |count: usize| (0..count).map(|number| format!("$label{number}")).collect::<Vec<_>>();
    let ann = fx.h.as_user(&fx.ann);
    let refused = set_keywords(&ann, &state, &names(MAX_KEYWORDS + 1), None);
    assert!(matches!(refused, Err(StoreError::Keywords)), "{refused:?}");
    assert_eq!(text_of(&fx.get(STATES, &state).expect("the state"), "keywords"), "", "nothing was written");
    let bad = set_keywords(&ann, &state, &["two words".to_string()], None);
    assert!(matches!(bad, Err(StoreError::Keywords)), "a keyword with a space: {bad:?}");
    set_keywords(&ann, &state, &names(MAX_KEYWORDS), None).expect("32 keywords");
    let stored = fx.get(STATES, &state).expect("the state");
    assert_eq!(text_of(&stored, "keywords").split(' ').count(), MAX_KEYWORDS);
    assert_eq!(text_of(&stored, "keywords"), names(MAX_KEYWORDS).join(" "));
}

/// The reason codes of a copy (spec 14): at most 16 codes of `[a-z0-9_]`, 1 to 64 characters each. A copy with 17 codes,
/// a bad character, an empty code or a code of 65 characters is refused and writes nothing; 16 codes of 64 characters are
/// stored.
#[tokio::test]
async fn reasons_are_checked() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let long = "a".repeat(MAX_REASON_CHARS);
    let cases: [(&str, Vec<String>); 5] = [
        ("17 codes", (0..=MAX_REASONS).map(|number| format!("code_{number}")).collect()),
        ("a bad character", vec!["Bad-Code".into()]),
        ("a good code and a bad code", vec!["spf_pass".into(), "dkim fail".into()]),
        ("an empty code", vec![String::new()]),
        ("65 characters", vec![format!("{long}a")]),
    ];
    for (number, (case, reasons)) in cases.into_iter().enumerate() {
        let id = format!("r{number}");
        let refused_meta = CopyMeta { reasons, ..meta(&id, T0) };
        let raw = message(&format!("{id}@x"), "Reasons", None, &[], case);
        let refused = fx.copy(&raw, &target, &refused_meta).await;
        assert!(matches!(refused, Err(StoreError::Reasons)), "{case}: {refused:?}");
        assert!(fx.get(MESSAGES, &refused_meta.id).is_none(), "{case}: no row");
    }
    assert_eq!(int_of(&fx.mailbox(&fx.ann_box), "message_count"), 0, "nothing was counted");
    let most: Vec<String> = (0..MAX_REASONS).map(|number| format!("{}{number:02}", &long[2..])).collect();
    let stored_meta = CopyMeta { reasons: most.clone(), ..meta("r-ok", T0) };
    let stored = fx.copy(&message("ok@x", "Reasons", None, &[], "ok"), &target, &stored_meta).await;
    assert!(matches!(stored, Ok(CopyOutcome::Stored { .. })), "the twin: 16 codes of 64 characters: {stored:?}");
    let row = fx.get(MESSAGES, &stored_meta.id).expect("the row");
    assert_eq!(text_of(&row, "reasons"), most.join(" "));
}

/// The retry bound (ruling 13): when each write is `Stale`, the copy tries 1 + 32 times and then gives `Data(Stale)`. The
/// hook ends a 34th try with its own error, so a loop with no bound fails on the count, not by a hang.
#[tokio::test]
async fn the_retry_bound_holds() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let raw = message("bound@x", "Bound", None, &[], "body");
    let blob = fx.put(&raw).await;
    let parsed = parse_message(&raw, &LIMITS);
    let system = fx.system();
    let store = Store { data: &system, files: &fx.files, settings: &fx.settings, ids: &fx.ids };
    let mut tries = 0_usize;
    let mut always_stale = |number: usize| {
        assert_eq!(number, tries, "the tries are counted in order");
        tries += 1;
        if tries > MAX_RETRIES + 1 { Err(StoreError::Files("a try past the bound".into())) } else { Ok(true) }
    };
    let meta_stale = meta("bound", T0);
    let answer = store_copy_with_hook(store, (&blob, &parsed), &target, &meta_stale, &[], &mut always_stale);
    assert!(matches!(answer, Err(StoreError::Data(DataError::Stale))), "{answer:?}");
    assert_eq!(tries, MAX_RETRIES + 1, "one try and 32 retries");
    assert!(fx.get(MESSAGES, &meta_stale.id).is_none(), "a stale copy writes nothing");

    let mut stale_twice = |number: usize| Ok(number < 2);
    let twin = store_copy_with_hook(store, (&blob, &parsed), &target, &meta_stale, &[], &mut stale_twice);
    assert!(matches!(twin, Ok(CopyOutcome::Stored { .. })), "the twin: two stale tries, then the write: {twin:?}");
    assert_eq!(int_of(&fx.mailbox(&fx.ann_box), "message_count"), 1);
}

/// The duplicate check is inside the retry loop: a copy that lost its first try to a write of the same bytes is a
/// `Duplicate` on its retry. The hook makes try 0 stale and stores the other copy before the reads of try 1.
#[tokio::test]
async fn a_retry_finds_a_duplicate_of_the_last_try() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let raw = message("race@x", "Race", None, &[], "the same bytes");
    let blob = fx.put(&raw).await;
    let other_blob = fx.put(&raw).await;
    let parsed = parse_message(&raw, &LIMITS);
    let system = fx.system();
    let store = Store { data: &system, files: &fx.files, settings: &fx.settings, ids: &fx.ids };
    let other_meta = meta("race-other", T0);
    let mut other_first = |number: usize| {
        if number == 1 {
            let other = fx.copy_blob(&other_blob, &raw, &target, &other_meta, &[])?;
            assert!(matches!(other, CopyOutcome::Stored { .. }), "the other copy: {other:?}");
        }
        Ok(number == 0)
    };
    let mine = meta("race-mine", T0 + 1);
    let answer = store_copy_with_hook(store, (&blob, &parsed), &target, &mine, &[], &mut other_first);
    assert!(matches!(&answer, Ok(CopyOutcome::Duplicate { message }) if *message == other_meta.id), "{answer:?}");
    assert!(fx.get(MESSAGES, &mine.id).is_none(), "the retried copy writes no row");
    assert_eq!(int_of(&fx.mailbox(&fx.ann_box), "message_count"), 1);
}

/// The thread lookup is inside the retry loop: a reply that lost its first try to the write of the first message of its
/// thread joins that thread on its retry. The hook makes try 0 stale and stores the other message before try 1.
#[tokio::test]
async fn a_retry_finds_a_thread_of_the_last_try() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let reply = message("reply@x", "Re: Plans", None, &[], "the reply");
    let blob = fx.put(&reply).await;
    let first = message("first@x", "Plans", None, &[], "the first");
    let first_blob = fx.put(&first).await;
    let parsed = parse_message(&reply, &LIMITS);
    let system = fx.system();
    let store = Store { data: &system, files: &fx.files, settings: &fx.settings, ids: &fx.ids };
    assert!(fx.rows(THREADS, eq("subject", "plans")).is_empty(), "no thread before the copy");
    let mut thread = None;
    let mut first_wins = |number: usize| {
        if number == 1 {
            thread = Some(fx.thread_of(&fx.copy_blob(&first_blob, &first, &target, &meta("plans-first", T0), &[])?));
        }
        Ok(number == 0)
    };
    let answer = store_copy_with_hook(store, (&blob, &parsed), &target, &meta("plans-reply", T0 + 1), &[], &mut first_wins);
    let joined = fx.thread_of(&answer.expect("the reply"));
    assert_eq!(Some(joined), thread, "the reply joins the thread of the other try");
    let threads = fx.rows(THREADS, eq("subject", "plans"));
    assert_eq!(threads.len(), 1, "one thread: {threads:?}");
    assert_eq!(int_of(&threads[0], "message_count"), 2);
}

/// Bob is a `member` of ann's mailbox: the mailbox has two members and one shared state.
fn add_bob_to_ann(fx: &Fx) {
    let fields = [("id", text(&test_id("bob-in-ann"))), ("mailbox", text(&fx.ann_box)), ("user", text(&fx.bob)), ("role", text("member"))];
    fx.insert(MEMBERS, &fields);
}

/// The meta of a draft `id` of `author` at `received_at`.
fn draft_meta(id: &str, author: &str, received_at: i64) -> CopyMeta {
    CopyMeta {
        direction: Direction::Draft,
        sent_by: Some(author.to_string()),
        auth: None,
        quota: QuotaMode::Strict,
        ..meta(id, received_at)
    }
}

/// Whether `user` reads the row `id` of `collection` through `as_user`.
fn reads(fx: &Fx, user: &str, collection: &str, id: &str) -> bool {
    fx.h.as_user(user).get(collection, id).ok().flatten().is_some()
}

/// DS1: a copy to a mailbox with two members writes one state row and one `thread_states` row; both members read that
/// one row. A reply in the thread adds one state row, and the thread keeps one summary.
#[tokio::test]
async fn a_copy_writes_one_state_and_one_summary() {
    let fx = fixture().await;
    add_bob_to_ann(&fx);
    let first = fx.copy(&message("o1@x", "One", None, &[], "one"), &inbox(&fx.ann_box), &meta("o1", T0)).await.expect("the copy");
    let thread = fx.thread_of(&first);
    let state = fx.one(STATES, eq("message", &test_id("o1")));
    let state_id = text_of(&state, "id").to_string();
    for user in [&fx.ann, &fx.bob] {
        assert!(reads(&fx, user, STATES, &state_id), "each member reads the one state row");
    }
    let summary = fx.one(THREAD_STATES, eq("thread", &thread));
    assert_eq!((int_of(&summary, "unread"), int_of(&summary, "total")), (1, 1));

    let reply = message("o2@x", "Re: One", Some("o1@x"), &[], "two");
    let joined = fx.copy(&reply, &target_in(&fx.ann_box, SpecialFolder::Inbox, true), &meta("o2", T0 + 1)).await.expect("the reply");
    assert_eq!(fx.thread_of(&joined), thread);
    assert_eq!(fx.rows(STATES, eq("thread", &thread)).len(), 2, "one state row for each message");
    let summary = fx.one(THREAD_STATES, eq("thread", &thread));
    assert_eq!((int_of(&summary, "unread"), int_of(&summary, "total"), int_of(&summary, "latest_at")), (1, 2, T0 + 1));
    assert_eq!(fx.rows(THREAD_STATES, eq("mailbox", &fx.ann_box)).len(), 1, "one summary for each thread");
}

/// DS2 and D5: a draft is shared by the members of its mailbox: its state row is in Drafts and has no thread, and each
/// member reads the draft and its state row. The quota counts it. A received copy of the same bytes is not a duplicate of
/// the draft; a second draft of the same bytes is, by its author and by another member.
#[tokio::test]
async fn a_draft_is_shared_and_has_no_thread() {
    let fx = fixture().await;
    add_bob_to_ann(&fx);
    let raw = message("dr1@x", "Draft", None, &[], "a draft");
    let blob = fx.put(&raw).await;
    let drafts = target_in(&fx.ann_box, SpecialFolder::Drafts, true);
    let outcome = fx.copy_blob(&blob, &raw, &drafts, &draft_meta("dr1", &fx.ann, T0), &[]).expect("the draft");
    assert_eq!(outcome, CopyOutcome::Stored { message: test_id("dr1"), thread: None });
    let row = fx.get(MESSAGES, &test_id("dr1")).expect("the draft row");
    assert_eq!((row.get("thread"), text_of(&row, "direction")), (Some(&Value::Null), "draft"));
    let state = fx.one(STATES, eq("message", &test_id("dr1")));
    assert_eq!(state.get("thread"), Some(&Value::Null));
    assert_eq!(text_of(&state, "folder"), fx.specials(&fx.ann_box).drafts);
    assert_eq!(state.get("draft"), Some(&Value::Bool(true)), "the stored draft flag of a draft");
    assert!(fx.rows(THREADS, eq("mailbox", &fx.ann_box)).is_empty(), "a draft makes no thread");
    let mailbox = fx.mailbox(&fx.ann_box);
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (size_i64(&blob), 1));
    let state_id = text_of(&state, "id").to_string();
    for user in [&fx.ann, &fx.bob] {
        assert!(reads(&fx, user, MESSAGES, &test_id("dr1")), "each member reads the draft");
        assert!(reads(&fx, user, STATES, &state_id), "each member reads its state row");
    }

    let received = fx.copy(&raw, &inbox(&fx.ann_box), &meta("in1", T0 + 1)).await.expect("a received copy");
    assert!(matches!(&received, CopyOutcome::Stored { message, .. } if *message == test_id("in1")), "{received:?}");
    let again = fx.copy(&raw, &drafts, &draft_meta("dr2", &fx.ann, T0 + 2)).await.expect("the same draft again");
    assert_eq!(again, CopyOutcome::Duplicate { message: test_id("dr1") });
    let bobs = fx.copy(&raw, &drafts, &draft_meta("dr3", &fx.bob, T0 + 3)).await.expect("bob's draft");
    assert_eq!(bobs, CopyOutcome::Duplicate { message: test_id("dr1") }, "a draft of another member of the mailbox is a duplicate");
}

/// D5, the scope: a draft is a duplicate only of a draft of its own mailbox. A draft in bob's mailbox with the bytes of a
/// draft in ann's mailbox is stored, and does not answer with the id of ann's draft. The twin: a second draft of the same
/// bytes in ann's mailbox is a duplicate.
#[tokio::test]
async fn a_draft_in_another_mailbox_is_not_a_duplicate() {
    let fx = fixture().await;
    let raw = message("dm1@x", "Draft", None, &[], "a draft");
    let ann_drafts = target_in(&fx.ann_box, SpecialFolder::Drafts, true);
    let first = fx.copy(&raw, &ann_drafts, &draft_meta("dm1", &fx.ann, T0)).await.expect("ann's draft");
    assert_eq!(first, CopyOutcome::Stored { message: test_id("dm1"), thread: None });
    let bob_drafts = target_in(&fx.bob_box, SpecialFolder::Drafts, true);
    let other = fx.copy(&raw, &bob_drafts, &draft_meta("dm2", &fx.bob, T0 + 1)).await.expect("bob's draft");
    assert_eq!(other, CopyOutcome::Stored { message: test_id("dm2"), thread: None }, "a draft of another mailbox is stored");
    let again = fx.copy(&raw, &ann_drafts, &draft_meta("dm3", &fx.ann, T0 + 2)).await.expect("ann's draft again");
    assert_eq!(again, CopyOutcome::Duplicate { message: test_id("dm1") }, "the twin");
}

/// DS3: a draft writes no thread and no summary, also when it replies to a message of a thread.
#[tokio::test]
async fn a_draft_writes_no_summary() {
    let fx = fixture().await;
    let first = fx.copy(&message("p1@x", "Plan", None, &[], "one"), &inbox(&fx.ann_box), &meta("p1", T0)).await.expect("the copy");
    let thread = fx.thread_of(&first);
    let reply = message("p2@x", "Re: Plan", Some("p1@x"), &["p1@x"], "my answer");
    let drafts = target_in(&fx.ann_box, SpecialFolder::Drafts, true);
    let draft = fx.copy(&reply, &drafts, &draft_meta("p2", &fx.ann, T0 + 1)).await.expect("the draft");
    assert_eq!(draft, CopyOutcome::Stored { message: test_id("p2"), thread: None });
    let thread_row = fx.get(THREADS, &thread).expect("the thread");
    assert_eq!((int_of(&thread_row, "message_count"), int_of(&thread_row, "latest_at")), (1, T0), "the draft did not join");
    let summaries = fx.rows(THREAD_STATES, eq("mailbox", &fx.ann_box));
    assert_eq!(summaries.len(), 1, "no summary for the draft: {summaries:?}");
    assert_eq!((int_of(&summaries[0], "total"), int_of(&summaries[0], "unread")), (1, 1), "the draft is in no summary");
}

/// S3/S4 review item 2: a draft does not take part in the thread lookup. A received message M has the Message-ID X, and
/// a newer draft has the same Message-ID X. A reply with `In-Reply-To: X` joins the thread of M. The subject of the reply
/// has no prefix, so the subject step cannot find the thread: only the lookup of X can.
#[tokio::test]
async fn a_draft_with_the_same_message_id_does_not_take_a_reply() {
    let fx = fixture().await;
    let received = fx.copy(&message("x@x", "Plan", None, &[], "the plan"), &inbox(&fx.ann_box), &meta("t1", T0)).await.expect("M");
    let thread = fx.thread_of(&received);
    let drafts = target_in(&fx.ann_box, SpecialFolder::Drafts, true);
    let draft = message("x@x", "My notes", None, &[], "a draft with the same id");
    fx.copy(&draft, &drafts, &draft_meta("t2", &fx.ann, T0 + 1)).await.expect("the newer draft");
    let reply = message("r@x", "Answer", Some("x@x"), &[], "the answer");
    let outcome = fx.copy(&reply, &inbox(&fx.ann_box), &meta("t3", T0 + 2)).await.expect("the reply");
    assert_eq!(fx.thread_of(&outcome), thread, "the reply joins the thread of M, not a new thread");
}

/// DS4: a draft with no author, a draft that is not in Drafts and a copy in Drafts that is not a draft are refused, and
/// write nothing (the twin of each is DS2 and DS1).
#[tokio::test]
async fn a_draft_needs_its_author_and_drafts() {
    let fx = fixture().await;
    let drafts = target_in(&fx.ann_box, SpecialFolder::Drafts, true);
    let cases = [
        ("no author", drafts.clone(), CopyMeta { sent_by: None, ..draft_meta("n1", &fx.ann, T0) }),
        ("a draft in the inbox", inbox(&fx.ann_box), draft_meta("n2", &fx.ann, T0)),
        ("a received copy in Drafts", drafts, meta("n3", T0)),
    ];
    for (number, (case, target, copy_meta)) in cases.into_iter().enumerate() {
        let raw = message(&format!("n{number}@x"), "Refused", None, &[], case);
        let refused = fx.copy(&raw, &target, &copy_meta).await;
        assert!(matches!(refused, Err(StoreError::Draft)), "{case}: {refused:?}");
        assert!(fx.get(MESSAGES, &copy_meta.id).is_none(), "{case}: no row");
    }
    let mailbox = fx.mailbox(&fx.ann_box);
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (0, 0), "nothing was counted");
}

/// DS5: the effect of a delete (not who may delete: the caller checks that before it calls `delete_message`). The
/// message goes for each member and the quota is free at once; the summary of the thread is computed again from the
/// rows that stay (with bob's flag, an ordinary write of bob). A draft delete frees its bytes and touches no thread.
#[tokio::test]
async fn a_delete_removes_the_message_for_each_member_and_frees_the_quota() {
    let fx = fixture().await;
    add_bob_to_ann(&fx);
    let first_raw = message("q1@x", "Shared", None, &[], "first");
    let first = fx.put(&first_raw).await;
    let thread = fx.thread_of(&fx.copy_blob(&first, &first_raw, &inbox(&fx.ann_box), &meta("q1", T0), &[]).expect("the first"));
    let second = message("q2@x", "Re: Shared", Some("q1@x"), &[], "second, a longer body");
    fx.copy(&second, &inbox(&fx.ann_box), &meta("q2", T0 + 1)).await.expect("the second");
    let state = text_of(&fx.one(STATES, eq("message", &test_id("q1"))), "id").to_string();
    fx.h.as_user(&fx.bob).update(STATES, &state, row(&[("flagged", Value::Bool(true))]), None).expect("bob flags the first");

    // Bob expunges the second message; the caller checked his right, the store deletes it for each member.
    delete_message(&fx.system(), &test_id("q2"), &fx.bob).expect("the delete");
    for user in [&fx.ann, &fx.bob] {
        assert!(!reads(&fx, user, MESSAGES, &test_id("q2")), "the message is gone for each member");
    }
    assert!(fx.rows(STATES, eq("message", &test_id("q2"))).is_empty());
    let mailbox = fx.mailbox(&fx.ann_box);
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (size_i64(&first), 1), "the quota is free at once");
    let summary = fx.one(THREAD_STATES, eq("thread", &thread));
    let counts = (int_of(&summary, "total"), int_of(&summary, "unread"), int_of(&summary, "flagged"), int_of(&summary, "latest_at"));
    assert_eq!(counts, (1, 1, 1, T0), "the summary of the rows that stay");

    let draft_raw = message("q3@x", "Draft", None, &[], "a draft");
    let drafts = target_in(&fx.ann_box, SpecialFolder::Drafts, true);
    fx.copy(&draft_raw, &drafts, &draft_meta("q3", &fx.bob, T0 + 2)).await.expect("bob's draft");
    assert!(int_of(&fx.mailbox(&fx.ann_box), "used_bytes") > size_i64(&first));
    delete_message(&fx.system(), &test_id("q3"), &fx.bob).expect("the draft delete");
    let mailbox = fx.mailbox(&fx.ann_box);
    assert_eq!((int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count")), (size_i64(&first), 1), "the draft bytes are free");
    assert_eq!(fx.one(THREAD_STATES, eq("thread", &thread)), summary, "a draft delete changes no summary");
}

/// DS6 and D7: on each store path (a delivery, a Sent copy, a draft) the state row has no thread exactly when its message
/// is a draft (`thread` null is the draft marker of a state row).
#[tokio::test]
async fn a_state_has_no_thread_exactly_for_a_draft() {
    let fx = fixture().await;
    let received = fx.copy(&message("v1@x", "In", None, &[], "in"), &inbox(&fx.ann_box), &meta("v1", T0)).await;
    assert!(matches!(received, Ok(CopyOutcome::Stored { .. })), "{received:?}");
    let sent_meta = CopyMeta { direction: Direction::Out, sent_by: Some(fx.ann.clone()), auth: None, ..meta("v2", T0 + 1) };
    let sent = target_in(&fx.ann_box, SpecialFolder::Sent, true);
    fx.copy(&message("v2@x", "Out", None, &[], "out"), &sent, &sent_meta).await.expect("the Sent copy");
    let drafts = target_in(&fx.ann_box, SpecialFolder::Drafts, true);
    fx.copy(&message("v3@x", "Draft", None, &[], "draft"), &drafts, &draft_meta("v3", &fx.ann, T0 + 2)).await.expect("the draft");

    let states = fx.rows(STATES, eq("mailbox", &fx.ann_box));
    assert_eq!(states.len(), 3, "a state row for each path: {states:?}");
    let no_thread: BTreeSet<String> = states
        .iter()
        .filter(|state| state.get("thread") == Some(&Value::Null))
        .map(|state| text_of(state, "message").to_string())
        .collect();
    let drafts: BTreeSet<String> =
        fx.rows(MESSAGES, eq("direction", "draft")).iter().map(|message| text_of(message, "id").to_string()).collect();
    assert_eq!(no_thread, drafts, "the state rows with no thread are those of the drafts");
    assert_eq!(drafts, BTreeSet::from([test_id("v3")]), "the one draft");
}

/// The thread row of `thread`.
fn thread_row(fx: &Fx, thread: &str) -> Row {
    fx.get(THREADS, thread).expect("the thread row")
}

/// G221-1 (rulings 17, 18): a thread row has the subject of its newest message and the senders with their names; the
/// grouping key `subject` does not change. The twin: an older copy changes neither the newest subject nor a sender that
/// the thread has.
#[tokio::test]
async fn a_thread_has_the_newest_subject_and_the_sender_names() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let first = fx.copy(&message_from("t1@x", "Budget", None, "Ann <ann@example.test>", "one"), &target, &meta("t1", T0)).await;
    let thread = fx.thread_of(&first.expect("the first"));
    let reply = message_from("t2@x", "Re: Budget plan", Some("t1@x"), "Bob Builder <bob@example.test>", "two");
    assert_eq!(fx.thread_of(&fx.copy(&reply, &target, &meta("t2", T0 + MINUTE_MS)).await.expect("the reply")), thread);
    let row = thread_row(&fx, &thread);
    assert_eq!(text_of(&row, "subject"), "budget", "the grouping key is unchanged");
    assert_eq!(text_of(&row, "latest_subject"), "Re: Budget plan");
    let both = serde_json::json!([
        {"address": "ann@example.test", "name": "Ann"},
        {"address": "bob@example.test", "name": "Bob Builder"},
    ]);
    assert_eq!(senders_of(&row), both);

    let old = message_from("t3@x", "Re: Budget (old)", Some("t1@x"), "Ann <ann@example.test>", "three");
    assert_eq!(fx.thread_of(&fx.copy(&old, &target, &meta("t3", T0 - MINUTE_MS)).await.expect("the old copy")), thread);
    let row = thread_row(&fx, &thread);
    assert_eq!(text_of(&row, "latest_subject"), "Re: Budget plan", "an older copy is not the newest");
    assert_eq!(senders_of(&row), both, "a sender that the thread has is not added again");
    assert_eq!(int_of(&row, "message_count"), 3);
}

/// G221-2 (ruling 17): the name of a sender is the first non-empty name that the thread has for the address; a message
/// with no name gives `""`, and a later name does not replace the first one.
#[tokio::test]
async fn a_sender_name_is_the_first_one_the_thread_has() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let first = fx.copy(&message_from("n1@x", "Cats", None, "cat@example.test", "one"), &target, &meta("n1", T0)).await;
    let thread = fx.thread_of(&first.expect("the first"));
    assert_eq!(senders_of(&thread_row(&fx, &thread)), serde_json::json!([{"address": "cat@example.test", "name": ""}]));

    let named = message_from("n2@x", "Re: Cats", Some("n1@x"), "Cat Lee <cat@example.test>", "two");
    fx.copy(&named, &target, &meta("n2", T0 + MINUTE_MS)).await.expect("the named copy");
    assert_eq!(senders_of(&thread_row(&fx, &thread)), serde_json::json!([{"address": "cat@example.test", "name": "Cat Lee"}]));

    let renamed = message_from("n3@x", "Re: Cats", Some("n1@x"), "Catherine <cat@example.test>", "three");
    fx.copy(&renamed, &target, &meta("n3", T0 + 2 * MINUTE_MS)).await.expect("the renamed copy");
    let row = thread_row(&fx, &thread);
    assert_eq!(senders_of(&row), serde_json::json!([{"address": "cat@example.test", "name": "Cat Lee"}]), "the first name wins");
    assert_eq!(int_of(&row, "message_count"), 3);
}

/// G221-2, a bad stored value: only the server writes `senders`, so a value that is not an array of `{address, name}`
/// objects is a bug; the next copy starts the list from empty (and logs `mail_thread_senders_bad`) and still commits.
#[tokio::test]
async fn a_bad_stored_senders_value_is_written_again() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let first = fx.copy(&message_from("b1@x", "Bad", None, "Ann <ann@example.test>", "one"), &target, &meta("b1", T0)).await;
    let thread = fx.thread_of(&first.expect("the first"));
    let bad = row(&[("senders", Value::Json(serde_json::json!([{"address": 7}])))]);
    fx.system().update(THREADS, &thread, bad, None).expect("a bad value that the server wrote");

    let reply = message_from("b2@x", "Re: Bad", Some("b1@x"), "Bob Builder <bob@example.test>", "two");
    fx.copy(&reply, &target, &meta("b2", T0 + MINUTE_MS)).await.expect("the copy commits");
    let row = thread_row(&fx, &thread);
    assert_eq!(senders_of(&row), serde_json::json!([{"address": "bob@example.test", "name": "Bob Builder"}]));
    assert_eq!(int_of(&row, "message_count"), 2);
}

/// G221-3 (ruling 17): `senders` has at most 10 entries, the same addresses as `participants`, and each name has at most
/// 100 characters. The twin: a subject of 1,000 characters is kept whole in `latest_subject`.
#[tokio::test]
async fn the_senders_are_bounded() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let long_name = "x".repeat(150);
    let mut thread = String::new();
    for n in 0..12_i64 {
        let reply = (n > 0).then_some("s0@x");
        let raw = message_from(&format!("s{n}@x"), "Many", reply, &format!("{long_name} <s{n}@example.test>"), "body");
        let outcome = fx.copy(&raw, &target, &meta(&format!("s{n}"), T0 + n * MINUTE_MS)).await.expect("the copy");
        thread = fx.thread_of(&outcome);
    }
    let row = thread_row(&fx, &thread);
    assert_eq!(int_of(&row, "message_count"), 12);
    let expected: Vec<String> = (0..10).map(|n| format!("s{n}@example.test")).collect();
    assert_eq!(sender_addresses(&row), expected, "the first 10 senders");
    let senders = senders_of(&row);
    for entry in senders.as_array().expect("an array") {
        assert_eq!(entry["name"].as_str().expect("a name").chars().count(), 100, "{entry}");
    }
    assert_eq!(text_of(&row, "participants"), expected.join(", "));

    let subject = format!("Long subject {}", "q".repeat(1_000 - 13));
    assert_eq!(subject.chars().count(), 1_000);
    let long = fx.copy(&message("l1@x", &subject, None, &[], "long"), &target, &meta("l1", T0)).await.expect("the long copy");
    assert_eq!(text_of(&thread_row(&fx, &fx.thread_of(&long)), "latest_subject"), subject);
}

/// G221-4 (ruling 18): a delete computes `latest_subject` again from the newest message that stays, and `senders` and
/// `participants` from the messages that stay, in the order of (`received_at`, `id`).
#[tokio::test]
async fn a_delete_computes_the_subject_and_the_senders_again() {
    let fx = fixture().await;
    let target = inbox(&fx.ann_box);
    let ann = serde_json::json!({"address": "ann@example.test", "name": "Ann"});
    let bob = serde_json::json!({"address": "bob@example.test", "name": "Bob Builder"});
    let copy = |id: &'static str, subject: &'static str, reply: Option<&'static str>, from: &'static str, at: i64| {
        let target = target.clone();
        let fx = &fx;
        async move {
            let raw = message_from(&format!("{id}@x"), subject, reply, from, id);
            fx.thread_of(&fx.copy(&raw, &target, &meta(id, at)).await.expect("the copy"))
        }
    };

    let x = copy("x1", "Budget", None, "Ann <ann@example.test>", T0).await;
    copy("x2", "Re: Budget", Some("x1@x"), "Bob Builder <bob@example.test>", T0 + MINUTE_MS).await;
    delete_message(&fx.system(), &test_id("x2"), &fx.ann).expect("the delete of the newest");
    let row = thread_row(&fx, &x);
    assert_eq!(text_of(&row, "latest_subject"), "Budget");
    assert_eq!(senders_of(&row), serde_json::json!([ann]));
    assert_eq!(text_of(&row, "participants"), "ann@example.test");

    let y = copy("y1", "Budget", None, "Ann <ann@example.test>", T0).await;
    copy("y2", "Re: Budget", Some("y1@x"), "Bob Builder <bob@example.test>", T0 + MINUTE_MS).await;
    delete_message(&fx.system(), &test_id("y1"), &fx.ann).expect("the delete of the older");
    let row = thread_row(&fx, &y);
    assert_eq!(text_of(&row, "latest_subject"), "Re: Budget");
    assert_eq!(senders_of(&row), serde_json::json!([bob]));
    assert_eq!(text_of(&row, "participants"), "bob@example.test");

    let z = copy("z1", "Order", None, "Ann <ann@example.test>", T0).await;
    copy("z3", "Re: Order", Some("z1@x"), "Cat <cat@example.test>", T0 + 2 * MINUTE_MS).await;
    copy("z2", "Re: Order", Some("z1@x"), "Bob Builder <bob@example.test>", T0 + MINUTE_MS).await;
    let before = thread_row(&fx, &z);
    assert_eq!(sender_addresses(&before), ["ann@example.test", "cat@example.test", "bob@example.test"], "a copy appends");
    delete_message(&fx.system(), &test_id("z3"), &fx.ann).expect("the delete of z3");
    let row = thread_row(&fx, &z);
    assert_eq!(sender_addresses(&row), ["ann@example.test", "bob@example.test"], "the order of received_at");
    assert_eq!(text_of(&row, "participants"), "ann@example.test, bob@example.test");
    assert_eq!(text_of(&row, "latest_subject"), "Re: Order");
}

/// G221-5 (ruling 16): a draft is in no thread, so a draft that replies in a thread changes none of the fields of the
/// list row of the thread, and not its `_version`.
#[tokio::test]
async fn a_draft_changes_no_thread_list_field() {
    let fx = fixture().await;
    add_bob_to_ann(&fx);
    let first = message_from("d1@x", "Budget", None, "Ann <ann@example.test>", "one");
    let thread = fx.thread_of(&fx.copy(&first, &inbox(&fx.ann_box), &meta("d1", T0)).await.expect("the first"));
    let before = thread_row(&fx, &thread);

    let raw = message_from("d2@x", "Re: Budget secret", Some("d1@x"), "Bob Builder <bob@example.test>", "a draft");
    let drafts = target_in(&fx.ann_box, SpecialFolder::Drafts, true);
    let outcome = fx.copy(&raw, &drafts, &draft_meta("d2", &fx.bob, T0 + MINUTE_MS)).await.expect("the draft");
    assert_eq!(outcome, CopyOutcome::Stored { message: test_id("d2"), thread: None });
    let after = thread_row(&fx, &thread);
    for field in ["latest_subject", "senders", "participants", "_version"] {
        assert_eq!(after.get(field), before.get(field), "{field}");
    }
    assert_eq!(text_of(&after, "latest_subject"), "Budget");
}
