//! The follower, its cursors, the thread summaries and the reconciler from the changes (plan mail-2, Task 8b; spec 15.4;
//! rulings 5, 29, 45 and 57; security T8b).
//!
//! Each test starts a `MailHarness` and the tasks of an instance. The shared mailbox `support` has the owner `ann` (an
//! admin, a manager), the direct member `bob` and the group `team` (a `member` row of the group). The domain `b.test`
//! has the coverage `groups` with `team`.
//!
//! Test rules: no sleep, no poll, no random input. A test waits on a count that the follow publishes; the one time bound
//! is `HANG_GUARD`, on a failure path only. Each statement is static with bound values.
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::{Authority, CollectionName, Expr, NextGeneration, Op, PackageName, Row, Scalar, Schema, Value, test_id};
use ferrobase_packages::package_data::PackageData;
use ferrobase_packages::package_handles::ChangeBatch;
use ferrobase_packages::rust_package::PackageError;
use ferrobase_pkg_mailproto::MailInstance;
use ferrobase_pkg_mailproto::MailSettings;
use ferrobase_pkg_mailproto::follower::{EVENTS, FollowCounts, FollowTask, cursor_get};
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{
    CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, delete_message, store_copy,
};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

const HANG_GUARD: Duration = Duration::from_secs(60);

const DOMAINS: &str = "mailproto/domains";
const DOMAIN_GROUPS: &str = "mailproto/domain_groups";
const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const ADDRESSES: &str = "mailproto/addresses";
const THREADS: &str = "mailproto/threads";
const FOLDERS: &str = "mailproto/folders";
const STATES: &str = "mailproto/states";
const THREAD_STATES: &str = "mailproto/thread_states";
const PROFILES: &str = "mailproto/profiles";

const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };
const LIMIT: u64 = 26_214_400;
const T0: i64 = 1_800_000_000_000;
/// More than the tombstone retention of the database (7 days): a trim then removes each tombstone of the test.
const EIGHT_DAYS_MS: i64 = 8 * 24 * 3_600_000;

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

/// The batches of `receiver` up to the first whose `through` is at `seq` or above. A task can have a batch, and write its
/// cursor, before the same batch is on `changes()`: a cursor at `seq` does not tell that the receiver has the batch
/// (`a_full_pass_can_pass_a_batch_that_is_not_sent`).
async fn batches_through(receiver: &mut broadcast::Receiver<Arc<ChangeBatch>>, seq: u64) -> Vec<Arc<ChangeBatch>> {
    let mut batches = Vec::new();
    loop {
        let batch = tokio::time::timeout(HANG_GUARD, receiver.recv()).await.expect("a batch").expect("the receiver");
        let through = batch.through;
        batches.push(batch);
        if through >= seq {
            return batches;
        }
    }
}

/// A table whose `_seq` a test reads (a static statement for each).
#[derive(Clone, Copy)]
enum Table {
    States,
    Domains,
    Users,
}

struct Fx {
    h: MailHarness,
    ids: ClockIds,
    ann: String,
    bob: String,
    support: String,
    team: String,
    b_domain: String,
}

/// A delivered message: its thread and the id of bob's state row.
struct Delivered {
    thread: String,
    bob_state: String,
}

/// The tasks of one start of an instance.
struct Started {
    inst: Arc<MailInstance>,
    tasks: Vec<JoinHandle<()>>,
}

impl Started {
    async fn stop(self) {
        self.inst.stop();
        for task in self.tasks {
            tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("the task does not panic");
        }
    }

    /// Waits until the counts of the follow satisfy `until`.
    async fn wait(&self, until: impl Fn(&FollowCounts) -> bool) -> FollowCounts {
        let mut counts = self.inst.follow_counts();
        let seen =
            tokio::time::timeout(HANG_GUARD, counts.wait_for(|counts| until(counts))).await.expect("the follow count").expect("the watch");
        *seen
    }

    /// Waits until the cursor of `task` is at `seq` or above.
    async fn wait_cursor(&self, task: FollowTask, seq: u64) -> FollowCounts {
        self.wait(|counts| counts.of(task).cursor >= seq).await
    }
}

impl Fx {
    fn system(&self) -> PackageData {
        self.h.system()
    }

    fn insert(&self, collection: &str, fields: &[(&str, Value)]) {
        self.system().insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    }

    fn core_write(&self, op: Op) -> u64 {
        self.h.database().write_as(&Authority::Full, vec![op]).expect("the core write")
    }

    fn rows(&self, collection: &str, filter: Expr) -> Vec<Row> {
        self.system().find(collection, Some(&filter), &[], None).expect("the rows")
    }

    /// The `_seq` of the row `id` of `table`.
    fn seq_of(&self, table: Table, id: &str) -> u64 {
        let id = id.to_string();
        let seq = self.h.database().with_writer(move |conn| {
            let sql = match table {
                Table::States => "SELECT _seq FROM mailproto_states WHERE id = ?1",
                Table::Domains => "SELECT _seq FROM mailproto_domains WHERE id = ?1",
                Table::Users => "SELECT _seq FROM users WHERE id = ?1",
            };
            conn.query_row(sql, [id], |row| row.get::<_, i64>(0))
        });
        u64::try_from(seq.expect("the writer").expect("the row")).expect("a sequence number")
    }

    /// The stored cursor of `task`.
    fn stored_cursor(&self, task: FollowTask) -> Option<u64> {
        cursor_get(self.h.cx().db(), task.cursor_name()).expect("the cursor read")
    }

    /// The summary of `thread` (shared: bob reads it), if any.
    fn bob_summary(&self, thread: &str) -> Option<Row> {
        self.rows(THREAD_STATES, eq("thread", thread)).into_iter().next()
    }

    /// Delivers one unread inbound copy `name` with `subject` to `support` for bob.
    async fn deliver(&self, name: &str, subject: &str, at: i64) -> Delivered {
        self.deliver_body(name, subject, "body", at).await
    }

    /// As [`Fx::deliver`], with the text body `body`.
    async fn deliver_body(&self, name: &str, subject: &str, body: &str, at: i64) -> Delivered {
        let settings = MailSettings::from_context(self.h.cx()).expect("the settings");
        let files = self.h.cx().files().expect("the files service");
        let system = self.system();
        let store = Store { data: &system, files: &files, settings: &settings, ids: &self.ids };
        let target = CopyTarget {
            mailbox: self.support.clone(),
            delivered_to: None,
            state: StateTarget { folder: SpecialFolder::Inbox, seen: false, flagged: false },
        };
        let raw = format!("Message-ID: <{name}@x.test>\r\nSubject: {subject}\r\n\r\n{body}\r\n");
        let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from(raw.clone().into_bytes())), LIMIT).await.expect("the blob");
        let meta = CopyMeta {
            id: test_id(name),
            direction: Direction::In,
            verdict: Verdict::Accept,
            score: 0.0,
            reasons: Vec::new(),
            auth: None,
            envelope_from: None,
            sent_by: None,
            received_at: at,
            quota: QuotaMode::Grace,
        };
        let outcome = store_copy(store, &blob, &parse_message(raw.as_bytes(), &LIMITS), &target, &meta, &[]).expect("the copy");
        let CopyOutcome::Stored { message, thread: Some(thread) } = outcome else { panic!("a stored copy: {outcome:?}") };
        let states = self.rows(STATES, eq("message", &message));
        assert_eq!(states.len(), 1, "the one shared state row");
        Delivered { thread, bob_state: text_of(&states[0], "id").to_string() }
    }

    /// Bob sets `field` on his state row `state` through `as_user`; it gives the `_seq` of the change.
    fn bob_sets(&self, state: &str, field: &str) -> u64 {
        self.h.as_user(&self.bob).update(STATES, state, row(&[(field, Value::Bool(true))]), None).expect("bob's change");
        self.seq_of(Table::States, state)
    }

    /// A new domain `<name>.test` with the coverage `manual`: a change that each task gets, and that gives the reconciler
    /// no work. It gives its `_seq`.
    fn marker(&self, name: &str) -> u64 {
        let id = test_id(name);
        let fields = [("id", text(&id)), ("name", text(&format!("{name}.test"))), ("status", text("active")), ("coverage", text("manual"))];
        self.insert(DOMAINS, &fields);
        self.seq_of(Table::Domains, &id)
    }

    /// Starts the tasks of a new instance and waits for the end of its start.
    async fn start(&self) -> Started {
        self.start_inst(MailInstance::of_context(self.h.cx()).expect("an instance")).await
    }

    /// Starts the tasks of `inst` and waits for the end of its start.
    async fn start_inst(&self, inst: Arc<MailInstance>) -> Started {
        let mut passes = inst.passes();
        let tasks = inst.start_tasks();
        tokio::time::timeout(HANG_GUARD, passes.wait_for(|count| *count >= 1)).await.expect("the start ends").expect("the watch");
        Started { inst, tasks }
    }
}

async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    h.clock().set(T0);
    let ids = ClockIds::new(h.cx().clock());
    let fx = Fx {
        ann: h.make_user_with("ann", "admin", Some("ann@corp.test"), None),
        bob: h.make_user_with("bob", "member", Some("bob@corp.test"), None),
        h,
        ids,
        support: test_id("box-support"),
        team: test_id("team"),
        b_domain: test_id("dom-b"),
    };
    fx.insert(MAILBOXES, &[("id", text(&fx.support)), ("kind", text("shared")), ("name", text("support"))]);
    fx.insert(
        MEMBERS,
        &[("id", text(&test_id("own-support"))), ("mailbox", text(&fx.support)), ("user", text(&fx.ann)), ("role", text("owner"))],
    );
    fx.insert(
        MEMBERS,
        &[("id", text(&test_id("bob-support"))), ("mailbox", text(&fx.support)), ("user", text(&fx.bob)), ("role", text("member"))],
    );
    let collection = CollectionName::parse("user_groups").expect("a core collection");
    fx.core_write(Op::Insert { collection, row: row(&[("id", text(&fx.team)), ("name", text("team"))]) });
    fx.insert(
        MEMBERS,
        &[("id", text(&test_id("team-support"))), ("mailbox", text(&fx.support)), ("group_id", text(&fx.team)), ("role", text("member"))],
    );
    let domain = [("id", text(&fx.b_domain)), ("name", text("b.test")), ("status", text("active")), ("coverage", text("groups"))];
    fx.insert(DOMAINS, &domain);
    fx.insert(DOMAIN_GROUPS, &[("id", text(&test_id("b-team"))), ("domain", text(&fx.b_domain)), ("group_id", text(&fx.team))]);
    fx
}

/// F1 (spec 15.4): bob sets `seen` on his state row through `as_user`; after the batch of the thread task, his summary
/// has no unread message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_write_updates_the_summary() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let started = fx.start().await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 1, "the copy is unread");
    let seq = fx.bob_sets(&one.bob_state, "seen");
    started.wait_cursor(FollowTask::Threads, seq).await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 0);
    started.stop().await;
}

/// F2 (ruling 5; security T8b): the thread task writes its summaries first and its cursor after. A stop that comes
/// before the summaries of a batch leaves the cursor before the batch, so the next start does the batch: the change
/// reaches its summary, with no full pass, and the stored cursor is the newest `through` of the task.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cursor_survives_a_restart() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let first = fx.start().await;
    let seen = fx.bob_sets(&one.bob_state, "seen");
    first.wait_cursor(FollowTask::Threads, seen).await;

    // The batch of the thread task with bob's next change meets a stop before its summaries.
    let hooked = Arc::new(AtomicBool::new(false));
    let (inst, flag, state) = (Arc::clone(&first.inst), Arc::clone(&hooked), one.bob_state.clone());
    first.inst.set_batch_hook(Arc::new(move |task, batch| {
        let has_change = batch.changes.iter().any(|change| change.id == state && change.seq > seen);
        if task == FollowTask::Threads && has_change {
            flag.store(true, Ordering::SeqCst);
            inst.stop();
        }
    }));
    let flagged = fx.bob_sets(&one.bob_state, "flagged");
    for task in first.tasks {
        tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("the task does not panic");
    }
    assert!(hooked.load(Ordering::SeqCst), "the stop came at the batch");
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "flagged"), 0, "the stopped batch wrote no summary");
    let stored = fx.stored_cursor(FollowTask::Threads).expect("a cursor");
    assert!(stored < flagged, "the stopped batch wrote no cursor: {stored} {flagged}");

    let second = fx.start().await;
    let counts = second.wait_cursor(FollowTask::Threads, flagged).await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "flagged"), 1, "the change reaches its summary");
    assert_eq!(counts.threads.full_passes, 0, "the start resumed from the cursor: no full pass");
    assert!(counts.threads.batches >= 1);
    let inst = Arc::clone(&second.inst);
    second.stop().await;
    let newest = inst.follow_counts().borrow().threads.cursor;
    assert_eq!(fx.stored_cursor(FollowTask::Threads), Some(newest), "the stored cursor is the newest through");
}

/// F3 (ruling 45): a cursor below the horizon (a trim of the test clock removed a tombstone after it) gives a full pass
/// at the next start, and the summaries are right: bob's change before the trim reaches his summary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn below_the_horizon_recomputes() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let two = fx.deliver("m2", "other", T0 + 1).await;
    let gone = test_id("t-gone");
    fx.insert(THREADS, &[("id", text(&gone)), ("mailbox", text(&fx.support))]);
    fx.start().await.stop().await;
    let cursor = fx.stored_cursor(FollowTask::Threads).expect("a cursor");

    // A system() write of a state does not change the summary. The delete of a row then leaves a tombstone after the
    // cursor, and the trim removes it and raises the horizon.
    fx.system().update(STATES, &one.bob_state, row(&[("seen", Value::Bool(true))]), None).expect("the change");
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 1, "the summary is stale");
    fx.system().delete(THREADS, &gone, None).expect("the delete");
    fx.h.clock().set(T0 + EIGHT_DAYS_MS);
    fx.h.database().trim_now().expect("the trim");
    let horizon = fx.h.database().horizon().expect("the horizon");
    assert!(horizon > cursor, "the cursor is below the horizon: {cursor} {horizon}");

    let started = fx.start().await;
    started.wait(|counts| counts.resyncs >= 1).await;
    let seq = fx.bob_sets(&two.bob_state, "seen");
    let counts = started.wait_cursor(FollowTask::Threads, seq).await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 0, "the change before the trim is in the summary");
    assert!(counts.threads.full_passes >= 1, "{counts:?}");
    started.stop().await;
}

/// The schema of now with the collection `mailproto/extra` added.
fn schema_with_extra(now: &Schema) -> Schema {
    let package = PackageName::parse("mailproto").expect("the package name");
    let json = r#"{ "formatVersion": 7, "collections": { "extra": {
        "fields": { "title": { "type": "text", "required": false } }, "indexes": [], "rules": {} } } }"#;
    let extra = Schema::from_compiled(&package, json).expect("the extra schema");
    let mut next = now.clone();
    next.collections.extend(extra.collections);
    next
}

/// F3 (ruling 45): an operation that adds a followed collection gives `CollectionsChanged`: the tasks do a full pass, so
/// the change of the operation (written with no `_seq`) reaches the summary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_collection_set_recomputes() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let two = fx.deliver("m2", "other", T0 + 1).await;
    let started = fx.start().await;
    let before = *started.inst.follow_counts().borrow();
    let next = schema_with_extra(&fx.h.database().schema());
    let state = one.bob_state.clone();
    fx.h.database()
        .operation(
            move |conn| {
                conn.execute_batch(
                    r#"CREATE TABLE "mailproto_extra" ("id" TEXT PRIMARY KEY NOT NULL, "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
                       CREATE INDEX "ix_mailproto_extra:_seq" ON "mailproto_extra" ("_seq");"#,
                )
                .map_err(|error| error.to_string())?;
                conn.execute("UPDATE mailproto_states SET seen = 1 WHERE id = ?1", [state]).map_err(|error| error.to_string())
            },
            NextGeneration { schema: next, access: None },
            || {},
        )
        .expect("the operation");
    started.wait(|counts| counts.resyncs > before.resyncs).await;
    let seq = fx.bob_sets(&two.bob_state, "seen");
    let counts = started.wait_cursor(FollowTask::Threads, seq).await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 0, "the change of the operation is in the summary");
    assert!(counts.threads.full_passes > before.threads.full_passes, "{counts:?}");
    started.stop().await;
}

/// F3 (ruling 45): a start on a database of another id (a restore) does a full pass. The twin: a start on the same
/// database resumes, and a change that no follow sees stays out of the summary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_database_recomputes() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    fx.start().await.stop().await;
    // A change behind the writer: no `_seq`, no raise of the horizon.
    let state = one.bob_state.clone();
    fx.h.database()
        .behind_the_writer(move |conn| conn.execute("UPDATE mailproto_states SET seen = 1 WHERE id = ?1", [state]))
        .expect("the change");

    let same = fx.start().await;
    let counts = *same.inst.follow_counts().borrow();
    assert_eq!(counts.threads.full_passes, 0, "the twin: no full pass on the same database");
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 1, "the twin: the summary is stale");
    same.stop().await;

    fx.h.database()
        .behind_the_writer(|conn| conn.execute("UPDATE _mailproto_cursors SET seq = ~seq WHERE name = 'database'", []))
        .expect("another database id");
    let other = fx.start().await;
    let counts = *other.inst.follow_counts().borrow();
    assert_eq!(counts.threads.full_passes, 1, "a full pass at the start");
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 0);
    other.stop().await;
}

/// F5: two receivers of `changes()` get the same batches.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_reach_each_receiver() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let started = fx.start().await;
    let mut first = started.inst.changes();
    let mut second = started.inst.changes();
    let seq = fx.bob_sets(&one.bob_state, "seen");
    let one_batches = batches_through(&mut first, seq).await;
    let two_batches = batches_through(&mut second, seq).await;
    assert_eq!(one_batches.len(), two_batches.len());
    assert!(one_batches.iter().zip(&two_batches).all(|(one, two)| Arc::ptr_eq(one, two)), "the same batches");
    let has_change = one_batches.iter().any(|batch| batch.changes.iter().any(|change| change.id == one.bob_state));
    assert!(has_change, "bob's change is in a batch");
    started.stop().await;
}

/// F6 (ruling 29): bob is added to `team`, the group of the coverage of `b.test`: `bob@b.test` appears after the batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_change_reconciles() {
    let fx = fixture().await;
    let started = fx.start().await;
    let on_b = || fx.rows(ADDRESSES, Expr::And(vec![eq("local_part", "bob"), eq("domain", &fx.b_domain)]));
    assert!(on_b().is_empty(), "the twin: bob is not in team, so he has no address on b.test");
    let collection = CollectionName::parse("group_members").expect("a core collection");
    let member = row(&[("id", text(&test_id("team-bob"))), ("group_id", text(&fx.team)), ("user", text(&fx.bob))]);
    let seq = fx.core_write(Op::Insert { collection, row: member });
    started.wait_cursor(FollowTask::Reconcile, seq).await;
    let rows = on_b();
    assert_eq!(rows.len(), 1, "bob@b.test appears: {rows:?}");
    assert_eq!(text_of(&rows[0], "source"), "rule");
    started.stop().await;
}

/// FW1 (task S6): a new shared mailbox gives a reconcile run from the follow, which makes its six special folders. The
/// twin: a change of an existing mailbox (its counters change at each delivery) gives no run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_mailbox_reconciles() {
    let fx = fixture().await;
    let started = fx.start().await;
    let requests = started.inst.reconcile_gate().requests();
    let sales = test_id("box-sales");
    let folders = || fx.rows(FOLDERS, eq("mailbox", &sales));
    let before = *requests.borrow();
    fx.insert(MAILBOXES, &[("id", text(&sales)), ("kind", text("shared")), ("name", text("sales"))]);
    // A delivery to support after the insert: a state row (no input of the reconciler) that the task reads after it.
    let marker = fx.deliver("m1", "plan", T0).await;
    started.wait_cursor(FollowTask::Reconcile, fx.seq_of(Table::States, &marker.bob_state)).await;
    assert!(*requests.borrow() > before, "the insert of sales gave a reconcile run");
    let specials: BTreeSet<String> = folders().iter().map(|folder| text_of(folder, "special").to_string()).collect();
    let all: BTreeSet<String> = SpecialFolder::ALL.iter().map(|special| special.as_str().to_string()).collect();
    assert_eq!(specials, all, "the six special folders of sales");

    let after_insert = *requests.borrow();
    let mailbox = fx.system().get(MAILBOXES, &sales).expect("the read").expect("sales");
    let set = row(&[("used_bytes", Value::Int(5)), ("message_count", Value::Int(1))]);
    fx.system().update(MAILBOXES, &sales, set, Some(int_of(&mailbox, "_version"))).expect("a counter change");
    let marker = fx.deliver("m2", "plan", T0 + 1).await;
    started.wait_cursor(FollowTask::Reconcile, fx.seq_of(Table::States, &marker.bob_state)).await;
    assert_eq!(*requests.borrow(), after_insert, "the twin: a counter change gives no reconcile run");
    started.stop().await;
}

/// FW2 (G203): a new user gives a reconcile run from the follow, which makes the profile and the personal mailbox of the
/// user. The twin: a state row alone, before the user, gives no run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_user_reconciles() {
    let fx = fixture().await;
    let started = fx.start().await;
    let requests = started.inst.reconcile_gate().requests();
    // The start reconcile writes inputs of the reconciler (addresses): the follow reads them before this first marker, so
    // their run is counted before the twin.
    let marker = fx.deliver("m0", "plan", T0).await;
    started.wait_cursor(FollowTask::Reconcile, fx.seq_of(Table::States, &marker.bob_state)).await;
    let before = *requests.borrow();
    let marker = fx.deliver("m1", "plan", T0 + 1).await;
    started.wait_cursor(FollowTask::Reconcile, fx.seq_of(Table::States, &marker.bob_state)).await;
    assert_eq!(*requests.borrow(), before, "the twin: a state row gives no reconcile run");

    let cat = fx.h.make_user_with("cat", "member", Some("cat@corp.test"), None);
    // A delivery after the user: a state row (no input of the reconciler) that the task reads after it.
    let marker = fx.deliver("m2", "plan", T0 + 2).await;
    let marker_seq = fx.seq_of(Table::States, &marker.bob_state);
    assert!(fx.seq_of(Table::Users, &cat) < marker_seq, "the user write comes before the marker");
    started.wait_cursor(FollowTask::Reconcile, marker_seq).await;
    assert!(*requests.borrow() > before, "the insert of cat gave a reconcile run");
    assert_eq!(fx.rows(PROFILES, eq("user", &cat)).len(), 1, "the profile of cat");
    let personal = fx.rows(MAILBOXES, Expr::And(vec![eq("kind", "personal"), eq("owner", &cat)]));
    assert_eq!(personal.len(), 1, "the personal mailbox of cat: {personal:?}");
    started.stop().await;
}

/// F7 (fix item A; ruling 57): a write to `states` by `with_writer` between two runs has no `_seq`; it raises the
/// horizon, so the next start does a full pass and the summary is right.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unstamped_write_is_not_missed() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let two = fx.deliver("m2", "other", T0 + 1).await;
    fx.start().await.stop().await;
    let cursor = fx.stored_cursor(FollowTask::Threads).expect("a cursor");
    let state = one.bob_state.clone();
    fx.h.database()
        .with_writer(move |conn| conn.execute("UPDATE mailproto_states SET seen = 1 WHERE id = ?1", [state]))
        .expect("the writer")
        .expect("the change");
    let horizon = fx.h.database().horizon().expect("the horizon");
    assert!(horizon > cursor, "the unstamped write raised the horizon: {cursor} {horizon}");

    let started = fx.start().await;
    started.wait(|counts| counts.resyncs >= 1).await;
    let seq = fx.bob_sets(&two.bob_state, "seen");
    let counts = started.wait_cursor(FollowTask::Threads, seq).await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 0, "the unstamped write is in the summary");
    assert!(counts.threads.full_passes >= 1, "{counts:?}");
    started.stop().await;
}

/// S3/S4 review item 4: every state delete computes its summary in the same transaction (`delete_message`), so the
/// thread task ignores a state delete and runs no full pass for it. After a delete of `m2`, the summary of the thread is
/// right (one message), and the thread task ran no full pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_state_delete_needs_no_full_pass() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let two = fx.deliver("m2", "Re: plan", T0 + 1).await;
    assert_eq!(one.thread, two.thread, "the reply joins the thread");
    let started = fx.start().await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "total"), 2);
    let before = *started.inst.follow_counts().borrow();

    delete_message(&fx.system(), &test_id("m2"), &fx.bob).expect("the delete");
    let counts = started.wait_cursor(FollowTask::Threads, fx.marker("d-marker")).await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "total"), 1, "the summary of the message that stays");
    assert_eq!(counts.threads.full_passes, before.threads.full_passes, "no full pass for a state delete: {counts:?}");
    started.stop().await;
}

/// F8 (fix round 2, item 1; security T8b): bob marks `m1` seen, a batch of the thread task. The step fails for `support`
/// one time (the test seam writes nothing, so the horizon stays). The step writes no cursor: the stored cursor is not
/// past the change, and the summary is stale. The next event gives a full pass, and the summary has the change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_pass_writes_no_cursor() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let two = fx.deliver("m2", "other", T0 + 1).await;
    let started = fx.start().await;
    assert!(fx.bob_summary(&one.thread).is_some(), "bob has the summary of m1");

    let armed = Arc::new(AtomicBool::new(true));
    let (flag, support) = (Arc::clone(&armed), fx.support.clone());
    started.inst.set_threads_fault(Arc::new(move |mailbox| mailbox == support && flag.swap(false, Ordering::SeqCst)));
    let before = *started.inst.follow_counts().borrow();
    let horizon = fx.h.database().horizon().expect("the horizon");
    let below = fx.h.database().seq().expect("the sequence number");
    let changed = fx.bob_sets(&one.bob_state, "seen");
    // The step of the change fails, or (with no fault) the cursor passes the change.
    let counts = started.wait(|counts| counts.threads.failures > before.threads.failures || counts.threads.cursor >= changed).await;
    assert!(!armed.load(Ordering::SeqCst), "the step met the fault");
    let stored = fx.stored_cursor(FollowTask::Threads).expect("a cursor");
    assert!(stored <= below, "the failed step wrote no cursor past the change: {stored} {below}");
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 1, "the failed step left the summary");
    assert_eq!(counts.threads.failures, before.threads.failures + 1, "{counts:?}");
    assert_eq!(fx.h.database().horizon().expect("the horizon"), horizon, "the fault did not raise the horizon");

    let seq = fx.marker("d-marker");
    let counts = started.wait_cursor(FollowTask::Threads, seq).await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 0, "the next pass has the change");
    assert_eq!(int_of(&fx.bob_summary(&two.thread).expect("the summary"), "unread"), 1, "bob keeps the summary of m2");
    assert!(counts.threads.full_passes > before.threads.full_passes, "the next event gave a full pass: {counts:?}");
    started.stop().await;
}

/// F8b (fix round 3): the summaries of `support` fail at each step. Bob's state row of `m1` changes, and the thread task is
/// held at that batch while more events wait. After the release, one full pass covers each waiting event: the failed
/// steps are 2 (the batch of the change, then one pass for the rest), not one for each event. With the fault gone, the
/// next event gives a full pass, and the summary has the change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_events_share_one_full_pass() {
    const WAITING: usize = 10;
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let two = fx.deliver("m2", "other", T0 + 1).await;
    let started = fx.start().await;
    assert!(fx.bob_summary(&one.thread).is_some(), "bob has the summary of m1");
    // A system() write of a state of m2 is an event of each task.
    let toggle = |seen: bool| {
        fx.system().update(STATES, &two.bob_state, row(&[("seen", Value::Bool(seen))]), None).expect("the change");
        fx.seq_of(Table::States, &two.bob_state)
    };
    started.wait_cursor(FollowTask::Threads, toggle(true)).await;

    let faulty = Arc::new(AtomicBool::new(true));
    let (flag, support) = (Arc::clone(&faulty), fx.support.clone());
    started.inst.set_threads_fault(Arc::new(move |mailbox| mailbox == support && flag.load(Ordering::SeqCst)));
    let (held_tx, mut held) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let changed = one.bob_state.clone();
    started.inst.set_batch_hook(Arc::new(move |task, batch| {
        if task == FollowTask::Threads && batch.changes.iter().any(|change| change.id == changed) {
            let _ = held_tx.send(());
            // A failure path only: the test sends the release.
            let released = release_rx.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG_GUARD);
            assert!(released.is_ok(), "the release of the thread task");
        }
    }));
    let before = *started.inst.follow_counts().borrow();
    let mut receiver = started.inst.changes();
    fx.system().update(STATES, &one.bob_state, row(&[("seen", Value::Bool(true))]), None).expect("the change of m1");
    tokio::time::timeout(HANG_GUARD, held.recv()).await.expect("the thread task is held").expect("the hook");
    for number in 0..WAITING {
        // The value changes at each write (an equal value writes nothing): false first, true last.
        let last = toggle(!number.is_multiple_of(2));
        loop {
            let batch = tokio::time::timeout(HANG_GUARD, receiver.recv()).await.expect("a batch").expect("the receiver");
            if batch.through >= last {
                break;
            }
        }
    }
    release.send(()).expect("the release");
    let taken = u64::try_from(WAITING).expect("a small count") + 1;
    started.wait(|counts| counts.threads.events >= before.threads.events + taken).await;
    let counts = started.wait(|counts| counts.threads.failures >= before.threads.failures + 2).await;
    assert_eq!(counts.threads.failures, before.threads.failures + 2, "one full pass covers the waiting events: {counts:?}");
    assert_eq!(counts.threads.full_passes, before.threads.full_passes, "{counts:?}");
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 1, "the failed steps left the summary");

    faulty.store(false, Ordering::SeqCst);
    let seq = toggle(false);
    let counts = started.wait_cursor(FollowTask::Threads, seq).await;
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 0, "the pass after the fault has the change");
    assert_eq!(counts.threads.full_passes, before.threads.full_passes + 1, "{counts:?}");
    assert_eq!(counts.threads.failures, before.threads.failures + 2, "{counts:?}");
    started.stop().await;
}

/// F9 (fix round 2, item 3): the start reconcile fails (the test seam of the reconciler writes nothing). The start writes
/// no reconcile cursor, and the task starts dirty: the next event gives a full pass, which writes the cursor. The twin:
/// the other tasks of the start write their cursors.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_start_reconcile_writes_no_cursor() {
    let fx = fixture().await;
    let inst = MailInstance::of_context(fx.h.cx()).expect("an instance");
    let armed = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&armed);
    inst.reconcile_gate().set_hook(Arc::new(move || {
        if flag.swap(false, Ordering::SeqCst) {
            return Err(PackageError { code: "test_fault", message: "the test fault".to_string() });
        }
        Ok(())
    }));
    let started = fx.start_inst(inst).await;
    assert!(!armed.load(Ordering::SeqCst), "the start reconcile met the fault");
    assert_eq!(fx.stored_cursor(FollowTask::Reconcile), None, "no reconcile cursor after a failed start reconcile");
    assert!(fx.stored_cursor(FollowTask::Threads).is_some(), "the twin");

    let before = *started.inst.follow_counts().borrow();
    let seq = fx.marker("d-marker");
    let counts = started.wait_cursor(FollowTask::Reconcile, seq).await;
    assert!(counts.reconcile.full_passes > before.reconcile.full_passes, "the dirty task did a full pass: {counts:?}");
    let stored = fx.stored_cursor(FollowTask::Reconcile).expect("a cursor");
    assert!(stored >= seq, "the full pass wrote the cursor: {stored} {seq}");
    started.stop().await;
}

/// The names of the collections whose changes a task reads, and the fields of a row that a batch holds.
const SLIM_COLLECTIONS: [&str; 8] = [STATES, "group_members", DOMAINS, DOMAIN_GROUPS, ADDRESSES, "user_groups", MAILBOXES, "users"];
const SLIM_FIELDS: [&str; 3] = ["thread", "mailbox", "_version"];

/// F10 (fix round 2, item 2; security): a message with a large text body is delivered. The batches of `changes()` hold
/// only the collections that a task reads, with only the fields that the tasks read: no body, no `messages` row. The
/// twin: bob's new state row is in a batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_holds_no_body() {
    let fx = fixture().await;
    let started = fx.start().await;
    let mut receiver = started.inst.changes();
    let body = "large body text ".repeat(16_384);
    let one = fx.deliver_body("m-big", "big", &body, T0).await;
    let seq = fx.seq_of(Table::States, &one.bob_state);
    let batches = batches_through(&mut receiver, seq).await;
    let changes: Vec<_> = batches.iter().flat_map(|batch| batch.changes.iter().cloned()).collect();
    assert!(changes.iter().any(|change| change.id == one.bob_state), "the twin: bob's state row is in a batch");
    for change in &changes {
        let collection = change.collection.to_string();
        assert!(SLIM_COLLECTIONS.contains(&collection.as_str()), "a change of {collection} is not in a batch");
        let fields: Vec<&String> = change.row.iter().flat_map(|row| row.keys()).collect();
        assert!(fields.iter().all(|field| SLIM_FIELDS.contains(&field.as_str())), "the fields of {collection}: {fields:?}");
    }
    started.stop().await;
}

/// The thread task can move its cursor past a change with a full pass before the follower sends the batch of that
/// change: the start pass fails, so the task is dirty, and it takes its first batch with a full pass whose mark is the
/// newest number of the database. The follower is held at its second batch (the send seam), so the order is fixed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_pass_can_pass_a_batch_that_is_not_sent() {
    let fx = fixture().await;
    let inst = MailInstance::of_context(fx.h.cx()).expect("an instance");
    let fail_start = Arc::new(AtomicBool::new(true));
    let fail = Arc::clone(&fail_start);
    inst.set_threads_fault(Arc::new(move |_| fail.load(Ordering::SeqCst)));
    let (held_tx, mut held) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    inst.set_send_hook(Arc::new(move |batch| {
        let _ = held_tx.send(batch.through);
        // A failure path only: the test sends each release, and a test that ends drops the sender.
        let released = release_rx.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG_GUARD);
        assert!(!matches!(released, Err(std::sync::mpsc::RecvTimeoutError::Timeout)), "the release of the follower");
    }));
    let started = fx.start_inst(inst).await;
    fail_start.store(false, Ordering::SeqCst);
    let before = *started.inst.follow_counts().borrow();
    assert!(before.threads.failures >= 1, "the start pass failed: the thread task is dirty");
    let mut receiver = started.inst.changes();
    fx.marker("d-first");
    tokio::time::timeout(HANG_GUARD, held.recv()).await.expect("the first batch is held").expect("the hook");
    // The first batch was read before this delivery, so it does not hold bob's new state row.
    let one = fx.deliver("m-late", "late", T0).await;
    let seq = fx.seq_of(Table::States, &one.bob_state);
    release.send(()).expect("the release of the first batch");
    let counts = started.wait_cursor(FollowTask::Threads, seq).await;
    assert!(counts.threads.full_passes > before.threads.full_passes, "a full pass moved the cursor: {counts:?}");
    let mut early = Vec::new();
    while let Ok(batch) = receiver.try_recv() {
        early.extend(batch.changes.iter().cloned());
    }
    assert!(!early.iter().any(|change| change.id == one.bob_state), "the cursor passed bob's change before its batch was sent");
    // The twin: the batch is not lost. After the release the follower sends it.
    drop(release);
    let batches = batches_through(&mut receiver, seq).await;
    let has_change = batches.iter().any(|batch| batch.changes.iter().any(|change| change.id == one.bob_state));
    assert!(has_change, "bob's state row is in a later batch");
    started.stop().await;
}

/// F11 (fix round 2, item 5): the thread task is held at a batch while more than `EVENTS` batches come. It falls behind
/// (`Lagged`), and after the release it does a full pass: the summary is right.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lagged_task_recomputes() {
    let fx = fixture().await;
    let one = fx.deliver("m1", "plan", T0).await;
    let started = fx.start().await;
    let before = *started.inst.follow_counts().borrow();
    let (held_tx, mut held) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let hooked = Arc::new(AtomicBool::new(false));
    started.inst.set_batch_hook(Arc::new(move |task, _| {
        if task == FollowTask::Threads && !hooked.swap(true, Ordering::SeqCst) {
            let _ = held_tx.send(());
            // A failure path only: the test sends the release.
            let released = release_rx.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG_GUARD);
            assert!(released.is_ok(), "the release of the thread task");
        }
    }));
    let mut receiver = started.inst.changes();
    // An odd count: the first write sets `seen` too, so each write changes the value (an equal value writes nothing, and
    // no batch would come for it: the copy is unread at the start).
    let writes = EVENTS + 3;
    let mut batches = 0;
    let mut last = 0;
    for number in 0..writes {
        // The last write sets `seen`: the summary then has no unread message.
        let seen = (writes - 1 - number).is_multiple_of(2);
        fx.system().update(STATES, &one.bob_state, row(&[("seen", Value::Bool(seen))]), None).expect("the change");
        last = fx.seq_of(Table::States, &one.bob_state);
        loop {
            let batch = tokio::time::timeout(HANG_GUARD, receiver.recv()).await.expect("a batch").expect("the receiver");
            batches += 1;
            if batch.through >= last {
                break;
            }
        }
        if number == 0 {
            tokio::time::timeout(HANG_GUARD, held.recv()).await.expect("the thread task is held").expect("the hook");
        }
    }
    assert!(batches > EVENTS, "more batches than the events: {batches}");
    release.send(()).expect("the release");
    let counts = started.wait_cursor(FollowTask::Threads, last).await;
    assert!(counts.threads.lags > before.threads.lags, "the thread task fell behind: {counts:?}");
    assert!(counts.threads.full_passes > before.threads.full_passes, "the lag gave a full pass: {counts:?}");
    assert_eq!(int_of(&fx.bob_summary(&one.thread).expect("the summary"), "unread"), 0, "the summary is right");
    started.stop().await;
}
