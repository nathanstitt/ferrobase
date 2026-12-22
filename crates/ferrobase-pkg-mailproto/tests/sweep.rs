//! The sweep of orphan drafts (plan mail-2, task S5; ruling F3 of the S2 review): a reconcile run deletes each draft
//! whose author is not a writer (`owner` or `member`) of its mailbox, and each draft with no author (`sent_by` null). It
//! deletes through `delete_message`, so the quota is free at once. It never deletes a message that is not a draft.
//!
//! Each test starts a `MailHarness` with the users `ann`, `bob`, `cat` and `dan` (core members) and the shared mailbox
//! `support` with a direct `members` row of each: `ann` an `owner`, the others `member`. The start reconcile makes the
//! special folders of `support`. The messages are stored with `store_copy`, as the delivery and the drafts routes do.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Each "deleted" case has a twin that keeps the row.
use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use ferrobase_data::{Authority, CollectionName, Expr, Op, Row, Scalar, Value, test_id};
use ferrobase_packages::package_data::{PackageData, PackageFiles};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::reconcile::{ReconcileReason, reconcile};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;
use ferrobase_pkg_mailproto::{MailInstance, MailSettings};

const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const MESSAGES: &str = "mailproto/messages";
const STATES: &str = "mailproto/states";

const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };
const LIMIT: u64 = 26_214_400;
const T0: i64 = 1_800_000_000_000;

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn eq(name: &str, value: &str) -> Expr {
    Expr::Eq(Box::new(Expr::Field(name.into())), Box::new(Expr::Value(Scalar::Text(value.into()))))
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

/// A small message with the Message-ID `<id@x>` and a body of `body`.
fn message(id: &str, body: &str) -> Vec<u8> {
    format!(
        "Message-ID: <{id}@x>\r\nDate: Tue, 15 Dec 2026 10:00:00 +0000\r\nFrom: Ann <ann@example.test>\r\nTo: s@example.test\r\nSubject: {id}\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

struct Fx {
    h: MailHarness,
    inst: Arc<MailInstance>,
    settings: MailSettings,
    files: PackageFiles,
    ids: ClockIds,
    ann: String,
    bob: String,
    cat: String,
    dan: String,
    support: String,
}

impl Fx {
    fn system(&self) -> PackageData {
        self.h.system()
    }

    /// The `members` row in `support` of the user with the name `name`.
    fn member_row(name: &str) -> String {
        test_id(&format!("m-{name}"))
    }

    async fn run(&self) {
        reconcile(&self.inst, ReconcileReason::Hourly).await.expect("the hourly run");
    }

    /// Stores the message `id` in `support` with `direction`, `sent_by` and `folder`; gives its size.
    async fn store(&self, id: &str, direction: Direction, sent_by: Option<&str>, folder: SpecialFolder) -> i64 {
        let raw = message(id, &format!("the text of {id}"));
        let blob = put_raw(&self.files, None, RawSource::Bytes(Bytes::copy_from_slice(&raw)), LIMIT).await.expect("the blob");
        let meta = CopyMeta {
            id: test_id(id),
            direction,
            verdict: Verdict::Accept,
            score: 0.0,
            reasons: Vec::new(),
            auth: None,
            envelope_from: None,
            sent_by: sent_by.map(str::to_string),
            received_at: T0,
            quota: QuotaMode::Grace,
        };
        let target =
            CopyTarget { mailbox: self.support.clone(), delivered_to: None, state: StateTarget { folder, seen: true, flagged: false } };
        let system = self.system();
        let store = Store { data: &system, files: &self.files, settings: &self.settings, ids: &self.ids };
        let outcome = store_copy(store, &blob, &parse_message(&raw, &LIMITS), &target, &meta, &[]).expect("the copy");
        assert!(matches!(&outcome, CopyOutcome::Stored { message, .. } if *message == test_id(id)), "{outcome:?}");
        i64::try_from(blob.size).expect("a small blob")
    }

    async fn draft(&self, id: &str, author: &str) -> i64 {
        self.store(id, Direction::Draft, Some(author), SpecialFolder::Drafts).await
    }

    /// The ids of the messages of `support`.
    fn messages(&self) -> BTreeSet<String> {
        let rows = self.system().find(MESSAGES, Some(&eq("mailbox", &self.support)), &[], None).expect("the messages");
        rows.iter().map(|row| text_of(row, "id").to_string()).collect()
    }

    /// True when the message `id` and its state row exist.
    fn kept(&self, id: &str) -> bool {
        let message = self.system().get(MESSAGES, &test_id(id)).expect("the read").is_some();
        let state = !self.system().find(STATES, Some(&eq("message", &test_id(id))), &[], None).expect("the states").is_empty();
        assert_eq!(message, state, "the message {id} and its state row go together");
        message
    }

    /// (`used_bytes`, `message_count`) of `support`.
    fn counters(&self) -> (i64, i64) {
        let mailbox = self.system().get(MAILBOXES, &self.support).expect("the read").expect("the mailbox");
        (int_of(&mailbox, "used_bytes"), int_of(&mailbox, "message_count"))
    }

    /// Removes the `members` row of the user with the name `name`.
    fn remove_member(&self, name: &str) {
        let id = Fx::member_row(name);
        let found = self.system().get(MEMBERS, &id).expect("the read").expect("the member row");
        self.system().delete(MEMBERS, &id, Some(int_of(&found, "_version"))).expect("the member row goes");
    }

    /// Sets the role of the `members` row of the user with the name `name`.
    fn set_role(&self, name: &str, role: &str) {
        let id = Fx::member_row(name);
        let found = self.system().get(MEMBERS, &id).expect("the read").expect("the member row");
        self.system().update(MEMBERS, &id, row(&[("role", text(role))]), Some(int_of(&found, "_version"))).expect("the role");
    }

    fn delete_user(&self, user: &str) {
        let collection = CollectionName::parse("users").expect("the users collection");
        self.h.database().write_as(&Authority::Full, vec![Op::Delete { collection, id: user.to_string().into() }]).expect("the delete");
    }
}

async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    h.clock().set(T0);
    let inst = MailInstance::of_context(h.cx()).expect("an instance");
    let settings = MailSettings::from_context(h.cx()).expect("the settings");
    let files = h.cx().files().expect("the files service");
    let ids = ClockIds::new(h.cx().clock());
    let fx = Fx {
        ann: h.make_user("ann", "member"),
        bob: h.make_user("bob", "member"),
        cat: h.make_user("cat", "member"),
        dan: h.make_user("dan", "member"),
        h,
        inst,
        settings,
        files,
        ids,
        support: test_id("support"),
    };
    let system = fx.system();
    system.insert(MAILBOXES, row(&[("id", text(&fx.support)), ("kind", text("shared")), ("name", text("support"))])).expect("support");
    for (name, user, role) in
        [("ann", &fx.ann, "owner"), ("bob", &fx.bob, "member"), ("cat", &fx.cat, "member"), ("dan", &fx.dan, "member")]
    {
        let fields = [("id", text(&Fx::member_row(name))), ("mailbox", text(&fx.support)), ("user", text(user)), ("role", text(role))];
        system.insert(MEMBERS, row(&fields)).expect("a member row");
    }
    reconcile(&fx.inst, ReconcileReason::Start).await.expect("the start run");
    fx
}

/// FS3: the draft of an author who left the mailbox is deleted at the hourly run, with its state row, and its bytes
/// leave the quota at once. The twin: before bob leaves, the run keeps his draft.
#[tokio::test]
async fn the_draft_of_an_author_who_left_is_deleted() {
    let fx = fixture().await;
    let ann_size = fx.draft("d-ann", &fx.ann).await;
    let bob_size = fx.draft("d-bob", &fx.bob).await;
    fx.run().await;
    assert!(fx.kept("d-bob"), "the twin: bob is a member, so his draft stays");
    assert_eq!(fx.counters(), (ann_size + bob_size, 2));

    fx.remove_member("bob");
    fx.run().await;
    assert!(!fx.kept("d-bob"), "the draft of bob, who left, is deleted");
    assert!(fx.kept("d-ann"), "the draft of ann, an owner, stays");
    assert_eq!(fx.counters(), (ann_size, 1), "the quota is free at once");
}

/// FS3b (ruling F3): the draft of an author who became a `reader` is deleted: a reader cannot write. The twin: as a
/// `member`, cat keeps the draft.
#[tokio::test]
async fn the_draft_of_an_author_who_became_a_reader_is_deleted() {
    let fx = fixture().await;
    fx.draft("d-cat", &fx.cat).await;
    fx.run().await;
    assert!(fx.kept("d-cat"), "the twin: cat is a member");
    fx.set_role("cat", "reader");
    fx.run().await;
    assert!(!fx.kept("d-cat"), "the draft of a reader author is deleted");
    assert_eq!(fx.counters(), (0, 0));
}

/// A draft with no author (the user was deleted: `sent_by` is set to null, and the state row goes with the user) is
/// deleted. The twin: before the delete of dan, the run keeps it.
#[tokio::test]
async fn a_draft_with_no_author_is_deleted() {
    let fx = fixture().await;
    fx.draft("d-dan", &fx.dan).await;
    fx.run().await;
    assert!(fx.kept("d-dan"), "the twin: dan is a member");
    fx.delete_user(&fx.dan);
    let orphan = fx.system().get(MESSAGES, &test_id("d-dan")).expect("the read").expect("the draft stays after the user delete");
    assert_eq!(orphan.get("sent_by"), Some(&Value::Null), "the delete of the user cleared sent_by");
    fx.run().await;
    assert!(fx.system().get(MESSAGES, &test_id("d-dan")).expect("the read").is_none(), "the draft with no author is deleted");
    assert_eq!(fx.counters(), (0, 0));
}

/// FS4 and security T-S5: the sweep deletes only drafts. The draft of a writer stays. A sent copy (`out`) of an author who
/// left, a sent copy whose author was deleted, and a received copy (`in`) all stay: each kept row is asserted by its
/// `direction`.
#[tokio::test]
async fn the_sweep_deletes_only_drafts() {
    let fx = fixture().await;
    fx.draft("d-ann", &fx.ann).await;
    fx.draft("d-bob", &fx.bob).await;
    fx.store("o-bob", Direction::Out, Some(&fx.bob), SpecialFolder::Sent).await;
    fx.store("o-dan", Direction::Out, Some(&fx.dan), SpecialFolder::Sent).await;
    fx.store("i-1", Direction::In, None, SpecialFolder::Inbox).await;
    fx.remove_member("bob");
    fx.delete_user(&fx.dan);
    fx.run().await;

    let left = fx.messages();
    let expected: BTreeSet<String> = ["d-ann", "o-bob", "o-dan", "i-1"].iter().map(|id| test_id(id)).collect();
    assert_eq!(left, expected, "only the draft of bob is deleted");
    let directions: BTreeSet<(String, String)> = left
        .iter()
        .map(|id| {
            let found = fx.system().get(MESSAGES, id).expect("the read").expect("the message");
            (id.clone(), text_of(&found, "direction").to_string())
        })
        .collect();
    let kept: BTreeSet<(String, String)> = [("d-ann", "draft"), ("o-bob", "out"), ("o-dan", "out"), ("i-1", "in")]
        .iter()
        .map(|(id, dir)| (test_id(id), dir.to_string()))
        .collect();
    assert_eq!(directions, kept, "each message that is not a draft stays, with its direction");
}
