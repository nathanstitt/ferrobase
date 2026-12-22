//! The instance, the thread summaries and the member backfill (plan mail-2, Task 8a; spec 7.4, 15.4, 15.5; rulings 6 and
//! 50; security T2, T8a).
//!
//! Each test starts a `MailHarness`. The shared mailbox `support` has the owner `ann` (a direct row) and the group `team`
//! (a `member` row of the group); `dan` is a user who is not in `team` at the start.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each
//! "refused" case has a twin that passes.
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::{Authority, CollectionName, Expr, Op, Row, Scalar, Value, test_id};
use ferrobase_packages::package_data::{DataOp, PackageData};
use ferrobase_pkg_mailproto::backfill::{
    BackfillCount, PageReads, ROWS_PER_BATCH, backfill_mailbox, backfill_mailbox_reads, backfill_mailbox_with_hook, read_plans,
};
use ferrobase_pkg_mailproto::folders::ensure_special;
use ferrobase_pkg_mailproto::follower::PassEnd;
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyOutcome, CopyTarget, QuotaMode, StateTarget, Store, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, parse_message};
use ferrobase_pkg_mailproto::test_support::MailHarness;
use ferrobase_pkg_mailproto::threads::{thread_states_for, thread_states_of_user};
use ferrobase_pkg_mailproto::{Mail, MailInstance, MailSettings};

const HANG_GUARD: Duration = Duration::from_secs(60);

const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const THREADS: &str = "mailproto/threads";
const MESSAGES: &str = "mailproto/messages";
const STATES: &str = "mailproto/states";
const THREAD_STATES: &str = "mailproto/thread_states";

const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };
const LIMIT: u64 = 26_214_400;
const T0: i64 = 1_800_000_000_000;

/// The messages of `support` in I4 and I5, and the messages of one thread.
const MESSAGE_COUNT: usize = 1200;
const PER_THREAD: usize = 3;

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

struct Fx {
    h: MailHarness,
    ids: ClockIds,
    ann: String,
    bob: String,
    dan: String,
    support: String,
    team: String,
    /// The id of the `group_members` row of dan in `team`.
    team_dan: String,
}

impl Fx {
    fn system(&self) -> PackageData {
        self.h.system()
    }

    fn insert(&self, collection: &str, fields: &[(&str, Value)]) {
        self.system().insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    }

    fn core_write(&self, op: Op) {
        self.h.database().write_as(&Authority::Full, vec![op]).expect("the core write");
    }

    fn add_dan_to_team(&self) {
        let collection = CollectionName::parse("group_members").expect("a core collection");
        let fields = [("id", text(&self.team_dan)), ("group_id", text(&self.team)), ("user", text(&self.dan))];
        self.core_write(Op::Insert { collection, row: row(&fields) });
    }

    /// A new user `name` with a direct `member` row of `support`.
    fn add_member(&self, name: &str) -> String {
        let user = self.h.make_user(name, "member");
        let fields = [
            ("id", text(&test_id(&format!("mem-{name}")))),
            ("mailbox", text(&self.support)),
            ("user", text(&user)),
            ("role", text("member")),
        ];
        self.insert(MEMBERS, &fields);
        user
    }

    fn remove_dan_from_team(&self) {
        let collection = CollectionName::parse("group_members").expect("a core collection");
        self.core_write(Op::Delete { collection, id: self.team_dan.clone().into() });
    }

    fn rows(&self, collection: &str, filter: Expr) -> Vec<Row> {
        self.system().find(collection, Some(&filter), &[], None).expect("the rows")
    }

    /// The number of state rows of `user` in `support` (static SQL with bound values).
    fn state_count(&self, user: &str) -> i64 {
        let values = [user.to_string(), self.support.clone()];
        let count = self.h.database().with_writer(move |conn| {
            conn.query_row("SELECT count(*) FROM mailproto_states WHERE user = ?1 AND mailbox = ?2", values, |row| row.get::<_, i64>(0))
        });
        count.expect("the writer").expect("the count")
    }

    /// The message ids of the state rows of `user` (static SQL with bound values).
    fn state_messages(&self, user: &str) -> BTreeSet<String> {
        let user = user.to_string();
        let rows = self.h.database().with_writer(move |conn| {
            let mut statement = conn.prepare("SELECT message FROM mailproto_states WHERE user = ?1")?;
            let rows = statement.query_map([user], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<BTreeSet<_>, rusqlite::Error>>()
        });
        rows.expect("the writer").expect("the rows")
    }

    /// The `thread_states` rows of `user`.
    fn summaries(&self, user: &str) -> Vec<Row> {
        let user = user.to_string();
        let rows = self.h.database().with_writer(move |conn| {
            let mut statement = conn.prepare("SELECT id FROM mailproto_thread_states WHERE user = ?1")?;
            let rows = statement.query_map([user], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, rusqlite::Error>>()
        });
        let ids = rows.expect("the writer").expect("the ids");
        ids.iter().map(|id| self.system().get(THREAD_STATES, id).expect("the read").expect("the row")).collect()
    }

    /// `MESSAGE_COUNT` inbound messages in `support`, `PER_THREAD` in each thread, with no state row. Each message has
    /// its own copy of one blob. The rows are written in one batch, as fixtures; the test is of the backfill, not of the
    /// delivery. It gives the message ids in id order.
    async fn fill(&self) -> Vec<String> {
        let files = self.h.cx().files().expect("the files service");
        let raw = b"Subject: x\r\n\r\nbody\r\n";
        let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from_static(raw)), LIMIT).await.expect("the blob");
        let mut ops = Vec::new();
        let mut ids = Vec::new();
        for number in 0..MESSAGE_COUNT {
            let thread = test_id(&format!("t{:04}", number / PER_THREAD));
            if number % PER_THREAD == 0 {
                let fields = [("id", text(&thread)), ("mailbox", text(&self.support))];
                ops.push(DataOp::Insert { collection: THREADS.to_string(), row: row(&fields) });
            }
            let copy = if number == 0 { blob.clone() } else { files.duplicate(&blob).expect("a copy of the blob") };
            let id = test_id(&format!("m{number:04}"));
            let fields = [
                ("id", text(&id)),
                ("mailbox", text(&self.support)),
                ("thread", text(&thread)),
                ("raw", text(&copy.id)),
                ("direction", text("in")),
                ("received_at", Value::Int(T0 + i64::try_from(number).expect("a small number"))),
                ("size", Value::Int(i64::try_from(raw.len()).expect("a small size"))),
            ];
            ops.push(DataOp::Insert { collection: MESSAGES.to_string(), row: row(&fields) });
            ids.push(id);
        }
        self.system().batch(ops).expect("the messages");
        ids.sort();
        ids
    }
}

async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    h.clock().set(T0);
    let ids = ClockIds::new(h.cx().clock());
    let fx = Fx {
        ann: h.make_user("ann", "member"),
        bob: h.make_user("bob", "member"),
        dan: h.make_user("dan", "member"),
        h,
        ids,
        support: test_id("box-support"),
        team: test_id("team"),
        team_dan: test_id("team-dan"),
    };
    fx.insert(MAILBOXES, &[("id", text(&fx.support)), ("kind", text("shared")), ("name", text("support"))]);
    fx.insert(
        MEMBERS,
        &[("id", text(&test_id("own-support"))), ("mailbox", text(&fx.support)), ("user", text(&fx.ann)), ("role", text("owner"))],
    );
    let collection = CollectionName::parse("user_groups").expect("a core collection");
    fx.core_write(Op::Insert { collection, row: row(&[("id", text(&fx.team)), ("name", text("team"))]) });
    fx.insert(
        MEMBERS,
        &[("id", text(&test_id("team-support"))), ("mailbox", text(&fx.support)), ("group_id", text(&fx.team)), ("role", text("member"))],
    );
    fx
}

/// I1 (security T2, T8a): `state_for` gives one instance for one context, also on a second call; another context gets
/// a new instance, never the instance of the first context.
#[tokio::test]
async fn one_instance_for_each_context() {
    let first = MailHarness::start(&[]).await;
    let second = MailHarness::start(&[]).await;
    let mail = Mail::default();
    let one = mail.state_for(first.cx()).expect("an instance");
    let again = mail.state_for(first.cx()).expect("an instance");
    assert!(Arc::ptr_eq(&one, &again), "one context gets one instance");
    assert!(Arc::ptr_eq(one.context(), first.cx()));
    let other = mail.state_for(second.cx()).expect("an instance");
    assert!(!Arc::ptr_eq(&one, &other), "another context never gets the instance of the first context");
    assert!(Arc::ptr_eq(other.context(), second.cx()), "another context gets an instance of its own");
    let back = mail.state_for(first.cx()).expect("an instance");
    assert!(!Arc::ptr_eq(&back, &other), "the first context never gets the instance of the second context");
    assert!(Arc::ptr_eq(back.context(), first.cx()));
}

/// I1 twin: a bad setting gives no instance and names the key.
#[tokio::test]
async fn a_bad_setting_gives_no_instance() {
    let h = MailHarness::start(&[("junkScore", "many")]).await;
    let error = Mail::default().state_for(h.cx()).expect_err("a bad setting");
    assert_eq!(error.code, "mail_setting_invalid");
    assert!(error.message.contains("junkScore"), "{}", error.message);
}

/// I2: the stop ends each task of the instance; the handles end.
#[tokio::test]
async fn the_stop_ends_each_task() {
    let h = MailHarness::start(&[]).await;
    let instance = MailInstance::of_context(h.cx()).expect("an instance");
    let tasks = instance.start_tasks();
    assert!(!tasks.is_empty(), "the instance starts its tasks");
    instance.stop();
    for task in tasks {
        tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("the task does not panic");
    }
}

/// I2b: the start pass gives a member its state rows and computes the summaries again; then it waits for the stop.
#[tokio::test]
async fn the_start_pass_backfills() {
    let fx = fixture().await;
    let ids = fx.fill().await;
    fx.add_dan_to_team();
    let instance = MailInstance::of_context(fx.h.cx()).expect("an instance");
    let mut passes = instance.passes();
    let tasks = instance.start_tasks();
    assert!(!tasks.is_empty());
    tokio::time::timeout(HANG_GUARD, passes.wait_for(|count| *count >= 1)).await.expect("the pass ends").expect("the watch");
    let expected = i64::try_from(ids.len()).expect("a small count");
    assert_eq!(fx.state_count(&fx.dan), expected);
    assert_eq!(fx.state_count(&fx.ann), expected);
    assert_eq!(fx.summaries(&fx.dan).len(), MESSAGE_COUNT / PER_THREAD);
    instance.stop();
    for task in tasks {
        tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("the task does not panic");
    }
}

/// The meta of an inbound copy with the id `id` at `received_at`.
fn meta(id: &str, received_at: i64) -> CopyMeta {
    CopyMeta {
        id: test_id(id),
        direction: Direction::In,
        verdict: Verdict::Accept,
        score: 0.0,
        reasons: Vec::new(),
        auth: None,
        envelope_from: None,
        sent_by: None,
        received_at,
        quota: QuotaMode::Grace,
    }
}

/// I3: `thread_states_for` computes the summary again from the state rows: `seen`, `flagged` and a move written with
/// `system()` (no summary change) reach it; a pair with no state row left loses its row; a summary that holds already
/// is not written.
#[tokio::test]
async fn a_recompute_is_exact() {
    let fx = fixture().await;
    let member = test_id("bob-support");
    fx.insert(MEMBERS, &[("id", text(&member)), ("mailbox", text(&fx.support)), ("user", text(&fx.bob)), ("role", text("member"))]);
    let settings = MailSettings::from_context(fx.h.cx()).expect("the settings");
    let files = fx.h.cx().files().expect("the files service");
    let system = fx.system();
    let store = Store { data: &system, files: &files, settings: &settings, ids: &fx.ids };
    let target = CopyTarget {
        mailbox: fx.support.clone(),
        delivered_to: None,
        users: vec![StateTarget { user: fx.bob.clone(), folder: SpecialFolder::Inbox, seen: false, flagged: false }],
    };
    let mut thread = String::new();
    for (number, raw) in [
        b"Message-ID: <a@x.test>\r\nSubject: plan\r\n\r\none\r\n".as_slice(),
        b"Message-ID: <b@x.test>\r\nIn-Reply-To: <a@x.test>\r\nSubject: Re: plan\r\n\r\ntwo\r\n".as_slice(),
    ]
    .into_iter()
    .enumerate()
    {
        let blob = put_raw(&files, None, RawSource::Bytes(Bytes::copy_from_slice(raw)), LIMIT).await.expect("the blob");
        let at = T0 + i64::try_from(number).expect("a small number");
        let outcome =
            store_copy(store, &blob, &parse_message(raw, &LIMITS), &target, &meta(&format!("m{number}"), at), &[]).expect("the copy");
        let CopyOutcome::Stored { thread: stored, .. } = outcome else { panic!("a stored copy: {outcome:?}") };
        thread = stored;
    }
    let pairs = vec![(fx.bob.clone(), thread.clone())];
    let summary = || fx.rows(THREAD_STATES, Expr::And(vec![eq("user", &fx.bob), eq("thread", &thread)]));
    assert_eq!(int_of(&summary()[0], "unread"), 2, "the copies are unread");

    // A recompute of a summary that holds already writes nothing.
    assert_eq!(thread_states_for(&fx.system(), &fx.ids, &pairs, &|| false).expect("the recompute"), 0);

    let states = fx.rows(STATES, Expr::And(vec![eq("user", &fx.bob), eq("thread", &thread)]));
    assert_eq!(states.len(), 2);
    let folders = ensure_special(&fx.system(), &fx.ids, &fx.bob, &fx.support).expect("the folders");
    let first = text_of(&states[0], "id").to_string();
    let second = text_of(&states[1], "id").to_string();
    for id in [&first, &second] {
        fx.system().update(STATES, id, row(&[("seen", Value::Bool(true))]), None).expect("seen");
    }
    fx.system()
        .update(STATES, &first, row(&[("flagged", Value::Bool(true)), ("folder", text(&folders.archive))]), None)
        .expect("a flag and a move");
    assert_eq!(int_of(&summary()[0], "unread"), 2, "a system() write of a state does not change the summary");

    assert_eq!(thread_states_for(&fx.system(), &fx.ids, &pairs, &|| true).expect("a stopped recompute"), 0, "a stop writes nothing");
    assert_eq!(thread_states_for(&fx.system(), &fx.ids, &pairs, &|| false).expect("the recompute"), 1);
    let rows = summary();
    assert_eq!(rows.len(), 1);
    assert_eq!((int_of(&rows[0], "unread"), int_of(&rows[0], "total"), int_of(&rows[0], "flagged")), (0, 2, 1));
    assert_eq!(text_of(&rows[0], "folders"), "inbox archive");
    assert_eq!(int_of(&rows[0], "latest_at"), T0 + 1);

    // The full recompute of a user gives the same rows.
    assert_eq!(thread_states_of_user(&fx.system(), &fx.ids, &fx.bob, &|| false).expect("the recompute"), 0);

    // No state row left: the summary row is deleted.
    for id in [&first, &second] {
        fx.system().delete(STATES, id, None).expect("the delete");
    }
    assert_eq!(summary().len(), 1, "a delete of a state does not change the summary");
    assert_eq!(thread_states_for(&fx.system(), &fx.ids, &pairs, &|| false).expect("the recompute"), 1);
    assert!(summary().is_empty(), "a pair with no state row has no summary");
}

/// I4 (spec 15.5): a new member of a member group gets a read inbox state row for each message, in batches of 500, and
/// the summaries of each thread; a removed member loses the rows of the mailbox and their summaries.
#[tokio::test]
async fn a_new_group_member_gets_state_rows() {
    let fx = fixture().await;
    let ids = fx.fill().await;
    let all = i64::try_from(ids.len()).expect("a small count");
    let batches = MESSAGE_COUNT.div_ceil(ROWS_PER_BATCH);
    assert_eq!(batches, 3);

    let first = backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill");
    assert_eq!(first, BackfillCount { added: MESSAGE_COUNT, removed: 0, batches });
    assert_eq!((fx.state_count(&fx.ann), fx.state_count(&fx.dan)), (all, 0), "only the members get rows");

    fx.add_dan_to_team();
    let added = backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill");
    assert_eq!(added, BackfillCount { added: MESSAGE_COUNT, removed: 0, batches });
    assert_eq!(fx.state_count(&fx.dan), all);
    assert_eq!(fx.state_messages(&fx.dan), ids.iter().cloned().collect::<BTreeSet<_>>(), "one row for each message");
    let inbox = ensure_special(&fx.system(), &fx.ids, &fx.dan, &fx.support).expect("the folders").inbox;
    let rows = fx.rows(STATES, Expr::And(vec![eq("user", &fx.dan), eq("message", &ids[0])]));
    assert_eq!(rows.len(), 1);
    assert_eq!(text_of(&rows[0], "folder"), inbox);
    assert_eq!(rows[0].get("seen"), Some(&Value::Bool(true)), "a backfilled row is read");
    assert_eq!(text_of(&rows[0], "user_mailbox"), format!("{}:{}", fx.dan, fx.support));
    let summaries = fx.summaries(&fx.dan);
    assert_eq!(summaries.len(), MESSAGE_COUNT / PER_THREAD);
    for summary in &summaries {
        assert_eq!((int_of(summary, "total"), int_of(summary, "unread")), (3, 0));
        assert_eq!(text_of(summary, "folders"), "inbox");
    }

    // A run with nothing to do writes no batch.
    let idle = backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill");
    assert_eq!(idle, BackfillCount::default());

    fx.remove_dan_from_team();
    let removed = backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill");
    assert_eq!(removed, BackfillCount { added: 0, removed: MESSAGE_COUNT, batches });
    assert_eq!(fx.state_count(&fx.dan), 0, "a removed member has no row of the mailbox");
    assert!(fx.summaries(&fx.dan).is_empty(), "nor a summary");
    assert_eq!(fx.state_count(&fx.ann), all, "the other members keep their rows");
}

/// I6: a backfilled row is in the folder that a delivery gives: junk for the verdict `junk`, sent for a sent copy; a
/// draft gets a row only for its writer (twin: the writer gets it, in drafts).
#[tokio::test]
async fn a_backfilled_row_has_the_folder_of_its_message() {
    let fx = fixture().await;
    fx.add_dan_to_team();
    let files = fx.h.cx().files().expect("the files service");
    let raw = b"Subject: x\r\n\r\nbody\r\n";
    let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from_static(raw)), LIMIT).await.expect("the blob");
    let thread = test_id("t-folders");
    let mut ops =
        vec![DataOp::Insert { collection: THREADS.to_string(), row: row(&[("id", text(&thread)), ("mailbox", text(&fx.support))]) }];
    let cases = [("junk", "in", Some("junk"), None), ("sent", "out", None, None), ("draft", "draft", None, Some(&fx.ann))];
    for (number, (name, direction, verdict, sent_by)) in cases.iter().enumerate() {
        let copy = if number == 0 { blob.clone() } else { files.duplicate(&blob).expect("a copy of the blob") };
        let mut fields = vec![
            ("id", text(&test_id(name))),
            ("mailbox", text(&fx.support)),
            ("thread", text(&thread)),
            ("raw", text(&copy.id)),
            ("direction", text(direction)),
            ("received_at", Value::Int(T0)),
            ("size", Value::Int(1)),
        ];
        fields.extend(verdict.map(|verdict| ("verdict", text(verdict))));
        fields.extend(sent_by.map(|user| ("sent_by", text(user))));
        ops.push(DataOp::Insert { collection: MESSAGES.to_string(), row: row(&fields) });
    }
    fx.system().batch(ops).expect("the messages");

    let count = backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill");
    assert_eq!(count, BackfillCount { added: 5, removed: 0, batches: 1 }, "two rows each for junk and sent, one for the draft");
    let folder_of = |user: &str, message: &str| {
        let rows = fx.rows(STATES, Expr::And(vec![eq("user", user), eq("message", &test_id(message))]));
        rows.first().map(|state| text_of(state, "folder").to_string())
    };
    for user in [&fx.ann, &fx.dan] {
        let folders = ensure_special(&fx.system(), &fx.ids, user, &fx.support).expect("the folders");
        assert_eq!(folder_of(user, "junk"), Some(folders.junk.clone()));
        assert_eq!(folder_of(user, "sent"), Some(folders.sent.clone()));
    }
    let ann_drafts = ensure_special(&fx.system(), &fx.ids, &fx.ann, &fx.support).expect("the folders").drafts;
    assert_eq!(folder_of(&fx.ann, "draft"), Some(ann_drafts), "the writer gets the draft");
    assert_eq!(folder_of(&fx.dan, "draft"), None, "another member does not get the draft");
}

/// I6b: a member who has the row of each message that every member gets, and lacks only the row of its own draft, gets
/// that row: its count on the other messages is full, so only the draft tells that it must read its rows.
#[tokio::test]
async fn a_writer_who_lacks_only_its_draft_row_gets_it() {
    let fx = fixture().await;
    let files = fx.h.cx().files().expect("the files service");
    let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from_static(b"Subject: x\r\n\r\nbody\r\n")), LIMIT).await.expect("the blob");
    let thread = test_id("t-draft");
    let mut ops =
        vec![DataOp::Insert { collection: THREADS.to_string(), row: row(&[("id", text(&thread)), ("mailbox", text(&fx.support))]) }];
    for (number, (name, direction)) in [("in1", "in"), ("in2", "in"), ("draft", "draft")].into_iter().enumerate() {
        let copy = if number == 0 { blob.clone() } else { files.duplicate(&blob).expect("a copy of the blob") };
        let mut fields = vec![
            ("id", text(&test_id(name))),
            ("mailbox", text(&fx.support)),
            ("thread", text(&thread)),
            ("raw", text(&copy.id)),
            ("direction", text(direction)),
            ("received_at", Value::Int(T0)),
            ("size", Value::Int(1)),
        ];
        if direction == "draft" {
            fields.push(("sent_by", text(&fx.ann)));
        }
        ops.push(DataOp::Insert { collection: MESSAGES.to_string(), row: row(&fields) });
    }
    fx.system().batch(ops).expect("the messages");
    assert_eq!(backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill").added, 3);

    let draft_row = fx.rows(STATES, Expr::And(vec![eq("user", &fx.ann), eq("message", &test_id("draft"))]));
    assert_eq!(draft_row.len(), 1);
    fx.system().delete(STATES, text_of(&draft_row[0], "id"), None).expect("the delete of the draft row");
    assert_eq!(fx.state_count(&fx.ann), 2, "ann has each in row and lacks only her draft row");

    let count = backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill");
    assert_eq!(count, BackfillCount { added: 1, removed: 0, batches: 1 }, "the draft row comes back");
    assert_eq!(fx.rows(STATES, Expr::And(vec![eq("user", &fx.ann), eq("message", &test_id("draft"))])).len(), 1);
}

/// I7: the full recompute of a user reads the user's rows in pages (1,200 state rows, more than one page) and gives each
/// thread its summary; a stopped recompute writes nothing (twin).
#[tokio::test]
async fn a_full_recompute_of_a_user_reads_pages() {
    let fx = fixture().await;
    fx.fill().await;
    fx.add_dan_to_team();
    backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill");
    let summaries = fx.summaries(&fx.dan);
    assert_eq!(summaries.len(), MESSAGE_COUNT / PER_THREAD);
    for summary in &summaries {
        fx.system().delete(THREAD_STATES, text_of(summary, "id"), None).expect("the delete");
    }
    assert!(fx.summaries(&fx.dan).is_empty());
    assert_eq!(thread_states_of_user(&fx.system(), &fx.ids, &fx.dan, &|| true).expect("a stopped recompute"), 0);
    assert!(fx.summaries(&fx.dan).is_empty(), "a stopped recompute writes nothing");
    let written = thread_states_of_user(&fx.system(), &fx.ids, &fx.dan, &|| false).expect("the recompute");
    assert_eq!(written, MESSAGE_COUNT / PER_THREAD);
    let summaries = fx.summaries(&fx.dan);
    assert_eq!(summaries.len(), MESSAGE_COUNT / PER_THREAD);
    for summary in &summaries {
        assert_eq!((int_of(summary, "total"), int_of(summary, "unread")), (3, 0));
    }
}

/// I8: a mailbox whose backfill fails does not stop the pass: the next mailbox gets its rows. The backfill of `broken`
/// fails because dan cannot get an inbox there: each name that the inbox can take is held by another folder of his.
#[tokio::test]
async fn a_failed_mailbox_does_not_stop_the_pass() {
    let fx = fixture().await;
    let ids = fx.fill().await;
    fx.add_dan_to_team();
    // A test id keeps the order of its name: the pass reads `broken` before `support`.
    let broken = test_id("box-broken");
    assert!(broken < fx.support, "broken comes first");
    fx.insert(MAILBOXES, &[("id", text(&broken)), ("kind", text("shared")), ("name", text("broken"))]);
    fx.insert(
        MEMBERS,
        &[("id", text(&test_id("dan-broken"))), ("mailbox", text(&broken)), ("user", text(&fx.dan)), ("role", text("member"))],
    );
    for number in 1..=8 {
        let name = if number == 1 { "Inbox".to_string() } else { format!("Inbox {number}") };
        let fields =
            [("id", text(&test_id(&format!("dan-f{number}")))), ("mailbox", text(&broken)), ("user", text(&fx.dan)), ("name", text(&name))];
        fx.insert("mailproto/folders", &fields);
    }
    let thread = test_id("t-broken");
    fx.insert(THREADS, &[("id", text(&thread)), ("mailbox", text(&broken))]);
    let files = fx.h.cx().files().expect("the files service");
    let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from_static(b"Subject: x\r\n\r\nbody\r\n")), LIMIT).await.expect("the blob");
    let message = [
        ("id", text(&test_id("m-broken"))),
        ("mailbox", text(&broken)),
        ("thread", text(&thread)),
        ("raw", text(&blob.id)),
        ("direction", text("in")),
        ("received_at", Value::Int(T0)),
        ("size", Value::Int(1)),
    ];
    fx.insert(MESSAGES, &message);
    // The twin: alone, the backfill of `broken` fails.
    assert!(backfill_mailbox(&fx.system(), &fx.ids, &broken).is_err(), "the backfill of broken fails");

    let instance = MailInstance::of_context(fx.h.cx()).expect("an instance");
    assert_eq!(instance.pass_with_hook(&mut |_| {}).expect("the pass"), PassEnd::Failed, "the pass ends and tells of the failure");
    let all = i64::try_from(ids.len()).expect("a small count");
    assert_eq!((fx.state_count(&fx.ann), fx.state_count(&fx.dan)), (all, all), "the mailbox after broken gets its rows");
    assert_eq!(fx.summaries(&fx.dan).len(), MESSAGE_COUNT / PER_THREAD);
}

/// I9: a stop between two batches ends the pass: no second batch is written.
#[tokio::test]
async fn a_stop_ends_the_pass_between_batches() {
    let fx = fixture().await;
    fx.fill().await;
    fx.add_dan_to_team();
    let instance = MailInstance::of_context(fx.h.cx()).expect("an instance");
    let mut calls = Vec::new();
    let ended = instance
        .pass_with_hook(&mut |batches| {
            calls.push(batches);
            if batches == 1 {
                instance.stop();
            }
        })
        .expect("the pass");
    assert_eq!(ended, PassEnd::Stopped, "the stop ended the pass");
    assert_eq!(calls, [0, 1], "the hook ran before the first and the second batch");
    let rows = fx.state_count(&fx.ann) + fx.state_count(&fx.dan);
    assert_eq!(rows, i64::try_from(ROWS_PER_BATCH).expect("a small count"), "one batch only");
    // The twin: with no stop, the pass ends and writes each row.
    let instance = MailInstance::of_context(fx.h.cx()).expect("an instance");
    assert_eq!(instance.pass_with_hook(&mut |_| {}).expect("the pass"), PassEnd::Clean);
    let all = i64::try_from(MESSAGE_COUNT).expect("a small count");
    assert_eq!((fx.state_count(&fx.ann), fx.state_count(&fx.dan)), (all, all));
}

/// I5 (security T8a): the membership is read again before each batch. Dan is removed after the first batch: no row of
/// a later batch is his, and the run ends with no row of his.
#[tokio::test]
async fn a_removal_during_a_run_adds_nothing() {
    let fx = fixture().await;
    let ids = fx.fill().await;
    backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill of ann");
    fx.add_dan_to_team();
    let mut removed = false;
    let mut calls = 0;
    let count = backfill_mailbox_with_hook(&fx.system(), &fx.ids, &fx.support, &mut |batches| {
        calls += 1;
        if batches == 1 && !removed {
            fx.remove_dan_from_team();
            removed = true;
        }
    })
    .expect("the backfill");
    assert!(removed, "the hook ran between two batches");
    assert!(calls > 1);
    assert_eq!(count.added, ROWS_PER_BATCH, "only the first batch adds rows");
    let later: BTreeSet<String> = ids[ROWS_PER_BATCH..].iter().cloned().collect();
    assert!(!later.is_empty());
    assert!(fx.state_messages(&fx.dan).is_disjoint(&later), "no row of a later batch");
    assert_eq!(fx.state_count(&fx.dan), 0, "the rows of the first batch are deleted again");
    assert!(fx.summaries(&fx.dan).is_empty());
}

/// I10 (plan mail-2, Task 15; spec 32, risk 9): the two reads of a backfill whose cost could grow with the place of the
/// page search an index, so each page costs the same. The read of a page of messages after a cursor searches the index
/// (mailbox, id) in id order, with no sort: a search of (mailbox, received_at) reads and sorts each message of the
/// mailbox for each page. The read of the state rows of one member for a chunk of messages searches the unique index
/// (message, user) with both fields: a search of (user, thread) reads each row of the member, and a new member has 500
/// rows more after each page. Each of the two makes a backfill O(M²) in the messages of the mailbox. The plan is not
/// a time: the test has no time bound.
#[tokio::test]
async fn a_backfill_page_reads_by_index_whatever_its_place() {
    let fx = fixture().await;
    let messages: Vec<String> = (0..100).map(|number| test_id(&format!("m{number:04}"))).collect();
    let after = test_id("m0500");
    let [page, states] = read_plans(fx.h.database(), &fx.support, &after, &fx.dan, &messages).expect("the plans");
    assert_eq!(page, ["SEARCH r USING INDEX ix_mailproto_messages:mailbox,id (mailbox=? AND id>?)"], "no sort: {page:#?}");
    assert_eq!(
        states.first().map(String::as_str),
        Some("SEARCH r USING INDEX ix_mailproto_states:message,user (message=? AND user=?)"),
        "{states:#?}"
    );
    // The sort of the state rows is of the rows found: at most one for each of the 100 messages.
    assert!(!states.iter().any(|step| step.starts_with("SCAN") || step.contains("MULTI-INDEX")), "{states:#?}");
}

/// The state rows that each page of a run reads through the data handle (each one is decoded).
fn state_reads(pages: &[PageReads]) -> Vec<usize> {
    pages.iter().map(|page| page.scanned + page.own + page.threads).collect()
}

/// I11 (the cost of a backfill with many members): the backfill of one new member reads no state row of the members who
/// already have their rows. The state rows that each page reads are the same with 1 and with 5 members who have their
/// rows, and the removal of a member reads only the rows of that member. The counts are of rows, not of time: the test
/// has no time bound.
#[tokio::test]
async fn a_backfill_reads_no_row_of_the_members_who_have_theirs() {
    let fx = fixture().await;
    fx.fill().await;
    backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill of ann");

    fx.add_dan_to_team();
    let (count, few) = backfill_mailbox_reads(&fx.system(), &fx.ids, &fx.support).expect("the backfill of dan");
    assert_eq!(count.added, MESSAGE_COUNT, "dan gets each row");

    for name in ["eve", "fay", "gus"] {
        fx.add_member(name);
    }
    backfill_mailbox(&fx.system(), &fx.ids, &fx.support).expect("the backfill of three more members");
    let newcomer = fx.add_member("nell");
    let (count, many) = backfill_mailbox_reads(&fx.system(), &fx.ids, &fx.support).expect("the backfill of the newcomer");
    assert_eq!(count.added, MESSAGE_COUNT, "the newcomer gets each row");
    assert_eq!(fx.state_count(&newcomer), i64::try_from(MESSAGE_COUNT).expect("a small count"));

    assert_eq!(few.len(), many.len(), "the same pages");
    assert!(many[0].members > few[0].members, "the membership grew: {few:?} {many:?}");
    assert_eq!(state_reads(&many), state_reads(&few), "the reads do not grow with the members who have their rows: {few:?} {many:?}");

    fx.remove_dan_from_team();
    let (count, removal) = backfill_mailbox_reads(&fx.system(), &fx.ids, &fx.support).expect("the removal of dan");
    assert_eq!(count.removed, MESSAGE_COUNT);
    let scanned: usize = removal.iter().map(|page| page.scanned).sum();
    assert_eq!(scanned, MESSAGE_COUNT, "only the rows of dan are read to delete them: {removal:?}");
}
