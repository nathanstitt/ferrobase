//! The instance and the thread summaries (plan mail-2, Task 8a; spec 7.4, 15.4; rulings 6 and 50; security T2).
//!
//! Each test starts a `MailHarness`. The shared mailbox `support` has the owner `ann` (a direct row) and the group `team`
//! (a `member` row of the group); `dan` is a user who is not in `team`.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only. Each
//! "refused" case has a twin that passes.
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::{Authority, CollectionName, Expr, Op, Row, Scalar, Value, test_id};
use ferrobase_packages::package_data::{DataOp, PackageData};
use ferrobase_pkg_mailproto::folders::ensure_special;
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

/// The messages of `support` in I7, and the messages of one thread.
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

    fn rows(&self, collection: &str, filter: Expr) -> Vec<Row> {
        self.system().find(collection, Some(&filter), &[], None).expect("the rows")
    }

    /// A read inbox state row of `user` for each message of [`Fx::fill`] (`messages`, in number order). The rows are
    /// fixtures, written in one batch with no summary; the test is of the recompute, not of the delivery.
    fn read_states(&self, user: &str, messages: &[String]) {
        let inbox = ensure_special(&self.system(), &self.ids, user, &self.support).expect("the folders").inbox;
        let mut ops = Vec::new();
        for (number, message) in messages.iter().enumerate() {
            let fields = [
                ("id", text(&test_id(&format!("s{number:04}")))),
                ("message", text(message)),
                ("user", text(user)),
                ("mailbox", text(&self.support)),
                ("thread", text(&test_id(&format!("t{:04}", number / PER_THREAD)))),
                ("folder", text(&inbox)),
                ("user_mailbox", text(&format!("{user}:{}", self.support))),
                ("seen", Value::Bool(true)),
                ("received_at", Value::Int(T0 + i64::try_from(number).expect("a small number"))),
            ];
            ops.push(DataOp::Insert { collection: STATES.to_string(), row: row(&fields) });
        }
        self.system().batch(ops).expect("the state rows");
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
    /// its own copy of one blob. The rows are written in one batch, as fixtures; the test is of the recompute, not of the
    /// delivery. It gives the message ids in id order, which is the number order (a test id keeps the order of its name).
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

/// I7: the full recompute of a user reads the user's rows in pages (1,200 state rows, more than one page) and gives each
/// thread its summary; a stopped recompute writes nothing (twin).
#[tokio::test]
async fn a_full_recompute_of_a_user_reads_pages() {
    let fx = fixture().await;
    let ids = fx.fill().await;
    fx.read_states(&fx.dan, &ids);
    assert!(fx.summaries(&fx.dan).is_empty(), "the fixture rows have no summary");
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
