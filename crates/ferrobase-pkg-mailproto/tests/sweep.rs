//! The sweep of orphan drafts (plan mail-2, task S5; ruling F3 of the S2 review): a `Start` or `Hourly` reconcile run
//! deletes each draft whose author is not a writer (`owner` or `member`, directly or by a group) of its mailbox, and
//! each draft with no author (`sent_by` null). It deletes through `delete_draft`, so the quota is free at once. It never
//! deletes a message that is not a draft, or a draft that changed after its read.
//!
//! Each test starts a `MailHarness` with the users `ann`, `bob`, `cat` and `dan` (core members) and the shared mailbox
//! `support` with a direct `members` row of each: `ann` an `owner`, the others `member`. The start reconcile makes the
//! special folders of `support`. The messages are stored with `store_copy`, as the delivery and the drafts routes do.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each "deleted" case has a twin that keeps the row.
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::{Authority, CollectionName, Expr, Op, Row, Scalar, Value, test_id};
use ferrobase_packages::package_data::{PackageData, PackageFiles};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::reconcile::{ReconcileReason, reconcile};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{
    CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, StoreError, delete_draft, store_copy,
};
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
/// The one time bound of a test, on a failure path only.
const HANG_GUARD: Duration = Duration::from_secs(60);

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

    /// The core delete of `user` (core spec 6a): the row stays in the state "deleted", and `sent_by` keeps its id.
    async fn delete_user(&self, user: &str) {
        self.h.delete_user(user).await;
    }

    /// The removal of the row of `user`, as a seed does it (the delete, then the purge): `sent_by` is set to null, and the
    /// state rows of the user go with the row.
    async fn purge_user(&self, user: &str) {
        self.h.purge_user(user).await;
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

/// A draft with no author (the row of the user was purged, as a seed does: `sent_by` is set to null, and the state row
/// goes with the user) is deleted. The twin: before the purge of dan, the run keeps it.
#[tokio::test]
async fn a_draft_with_no_author_is_deleted() {
    let fx = fixture().await;
    fx.draft("d-dan", &fx.dan).await;
    fx.run().await;
    assert!(fx.kept("d-dan"), "the twin: dan is a member");
    fx.purge_user(&fx.dan).await;
    let orphan = fx.system().get(MESSAGES, &test_id("d-dan")).expect("the read").expect("the draft stays after the purge");
    assert_eq!(orphan.get("sent_by"), Some(&Value::Null), "the purge of the user cleared sent_by");
    fx.run().await;
    assert!(fx.system().get(MESSAGES, &test_id("d-dan")).expect("the read").is_none(), "the draft with no author is deleted");
    assert_eq!(fx.counters(), (0, 0));
}

/// Core spec 6a: a deleted user is not a writer, although the `members` row of the user stays. The run deletes the
/// draft of the deleted author dan (`sent_by` still names dan) with its state row, and the quota is free at once. The
/// twin: before the delete of dan, the run keeps the draft; the draft of ann, a live owner, stays.
#[tokio::test]
async fn the_draft_of_a_deleted_author_is_deleted() {
    let fx = fixture().await;
    let ann_size = fx.draft("d-ann", &fx.ann).await;
    fx.draft("d-dan", &fx.dan).await;
    fx.run().await;
    assert!(fx.kept("d-dan"), "the twin: dan is a member");
    fx.delete_user(&fx.dan).await;
    let draft = fx.system().get(MESSAGES, &test_id("d-dan")).expect("the read").expect("the draft stays after the user delete");
    assert_eq!(draft.get("sent_by"), Some(&text(&fx.dan)), "the delete keeps sent_by");
    assert!(fx.system().get(MEMBERS, &Fx::member_row("dan")).expect("the read").is_some(), "the member row of dan stays");
    fx.run().await;
    assert!(!fx.kept("d-dan"), "the draft of the deleted author is deleted");
    assert!(fx.kept("d-ann"), "the draft of ann stays");
    assert_eq!(fx.counters(), (ann_size, 1), "the quota is free at once");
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
    fx.delete_user(&fx.dan).await;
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

/// Sweep fix (a): the sweep runs only at a `Start` and an `Hourly` run. A run that the follow starts (`Changes`) and a
/// run of the route (`Route`) keep the draft of an author who left, so a remove and a re-add in a short time do not cost
/// the draft. The twins: a `Start` run and an `Hourly` run delete such a draft.
#[tokio::test]
async fn only_a_start_or_an_hourly_run_sweeps() {
    let fx = fixture().await;
    fx.draft("d-bob", &fx.bob).await;
    fx.draft("d-cat", &fx.cat).await;
    fx.remove_member("bob");
    fx.remove_member("cat");
    for reason in [ReconcileReason::Changes, ReconcileReason::Route] {
        let count = reconcile(&fx.inst, reason.clone()).await.expect("the run");
        assert_eq!(count.drafts, 0, "{reason:?}");
        assert!(fx.kept("d-bob") && fx.kept("d-cat"), "a {reason:?} run does not sweep");
    }
    let count = reconcile(&fx.inst, ReconcileReason::Start).await.expect("the start run");
    assert_eq!(count.drafts, 2, "the start run sweeps");
    assert!(!fx.kept("d-bob") && !fx.kept("d-cat"));

    fx.draft("d-dan", &fx.dan).await;
    fx.remove_member("dan");
    reconcile(&fx.inst, ReconcileReason::Changes).await.expect("the follow run");
    assert!(fx.kept("d-dan"), "a follow run does not sweep");
    let count = reconcile(&fx.inst, ReconcileReason::Hourly).await.expect("the hourly run");
    assert_eq!(count.drafts, 1, "the hourly run sweeps");
    assert!(!fx.kept("d-dan"));
}

/// Sweep fix (b): the sweep reads the writers of the mailbox again just before each delete. The seam runs after the
/// first read of the writers and before the delete: it gives bob his `member` row again, so his draft stays. The twin:
/// with the same seam, the same run deletes the draft of cat, who is not back.
#[tokio::test]
async fn an_author_who_is_back_before_the_delete_keeps_the_draft() {
    let fx = fixture().await;
    fx.draft("d-bob", &fx.bob).await;
    fx.draft("d-cat", &fx.cat).await;
    fx.remove_member("bob");
    fx.remove_member("cat");
    let (system, support, bob, draft) = (fx.system(), fx.support.clone(), fx.bob.clone(), test_id("d-bob"));
    fx.inst.reconcile_gate().set_sweep_hook(Arc::new(move |id: &str| {
        if id == draft {
            let fields =
                [("id", text(&test_id("m-bob-again"))), ("mailbox", text(&support)), ("user", text(&bob)), ("role", text("member"))];
            system.insert(MEMBERS, row(&fields)).expect("bob is a member again");
        }
    }));
    fx.run().await;
    assert!(fx.kept("d-bob"), "bob is a writer again before the delete");
    assert!(!fx.kept("d-cat"), "the twin: cat is not back");
}

/// Sweep fix 2: an author who is a `member` through a core group keeps the draft. The twin: when the author leaves the
/// group, the draft is deleted.
#[tokio::test]
async fn an_author_who_is_a_member_by_a_group_keeps_the_draft() {
    let fx = fixture().await;
    let eve = fx.h.make_user("eve", "member");
    let team = fx.h.make_group("team", &[&eve]);
    let fields = [("id", text(&test_id("m-team"))), ("mailbox", text(&fx.support)), ("group_id", text(&team)), ("role", text("member"))];
    fx.system().insert(MEMBERS, row(&fields)).expect("the group row");
    fx.draft("d-eve", &eve).await;
    fx.run().await;
    assert!(fx.kept("d-eve"), "eve is a member by the group");

    let group_members = CollectionName::parse("group_members").expect("core");
    fx.h.database()
        .write_as(&Authority::Full, vec![Op::Delete { collection: group_members, id: test_id("team-0").into() }])
        .expect("eve leaves the group");
    fx.run().await;
    assert!(!fx.kept("d-eve"), "the draft of eve, who left the group, is deleted");
}

/// Sweep fix (c): the delete of the sweep refuses a row that is not a draft, and a draft whose `_version` is not the one
/// that the sweep read. Each refused row stays. The twin: the draft with its current `_version` is deleted.
#[tokio::test]
async fn the_sweep_delete_refuses_a_changed_row() {
    let fx = fixture().await;
    fx.store("i-1", Direction::In, None, SpecialFolder::Inbox).await;
    fx.draft("d-bob", &fx.bob).await;
    let version = |id: &str| int_of(&fx.system().get(MESSAGES, &test_id(id)).expect("the read").expect("the row"), "_version");

    let refused = delete_draft(&fx.system(), &test_id("i-1"), version("i-1"));
    assert!(matches!(refused, Err(StoreError::DraftChanged)), "a received message: {refused:?}");
    assert!(fx.kept("i-1"));

    let read = version("d-bob");
    let changed = row(&[("snippet", text("a new snippet"))]);
    fx.system().update(MESSAGES, &test_id("d-bob"), changed, Some(read)).expect("the draft changes");
    let refused = delete_draft(&fx.system(), &test_id("d-bob"), read);
    assert!(matches!(refused, Err(StoreError::DraftChanged)), "a stale _version: {refused:?}");
    assert!(fx.kept("d-bob"));

    delete_draft(&fx.system(), &test_id("d-bob"), version("d-bob")).expect("the twin: the current _version");
    assert!(!fx.kept("d-bob"));
}

/// A draft that changes between the read of the sweep and its delete stays (`DraftChanged`), and the sweep writes one
/// `info` line `mail_draft_sweep_changed` with the id of the draft. The twin: the next run deletes the draft and writes
/// no such line.
#[tokio::test]
async fn a_draft_that_changes_before_the_delete_is_logged_and_kept() {
    let fx = fixture().await;
    fx.draft("d-bob", &fx.bob).await;
    fx.remove_member("bob");
    let (system, draft) = (fx.system(), test_id("d-bob"));
    let changed = Arc::new(AtomicUsize::new(0));
    let hook_changed = Arc::clone(&changed);
    fx.inst.reconcile_gate().set_sweep_hook(Arc::new(move |id: &str| {
        if id == draft && hook_changed.fetch_add(1, Ordering::SeqCst) == 0 {
            let found = system.get(MESSAGES, &draft).expect("the read").expect("the draft");
            let fields = row(&[("snippet", text("a new snippet"))]);
            system.update(MESSAGES, &draft, fields, Some(int_of(&found, "_version"))).expect("the draft changes");
        }
    }));

    let (log, count) = ferrobase_testlog::capture_async(reconcile(&fx.inst, ReconcileReason::Hourly)).await;
    let count = count.expect("the hourly run");
    assert_eq!(count.drafts, 0, "the changed draft is not deleted: {count:?}");
    assert!(fx.kept("d-bob"), "the changed draft stays");
    assert!(!log.events.is_empty(), "the capture holds the events of the run");
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("mail_draft_sweep_changed")).collect();
    assert_eq!(lines.len(), 1, "{:?}", log.events);
    assert_eq!(lines[0].level, tracing::Level::INFO);
    assert_eq!(lines[0].field("id"), Some(test_id("d-bob").as_str()));

    let (log, count) = ferrobase_testlog::capture_async(reconcile(&fx.inst, ReconcileReason::Hourly)).await;
    assert_eq!(count.expect("the hourly run").drafts, 1, "the twin: the next run deletes the draft");
    assert!(!fx.kept("d-bob"));
    assert!(log.events.iter().all(|event| event.field("event") != Some("mail_draft_sweep_changed")), "the twin: no line");
}

/// An `Hourly` request that waits behind a run is swept by the run of the `Changes` caller before it in the queue: that
/// run covers both requests, so it sweeps although its own caller asked for no sweep. The first run (a `Changes` run,
/// held by the test hook) does not sweep. The runs are 2: the `Hourly` caller gets the answer of the second run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_hourly_request_behind_a_run_is_swept() {
    let fx = fixture().await;
    fx.draft("d-bob", &fx.bob).await;
    fx.remove_member("bob");
    let runs = Arc::new(AtomicUsize::new(0));
    let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let hook_runs = Arc::clone(&runs);
    fx.inst.reconcile_gate().set_hook(Arc::new(move || {
        if hook_runs.fetch_add(1, Ordering::SeqCst) == 0 {
            let _ = started.send(());
            // A failure path only: the test sends the release.
            let held = release_rx.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG_GUARD);
            assert!(held.is_ok(), "the release of the first run");
        }
        Ok(())
    }));
    let mut requests = fx.inst.reconcile_gate().requests();
    let before = *requests.borrow();
    let spawn = |reason: ReconcileReason| {
        let inst = Arc::clone(&fx.inst);
        ferrobase_spawn::spawn(async move { reconcile(&inst, reason).await })
    };
    let first = spawn(ReconcileReason::Changes);
    tokio::time::timeout(HANG_GUARD, started_rx.recv()).await.expect("the first run starts").expect("the hook");
    let changes = spawn(ReconcileReason::Changes);
    tokio::time::timeout(HANG_GUARD, requests.wait_for(|made| *made >= before + 2)).await.expect("the request").expect("the watch");
    let hourly = spawn(ReconcileReason::Hourly);
    tokio::time::timeout(HANG_GUARD, requests.wait_for(|made| *made >= before + 3)).await.expect("the request").expect("the watch");
    release.send(()).expect("the release");

    let first = tokio::time::timeout(HANG_GUARD, first).await.expect("the first call ends").expect("no panic").expect("the run");
    assert_eq!(first.drafts, 0, "the twin: the first run had no sweep request");
    let changes = tokio::time::timeout(HANG_GUARD, changes).await.expect("the call ends").expect("no panic").expect("the run");
    let hourly = tokio::time::timeout(HANG_GUARD, hourly).await.expect("the call ends").expect("no panic").expect("the run");
    assert_eq!(changes.drafts, 1, "the run of the Changes caller sweeps for the Hourly request: {changes:?}");
    assert_eq!(hourly.drafts, 1, "the Hourly caller gets the answer of that run: {hourly:?}");
    assert!(!fx.kept("d-bob"), "the orphan draft is deleted");
    assert_eq!(runs.load(Ordering::SeqCst), 2, "the two waiting calls share one run");
}
