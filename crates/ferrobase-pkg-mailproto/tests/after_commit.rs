//! The durable work after the commit of an inbound copy (plan mail-3, Task 12; rulings 23, 24, 29, 30; Review Focus 6;
//! controller carries of Task 12; security C27, C50).
//!
//! The fixture: ann, bob and carol (members) and dave (a guest); the personal mailboxes of ann and bob; the shared
//! mailbox `help` (ann `member`, bob `member`, carol `reader`, and a members row of dave); a `profiles` row with
//! `notify = all` for each user; the domain `a.test`. A test calls `receive` with an envelope that it makes, on an
//! instance with an empty `FakeDns`; the filter verdict is set by the test seam of the filter chain.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD` (60 s), on a failure path only.
//! The time is the test clock. A test that lists rows compares sets.
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use ferrobase_data::{Expr, Row, Scalar, Value, test_id};
use ferrobase_js::EntryOutcome;
use ferrobase_js::push::AppPushTarget;
use ferrobase_packages::rust_package::PackageFuture;
use ferrobase_pkg_mailproto::after_commit::{AfterCommitHook, HookError, PassCause, PendingCopy, RunnerCounts};
use ferrobase_pkg_mailproto::dnsbl::DnsblResult;
use ferrobase_pkg_mailproto::filters::InboundPath;
use ferrobase_pkg_mailproto::folders::ensure_special;
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::inbound::{InboundOutcome, StoredCopy, receive};
use ferrobase_pkg_mailproto::instance::MailInstance;
use ferrobase_pkg_mailproto::model::Verdict;
use ferrobase_pkg_mailproto::push_batch::DrainPause;
use ferrobase_pkg_mailproto::route::Recipient;
use ferrobase_pkg_mailproto::smtp::Envelope;
use ferrobase_pkg_mailproto::store::deliver::CopyOutcome;
use ferrobase_pkg_mailproto::test_support::MailHarness;
use serde_json::json;
use tokio::sync::{Notify, watch};

/// The limit of a wait on a failure path only.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The test clock at the start of each test.
const T0: i64 = 1_798_000_000_000;

/// One minute and one day, in milliseconds.
const MINUTE: i64 = 60_000;
const DAY: i64 = 86_400_000;

const MESSAGES: &str = "mailproto/messages";
const STATES: &str = "mailproto/states";
const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const ADDRESSES: &str = "mailproto/addresses";
const DOMAINS: &str = "mailproto/domains";
const PROFILES: &str = "mailproto/profiles";

/// The `mailproto.delivered` entry of the app: it answers its input (so the runner sees what the entry got); with
/// `hold` it holds its place until the gate `hold` opens.
const DELIVERED_CODE: &str = "import { registries } from 'ferrobase:server'
registries.provide('mailproto.delivered', async (input) => {
    if (input.hold) { await __test.wait('hold'); return null }
    return input
})
";

/// A `mailproto.delivered` entry that throws an error with the text `SECRET-BODY-TEXT` (security C50).
const THROWING_CODE: &str = "import { registries } from 'ferrobase:server'
registries.provide('mailproto.delivered', (input) => { throw new Error('SECRET-BODY-TEXT ' + input.subject) })
";

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn eq(name: &str, value: &str) -> Expr {
    Expr::Eq(Box::new(Expr::Field(name.into())), Box::new(Expr::Value(Scalar::Text(value.into()))))
}

fn text_of(row: &Row, name: &str) -> String {
    match row.get(name) {
        Some(Value::Text(value)) => value.clone(),
        other => panic!("{name} is a text: {other:?}"),
    }
}

/// The users of the fixture.
struct Fx {
    h: MailHarness,
    ann: String,
    bob: String,
    carol: String,
    dave: String,
}

fn ann_box() -> String {
    test_id("box-ann")
}

fn bob_box() -> String {
    test_id("box-bob")
}

fn help_box() -> String {
    test_id("help")
}

fn ann() -> (String, Recipient) {
    ("ann@a.test".to_string(), Recipient::Mailbox { mailbox: ann_box(), address: test_id("a-ann") })
}

fn bob() -> (String, Recipient) {
    ("bob@a.test".to_string(), Recipient::Mailbox { mailbox: bob_box(), address: test_id("a-bob") })
}

fn help() -> (String, Recipient) {
    ("help@a.test".to_string(), Recipient::Mailbox { mailbox: help_box(), address: test_id("a-help") })
}

/// The fixture of the module text on the harness `h`.
fn fixture(h: MailHarness) -> Fx {
    h.clock().set(T0);
    let system = h.system();
    let insert = |collection: &str, fields: &[(&str, Value)]| {
        system.insert(collection, row(fields)).unwrap_or_else(|error| panic!("the fixture row of {collection}: {error}"));
    };
    let ann = h.make_user("ann", "admin");
    let bob = h.make_user("bob", "member");
    let carol = h.make_user("carol", "member");
    let dave = h.make_user("dave", "guest");
    let a = test_id("a");
    insert(DOMAINS, &[("id", text(&a)), ("name", text("a.test")), ("status", text("active")), ("inbound", Value::Bool(true))]);
    for (id, user, name) in [(ann_box(), &ann, "ann"), (bob_box(), &bob, "bob")] {
        insert(MAILBOXES, &[("id", text(&id)), ("kind", text("personal")), ("name", text(name)), ("owner", text(user))]);
        insert(
            MEMBERS,
            &[("id", text(&test_id(&format!("own-{name}")))), ("mailbox", text(&id)), ("user", text(user)), ("role", text("owner"))],
        );
        insert(
            ADDRESSES,
            &[("id", text(&test_id(&format!("a-{name}")))), ("local_part", text(name)), ("domain", text(&a)), ("mailbox", text(&id))],
        );
    }
    insert(MAILBOXES, &[("id", text(&help_box())), ("kind", text("shared")), ("name", text("help"))]);
    insert(
        ADDRESSES,
        &[("id", text(&test_id("a-help"))), ("local_part", text("help")), ("domain", text(&a)), ("mailbox", text(&help_box()))],
    );
    for (user, role, name) in
        [(&ann, "member", "h-ann"), (&bob, "member", "h-bob"), (&carol, "reader", "h-carol"), (&dave, "member", "h-dave")]
    {
        insert(MEMBERS, &[("id", text(&test_id(name))), ("mailbox", text(&help_box())), ("user", text(user)), ("role", text(role))]);
    }
    for (user, name) in [(&ann, "p-ann"), (&bob, "p-bob"), (&carol, "p-carol"), (&dave, "p-dave")] {
        insert(PROFILES, &[("id", text(&test_id(name))), ("user", text(user)), ("notify", text("all"))]);
    }
    Fx { h, ann, bob, carol, dave }
}

/// The envelope of a client 192.0.2.1 from `x@b.test` to `rcpts`.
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

/// A message from `Sender <x@b.test>` with `subject` and the `Message-ID` `id`.
fn message(id: &str, subject: &str) -> String {
    format!(
        "From: Sender <x@b.test>\r\nTo: Ann <ann@a.test>\r\nSubject: {subject}\r\nMessage-ID: <{id}@b.test>\r\n\
         Date: Wed, 23 Dec 2026 10:00:00 +0000\r\n\r\nHello there.\r\n"
    )
}

/// Sets the verdict of each later delivery of `inst` to `verdict`.
fn verdict(inst: &MailInstance, verdict: Verdict) {
    inst.set_filter_override(Arc::new(move |mut result| {
        result.verdict = verdict;
        result.action = verdict;
        result
    }));
}

/// `receive` of a message with `id` and `subject` to `rcpts` (an `accept` verdict unless the test set another).
async fn deliver(inst: &Arc<MailInstance>, rcpts: Vec<(String, Recipient)>, id: &str, subject: &str) -> InboundOutcome {
    receive(inst, envelope(rcpts), Bytes::from(message(id, subject)), InboundPath::Smtp).await
}

/// The message id and thread of each stored copy of `outcome`, in order.
fn stored(outcome: &InboundOutcome) -> Vec<(String, String)> {
    match outcome {
        InboundOutcome::Stored { copies, .. } => copies
            .iter()
            .filter_map(|(_, copy)| match copy {
                CopyOutcome::Stored { message, thread } => Some((message.clone(), thread.clone().unwrap_or_default())),
                CopyOutcome::Duplicate { .. } => None,
            })
            .collect(),
        other => panic!("not stored: {other:?}"),
    }
}

/// The id of the one stored copy of `outcome`.
fn one(outcome: &InboundOutcome) -> String {
    let copies = stored(outcome);
    let [(message, _)] = copies.as_slice() else { panic!("one copy: {outcome:?}") };
    message.clone()
}

/// One row of `_mailproto_after_commit`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Pending {
    kind: String,
    message: String,
    user: String,
    attempts: i64,
    next_at: i64,
}

/// Each row of `_mailproto_after_commit`.
fn pending(h: &MailHarness) -> Vec<Pending> {
    h.cx()
        .db()
        .read(|conn| {
            let mut statement = conn.prepare("SELECT kind, message, user, attempts, next_at FROM _mailproto_after_commit")?;
            let rows = statement.query_map([], |row| {
                Ok(Pending { kind: row.get(0)?, message: row.get(1)?, user: row.get(2)?, attempts: row.get(3)?, next_at: row.get(4)? })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("the read of the pending rows")
}

/// The (kind, message, user) of each row of `_mailproto_after_commit`.
fn keys(h: &MailHarness) -> BTreeSet<(String, String, String)> {
    pending(h).into_iter().map(|row| (row.kind, row.message, row.user)).collect()
}

/// The rows of `message`.
fn rows_of(h: &MailHarness, message: &str) -> Vec<Pending> {
    pending(h).into_iter().filter(|row| row.message == message).collect()
}

fn key(kind: &str, message: &str, user: &str) -> (String, String, String) {
    (kind.to_string(), message.to_string(), user.to_string())
}

/// Waits until the counts of the runner of `inst` meet `done`.
async fn wait_counts(inst: &MailInstance, what: &str, done: impl Fn(&RunnerCounts) -> bool) {
    let mut counts = inst.after_commit.counts();
    tokio::time::timeout(HANG_GUARD, counts.wait_for(|counts| done(counts)))
        .await
        .unwrap_or_else(|_| panic!("{what} in the hang guard"))
        .expect("the runner is there");
}

/// Wakes the runner of `inst` (a new start), waits for its first pass, and checks that the first pass was the start
/// pass: a runner with no start pass makes the wake its first pass (review M2).
async fn first_pass_is_the_start(inst: &MailInstance) {
    inst.after_commit.wake();
    wait_counts(inst, "the first pass", |counts| counts.passes >= 1).await;
    assert_eq!(inst.after_commit.counts().borrow().first, Some(PassCause::Start), "the first pass is the start pass");
}

/// Stops `inst` and waits for each of `tasks`.
async fn stop(inst: &MailInstance, tasks: Vec<tokio::task::JoinHandle<()>>) {
    inst.stop();
    for task in tasks {
        tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("no panic");
    }
}

/// What a test hook does.
#[derive(Debug, Clone, Copy)]
enum Act {
    Done,
    Panic,
    Retry,
    Permanent,
}

/// One call of a [`Recorder`]: the message id and the [`StoredCopy::load`] of the message.
type Call = (String, Option<StoredCopy>);

/// A hook of the tests: it records the message id and the [`StoredCopy::load`] of each call. It wants each copy whose
/// subject is not `skip`.
struct Recorder {
    kind: &'static str,
    act: Act,
    skip: Option<&'static str>,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl Recorder {
    fn new(kind: &'static str, act: Act) -> Arc<Recorder> {
        Arc::new(Recorder { kind, act, skip: None, calls: Arc::default() })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn messages(&self) -> Vec<String> {
        self.calls().into_iter().map(|(message, _)| message).collect()
    }
}

impl AfterCommitHook for Recorder {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn wants(&self, copy: &PendingCopy<'_>) -> bool {
        self.skip != Some(copy.parsed.subject.as_str())
    }

    fn run<'a>(&'a self, inst: &'a Arc<MailInstance>, message: &'a str) -> PackageFuture<'a, Result<(), HookError>> {
        Box::pin(async move {
            let copy = StoredCopy::load(inst, message).await.expect("the load of the copy");
            self.calls.lock().unwrap_or_else(PoisonError::into_inner).push((message.to_string(), copy));
            match self.act {
                Act::Done => Ok(()),
                Act::Panic => panic!("the test hook fails"),
                Act::Retry => Err(HookError::Retry),
                Act::Permanent => Err(HookError::Permanent),
            }
        })
    }
}

fn hooks(list: &[&Arc<Recorder>]) -> Vec<Arc<dyn AfterCommitHook>> {
    list.iter().map(|hook| Arc::clone(*hook) as Arc<dyn AfterCommitHook>).collect()
}

/// A hook of the tests that holds its call: it wants each copy with the subject `only`. With `retry_first` its first
/// call answers `Retry`. Each other call counts itself in `entered`, then waits for `release`. A call whose future is
/// dropped before it ends sets `dropped`.
struct GateHook {
    only: &'static str,
    retry_first: bool,
    entered: watch::Sender<usize>,
    release: Notify,
    dropped: watch::Sender<bool>,
    calls: AtomicUsize,
}

impl GateHook {
    fn new(only: &'static str, retry_first: bool) -> Arc<GateHook> {
        Arc::new(GateHook {
            only,
            retry_first,
            entered: watch::Sender::new(0),
            release: Notify::new(),
            dropped: watch::Sender::new(false),
            calls: AtomicUsize::new(0),
        })
    }

    /// Waits until `count` held calls have started.
    async fn wait_entered(&self, count: usize) {
        let mut entered = self.entered.subscribe();
        tokio::time::timeout(HANG_GUARD, entered.wait_for(|entered| *entered >= count))
            .await
            .expect("the held call in the hang guard")
            .expect("the hook is there");
    }

    /// Waits until a held call was dropped before its end.
    async fn wait_dropped(&self) {
        let mut dropped = self.dropped.subscribe();
        tokio::time::timeout(HANG_GUARD, dropped.wait_for(|dropped| *dropped))
            .await
            .expect("the drop of the held call in the hang guard")
            .expect("the hook is there");
    }
}

/// Sets `dropped` of its hook at its drop, unless the call ended.
struct DropFlag<'a> {
    hook: &'a GateHook,
    ended: bool,
}

impl Drop for DropFlag<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.hook.dropped.send_replace(true);
        }
    }
}

impl AfterCommitHook for GateHook {
    fn kind(&self) -> &'static str {
        "test.gate"
    }

    fn wants(&self, copy: &PendingCopy<'_>) -> bool {
        copy.parsed.subject == self.only
    }

    fn run<'a>(&'a self, _inst: &'a Arc<MailInstance>, _message: &'a str) -> PackageFuture<'a, Result<(), HookError>> {
        Box::pin(async move {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.retry_first && call == 0 {
                return Err(HookError::Retry);
            }
            let mut flag = DropFlag { hook: self, ended: false };
            self.entered.send_modify(|entered| *entered += 1);
            self.release.notified().await;
            flag.ended = true;
            Ok(())
        })
    }
}

/// The `warn` lines `event` of `log`, with the field `kind` when given.
fn lines<'a>(log: &'a ferrobase_testlog::Captured, event: &str, kind: Option<&str>) -> Vec<&'a ferrobase_testlog::Event> {
    log.events.iter().filter(|line| line.field("event") == Some(event) && (kind.is_none() || line.field("kind") == kind)).collect()
}

/// N1: two hooks that want each copy each get the message id once, and `StoredCopy::load` gives the copy's mailbox and
/// users; a hook whose `wants` is false gets no row (twin: the same hook gets one for another subject); a hook that
/// panics in its future is caught (the others still run), writes one `warn` line `mail_hook_failed`, and its row goes.
#[tokio::test]
async fn hooks_run_after_the_reply() {
    let fx = fixture(MailHarness::start(&[]).await.with_after_commit_paused());
    let first = Arc::new(Recorder { kind: "test.first", act: Act::Done, skip: Some("skip"), calls: Arc::default() });
    let second = Recorder::new("test.second", Act::Done);
    let panics = Recorder::new("test.panic", Act::Panic);
    let inst = fx.h.offline_instance_with(hooks(&[&first, &second, &panics]));
    verdict(&inst, Verdict::Accept);
    let m1 = one(&deliver(&inst, vec![ann()], "n1a", "Hello").await);
    assert!(first.calls().is_empty() && second.calls().is_empty(), "nothing runs before the runner");

    let (log, _) = ferrobase_testlog::capture_async(inst.after_commit.run_due(&inst)).await;
    for hook in [&first, &second] {
        let calls = hook.calls();
        let [(message, Some(copy))] = calls.as_slice() else { panic!("one call of {}: {calls:?}", hook.kind) };
        assert_eq!(message, &m1);
        assert_eq!((copy.message.as_str(), copy.mailbox.as_str()), (m1.as_str(), ann_box().as_str()));
        assert_eq!(copy.users, std::slice::from_ref(&fx.ann));
        assert_eq!(copy.subject, "Hello");
        // `parts` and `auth` are stored json, so the load reads them as their stored text.
        assert!(!copy.parts.is_empty(), "the parts of the row: {copy:?}");
        assert!(copy.auth.is_some(), "the results of the row: {copy:?}");
    }
    assert_eq!(panics.messages(), std::slice::from_ref(&m1), "the panicking hook was called");
    let failed = lines(&log, "mail_hook_failed", Some("test.panic"));
    assert_eq!(failed.len(), 1, "{:?}", log.events);
    assert_eq!(failed[0].level, tracing::Level::WARN);
    assert_eq!(failed[0].field("code"), Some("panic"));
    let hook_rows: Vec<_> = rows_of(&fx.h, &m1).into_iter().filter(|row| row.kind.starts_with("test.")).collect();
    assert!(hook_rows.is_empty(), "each hook row is gone: {hook_rows:?}");

    let m2 = one(&deliver(&inst, vec![ann()], "n1b", "skip").await);
    let kinds: BTreeSet<String> = rows_of(&fx.h, &m2).into_iter().map(|row| row.kind).collect();
    assert!(!kinds.contains("test.first"), "a hook that does not want the copy has no row: {kinds:?}");
    assert!(kinds.contains("test.second") && kinds.contains("test.panic"), "the twin hooks have rows: {kinds:?}");
}

/// N2 (ruling 23): with `notifyBatch = 1h` two messages for ann are two entries; the first message moves to the
/// archive, so the drain sends one push with the sender title and the subject. A user with `notify = off` and a junk
/// copy add nothing.
#[tokio::test]
async fn the_batch_drops_moved_mail() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let m1 = one(&deliver(&inst, vec![ann()], "n2a", "First").await);
    let m2 = one(&deliver(&inst, vec![ann()], "n2b", "Second").await);
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.push_batch.pending(&fx.ann), 2);

    let system = fx.h.system();
    let archive = ensure_special(&system, &ClockIds::new(fx.h.cx().clock()), &ann_box()).expect("the folders").archive;
    let state = system.find(STATES, Some(&eq("message", &m1)), &[], None).expect("the read");
    let [state] = state.as_slice() else { panic!("one state row") };
    system.update(STATES, &text_of(state, "id"), row(&[("folder", text(&archive))]), None).expect("the move");
    assert_eq!(inst.push_batch.drain(&inst).await, 1);
    let requests = fx.h.push().requests();
    let [request] = requests.as_slice() else { panic!("one push: {requests:?}") };
    assert_eq!(request.target, AppPushTarget::Users(vec![fx.ann.clone()]));
    assert_eq!(request.title.as_deref(), Some("New mail from Sender"));
    assert_eq!(request.body.as_deref(), Some("Second"));
    assert_eq!(request.data.get("message"), Some(&m2));
    assert!(keys(&fx.h).iter().all(|(kind, _, _)| kind != "push"), "the drain deleted each push row: {:?}", keys(&fx.h));

    let profile = test_id("p-bob");
    system.update(PROFILES, &profile, row(&[("notify", text("off"))]), None).expect("notify off");
    let m3 = one(&deliver(&inst, vec![bob()], "n2c", "Third").await);
    verdict(&inst, Verdict::Junk);
    let m4 = one(&deliver(&inst, vec![ann()], "n2d", "Fourth").await);
    inst.after_commit.run_due(&inst).await;
    assert_eq!((inst.push_batch.pending(&fx.bob), inst.push_batch.pending(&fx.ann)), (0, 0));
    for message in [&m3, &m4] {
        assert!(rows_of(&fx.h, message).iter().all(|row| row.kind != "push"), "no push row of {message}");
    }
}

/// N2b (owner decision 2026-12-22): one message to the shared mailbox `help` is one entry for each member (a reader
/// too) and none for the guest. bob reads it: the one shared state row is `seen`, so the drain sends no push to anyone
/// and each entry and row goes. The twin with no read sends one push to each member.
#[tokio::test]
async fn one_shared_row_decides_for_each_member() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let m1 = one(&deliver(&inst, vec![help()], "n2e", "Shared").await);
    inst.after_commit.run_due(&inst).await;
    let counts = |inst: &MailInstance| [&fx.ann, &fx.bob, &fx.carol, &fx.dave].map(|user| inst.push_batch.pending(user));
    assert_eq!(counts(&inst), [1, 1, 1, 0]);

    let states = fx.h.system().find(STATES, Some(&eq("message", &m1)), &[], None).expect("the read");
    let [state] = states.as_slice() else { panic!("one shared state row") };
    fx.h.as_user(&fx.bob).update(STATES, &text_of(state, "id"), row(&[("seen", Value::Bool(true))]), None).expect("bob reads it");
    assert_eq!(inst.push_batch.drain(&inst).await, 0);
    assert!(fx.h.push().requests().is_empty(), "no push");
    assert_eq!(counts(&inst), [0, 0, 0, 0]);
    assert!(rows_of(&fx.h, &m1).iter().all(|row| row.kind != "push"), "each push row is gone");

    let m2 = one(&deliver(&inst, vec![help()], "n2f", "Shared again").await);
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.push_batch.drain(&inst).await, 3);
    let users: BTreeSet<String> =
        fx.h.push()
            .requests()
            .iter()
            .flat_map(|request| match &request.target {
                AppPushTarget::Users(users) => users.clone(),
                AppPushTarget::Devices(_) => Vec::new(),
            })
            .collect();
    assert_eq!(users, BTreeSet::from([fx.ann.clone(), fx.bob.clone(), fx.carol.clone()]));
    assert!(rows_of(&fx.h, &m2).iter().all(|row| row.kind != "push"));
}

/// N2c (C-I1 of the final review): the drain reads the push users of each mailbox again. A message to `help` gives an
/// entry to ann, bob and carol; before the drain, one of them stops being a push user. That user gets no push, and the
/// twins (the other two members) get theirs. The cases: a member row removed (bob), a member made a guest (carol),
/// `profiles.notify` set to `off` (ann), and a deleted user (carol). Each push row goes.
#[tokio::test]
async fn the_drain_reads_the_push_users_again() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let system = fx.h.system();
    let pushed_users = |h: &MailHarness, from: usize| -> BTreeSet<String> {
        h.push()
            .requests()
            .get(from..)
            .unwrap_or_default()
            .iter()
            .flat_map(|request| match &request.target {
                AppPushTarget::Users(users) => users.clone(),
                AppPushTarget::Devices(_) => Vec::new(),
            })
            .collect()
    };
    let round = |name: &'static str| {
        let inst = Arc::clone(&inst);
        let fx = &fx;
        async move {
            let message = one(&deliver(&inst, vec![help()], name, "Shared").await);
            inst.after_commit.run_due(&inst).await;
            let counts = [&fx.ann, &fx.bob, &fx.carol].map(|user| inst.push_batch.pending(user));
            assert_eq!(counts, [1, 1, 1], "{name}: an entry for each push user");
            message
        }
    };

    // A removed member row: bob.
    let m1 = round("n2g").await;
    system.delete(MEMBERS, &test_id("h-bob"), None).expect("bob leaves help");
    let before = fx.h.push().requests().len();
    assert_eq!(inst.push_batch.drain(&inst).await, 2);
    assert_eq!(pushed_users(&fx.h, before), BTreeSet::from([fx.ann.clone(), fx.carol.clone()]), "no push to a removed member");
    assert!(rows_of(&fx.h, &m1).iter().all(|row| row.kind != "push"), "each push row is gone");
    let member =
        row(&[("id", text(&test_id("h-bob2"))), ("mailbox", text(&help_box())), ("user", text(&fx.bob)), ("role", text("member"))]);
    system.insert(MEMBERS, member).expect("bob is back");

    // A member made a guest: carol.
    round("n2h").await;
    fx.h.set_role(&fx.carol, "guest");
    let before = fx.h.push().requests().len();
    assert_eq!(inst.push_batch.drain(&inst).await, 2);
    assert_eq!(pushed_users(&fx.h, before), BTreeSet::from([fx.ann.clone(), fx.bob.clone()]), "no push to a guest");
    fx.h.set_role(&fx.carol, "member");

    // `notify = off`: ann.
    round("n2i").await;
    system.update(PROFILES, &test_id("p-ann"), row(&[("notify", text("off"))]), None).expect("notify off");
    let before = fx.h.push().requests().len();
    assert_eq!(inst.push_batch.drain(&inst).await, 2);
    assert_eq!(pushed_users(&fx.h, before), BTreeSet::from([fx.bob.clone(), fx.carol.clone()]), "no push with notify off");
    system.update(PROFILES, &test_id("p-ann"), row(&[("notify", text("all"))]), None).expect("notify all");

    // A deleted user: carol.
    round("n2j").await;
    fx.h.delete_user(&fx.carol).await;
    let before = fx.h.push().requests().len();
    assert_eq!(inst.push_batch.drain(&inst).await, 2);
    assert_eq!(pushed_users(&fx.h, before), BTreeSet::from([fx.ann.clone(), fx.bob.clone()]), "no push to a deleted user");
    assert!(keys(&fx.h).iter().all(|(kind, _, _)| kind != "push"), "each push row is gone: {:?}", keys(&fx.h));
}

/// N11 (ruling 23): `notifyBatch = 0s` starts with no panic, and a message gives one push after its commit with no
/// drain call. The twin with `1h` has no push before the drain.
#[tokio::test]
async fn a_zero_batch_drains_at_once() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "0s")]).await);
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let tasks = inst.start_after_commit();
    let m1 = one(&deliver(&inst, vec![ann()], "n11a", "Now").await);
    let mut sent = fx.h.push().watch();
    tokio::time::timeout(HANG_GUARD, sent.wait_for(|requests| !requests.is_empty()))
        .await
        .expect("a push in the hang guard")
        .expect("watch");
    let requests = fx.h.push().requests();
    let [request] = requests.as_slice() else { panic!("one push: {requests:?}") };
    assert_eq!(request.data.get("message"), Some(&m1));
    stop(&inst, tasks).await;

    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await);
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let tasks = inst.start_after_commit();
    deliver(&inst, vec![ann()], "n11b", "Later").await;
    wait_counts(&inst, "the push row in the batch", |counts| counts.batched >= 1).await;
    assert!(fx.h.push().requests().is_empty(), "no push before the drain");
    assert_eq!(inst.push_batch.drain(&inst).await, 1);
    assert_eq!(fx.h.push().requests().len(), 1);
    stop(&inst, tasks).await;
}

/// N3 (B6, at crate level): a push to a user with no device (`sent == 0`) is no error: no `mail_push_failed` line, and
/// the row goes. The twin with a device is the same.
#[tokio::test]
async fn no_device_is_no_error() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    for (id, device) in [("n3a", false), ("n3b", true)] {
        if device {
            fx.h.push().add_device(&fx.ann);
        }
        let m = one(&deliver(&inst, vec![ann()], id, "Hello").await);
        inst.after_commit.run_due(&inst).await;
        let (log, sent) = ferrobase_testlog::capture_async(inst.push_batch.drain(&inst)).await;
        assert_eq!(sent, 1, "the push service answered");
        assert!(lines(&log, "mail_push_failed", None).is_empty(), "{:?}", log.events);
        assert!(rows_of(&fx.h, &m).iter().all(|row| row.kind != "push"));
    }
}

/// Task 12 re-review N2: a push service whose send panics. The drain catches the panic in the task of the send and writes
/// one `warn` line `mail_push_failed` with the code `task_failed`; no task of the send is left, and the push row goes. The
/// twin: the same send with no panic writes no such line and counts one push.
#[tokio::test]
async fn a_panicking_push_service_is_one_warn_line() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    for (id, panics) in [("n2-a", false), ("n2-b", true)] {
        fx.h.push().set_panics(panics);
        let m = one(&deliver(&inst, vec![ann()], id, "Panic").await);
        inst.after_commit.run_due(&inst).await;
        let (log, sent) = ferrobase_testlog::capture_async(inst.push_batch.drain(&inst)).await;
        let failed: Vec<_> = lines(&log, "mail_push_failed", None)
            .into_iter()
            .filter(|line| line.field("code") == Some("task_failed") && line.level == tracing::Level::WARN)
            .collect();
        assert_eq!((sent, failed.len()), (usize::from(!panics), usize::from(panics)), "{id}: {:?}", log.events);
        assert_eq!(fx.h.push().live_sends(), 0, "{id}: no task of the send is left");
        assert!(rows_of(&fx.h, &m).iter().all(|row| row.kind != "push"), "{id}: {:?}", rows_of(&fx.h, &m));
    }
}

/// N7 (Review Focus 6) with N4c and N4d: the crash seam cuts between the commit and the run. The commit holds exactly one
/// `delivered`, one `push` (ann) and one hook row, and nothing ran. A restart runs each one time: `mailproto.delivered`
/// gets `{ message, mailbox, thread, users, verdict }`, the hook runs, and ann has one entry; the drain sends one push
/// with the collapse key `mail` and the data `{ mailbox, message }`, and no row of the message is left. A second restart
/// runs nothing.
#[tokio::test]
async fn a_crash_after_the_commit_loses_no_work() {
    let fx = fixture(MailHarness::with_registry(&[("notifyBatch", "1h")], DELIVERED_CODE).await.with_after_commit_paused());
    let hook = Recorder::new("test.hook", Act::Done);
    let inst = fx.h.offline_instance_with(hooks(&[&hook]));
    verdict(&inst, Verdict::Accept);
    let outcome = deliver(&inst, vec![ann()], "n7", "Crash").await;
    let [(m1, thread)] = stored(&outcome).try_into().unwrap_or_else(|copies: Vec<_>| panic!("one copy: {copies:?}"));
    assert_eq!(keys(&fx.h), BTreeSet::from([key("delivered", &m1, ""), key("push", &m1, &fx.ann), key("test.hook", &m1, "")]));
    assert!(hook.calls().is_empty() && inst.after_commit.delivered_calls().is_empty(), "nothing ran");
    assert_eq!(inst.push_batch.pending(&fx.ann), 0);

    let (second, tasks) = fx.h.restart(&inst, Vec::new()).await;
    first_pass_is_the_start(&second).await;
    let calls = second.after_commit.delivered_calls();
    let [answers] = calls.as_slice() else { panic!("one delivered call: {calls:?}") };
    let expected = json!({ "message": m1, "mailbox": ann_box(), "thread": thread, "users": [fx.ann], "verdict": "accept" });
    let outcomes: Vec<_> = answers.iter().map(|answer| (answer.package.as_str().to_string(), answer.outcome.clone())).collect();
    assert_eq!(outcomes, [("crm".to_string(), EntryOutcome::Answered(expected))]);
    assert_eq!(hook.messages(), std::slice::from_ref(&m1));
    assert_eq!(second.push_batch.pending(&fx.ann), 1);
    assert_eq!(second.push_batch.drain(&second).await, 1);
    let requests = fx.h.push().requests();
    let [request] = requests.as_slice() else { panic!("one push: {requests:?}") };
    assert_eq!(request.collapse_key.as_deref(), Some("mail"));
    assert_eq!(
        request.data,
        [("mailbox".to_string(), ann_box()), ("message".to_string(), m1.clone())].into_iter().collect::<std::collections::BTreeMap<_, _>>()
    );
    assert!(rows_of(&fx.h, &m1).is_empty(), "no row is left: {:?}", rows_of(&fx.h, &m1));

    let (third, tasks) = fx.h.restart(&second, tasks).await;
    first_pass_is_the_start(&third).await;
    assert!(third.after_commit.delivered_calls().is_empty(), "the second restart runs nothing");
    assert_eq!(hook.messages(), [m1]);
    stop(&third, tasks).await;
}

/// N8: the twin of N7 with no crash: the running runner gets the wake, each recorder gets one call, and no row is left
/// after the drain.
#[tokio::test]
async fn the_twin_with_no_crash() {
    let fx = fixture(MailHarness::with_registry(&[("notifyBatch", "1h")], DELIVERED_CODE).await);
    let hook = Recorder::new("test.hook", Act::Done);
    let inst = fx.h.offline_instance_with(hooks(&[&hook]));
    verdict(&inst, Verdict::Accept);
    let tasks = inst.start_after_commit();
    let m1 = one(&deliver(&inst, vec![ann()], "n8", "Running").await);
    wait_counts(&inst, "the work of the copy", |counts| counts.done >= 2 && counts.batched >= 1).await;
    assert_eq!(inst.after_commit.delivered_calls().len(), 1);
    assert_eq!(hook.messages(), std::slice::from_ref(&m1));
    assert_eq!(inst.push_batch.drain(&inst).await, 1);
    assert!(rows_of(&fx.h, &m1).is_empty(), "no row is left: {:?}", rows_of(&fx.h, &m1));
    stop(&inst, tasks).await;
}

/// N9: a busy `mailproto.delivered` entry keeps its row with `attempts = 1` and `next_at` one minute later; one minute
/// later the call answers and the row goes.
#[tokio::test]
async fn busy_keeps_the_row() {
    let fx = fixture(MailHarness::with_one_registry_place(&[], DELIVERED_CODE).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let m1 = one(&deliver(&inst, vec![ann()], "n9", "Busy").await);
    let pool = fx.h.js_pool().expect("the pool");
    let holder = Arc::clone(&pool);
    let held = ferrobase_spawn::spawn(async move {
        holder.call_registry("mailproto.delivered", &json!({ "hold": true }), None).await.map(|answers| answers.len())
    });
    let waiter = Arc::clone(&pool);
    ferrobase_spawn::spawn_blocking(move || waiter.wait_for_counts(|counts| counts.shared_calls == 1)).await.expect("the wait");

    inst.after_commit.run_due(&inst).await;
    let delivered: Vec<_> = rows_of(&fx.h, &m1).into_iter().filter(|row| row.kind == "delivered").collect();
    let [row] = delivered.as_slice() else { panic!("the row stays: {delivered:?}") };
    assert_eq!((row.attempts, row.next_at), (1, T0 + MINUTE));

    pool.open_for_tests("hold");
    tokio::time::timeout(HANG_GUARD, held).await.expect("the held call ends").expect("no panic").expect("the call");
    fx.h.clock().set(T0 + MINUTE);
    inst.after_commit.run_due(&inst).await;
    assert!(rows_of(&fx.h, &m1).iter().all(|row| row.kind != "delivered"), "the row is gone");
    let calls = inst.after_commit.delivered_calls();
    let outcomes: Vec<_> = calls.iter().flatten().map(|answer| matches!(answer.outcome, EntryOutcome::Busy)).collect();
    assert_eq!(outcomes, [true, false], "busy, then answered");
}

/// N9b: a hook that answers `Retry` keeps its row as a busy entry does, and at 24 h + 1 min the row goes with one `warn`
/// line `mail_after_commit_dropped` (the twin, a retry before 24 h, stays); `Permanent` deletes its row at once with one `warn` line
/// `mail_hook_failed`. A row of a kind that no hook of the instance has stays and is dropped at 24 h + 1 min the same
/// way.
#[tokio::test]
async fn retries_end_after_a_day() {
    let fx = fixture(MailHarness::start(&[]).await.with_after_commit_paused());
    let retry = Recorder::new("test.retry", Act::Retry);
    let permanent = Recorder::new("test.permanent", Act::Permanent);
    let later = Recorder::new("nohook", Act::Done);
    let writer = fx.h.offline_instance_with(hooks(&[&retry, &permanent, &later]));
    verdict(&writer, Verdict::Accept);
    let m1 = one(&deliver(&writer, vec![ann()], "n9b", "Retry").await);
    // The runner of an instance with no hook of the kind `nohook` (a hook of a later build).
    let inst = fx.h.offline_instance_with(hooks(&[&retry, &permanent]));
    let attempts = |kind: &str| rows_of(&fx.h, &m1).into_iter().find(|row| row.kind == kind).map(|row| (row.attempts, row.next_at));

    let (log, _) = ferrobase_testlog::capture_async(inst.after_commit.run_due(&inst)).await;
    assert_eq!(attempts("test.retry"), Some((1, T0 + MINUTE)));
    assert_eq!(attempts("nohook"), Some((1, T0 + MINUTE)));
    assert_eq!(attempts("test.permanent"), None);
    let failed = lines(&log, "mail_hook_failed", Some("test.permanent"));
    assert_eq!(failed.len(), 1, "{:?}", log.events);
    assert_eq!(failed[0].field("code"), Some("permanent"));
    assert!(later.calls().is_empty(), "the hook of the other instance never runs");

    // The second retry (5 min) is due at 24 h + 1 min; a run before 24 h keeps the row.
    fx.h.clock().set(T0 + DAY - 4 * MINUTE);
    inst.after_commit.run_due(&inst).await;
    assert_eq!(attempts("test.retry"), Some((2, T0 + DAY + MINUTE)), "before 24 h the row stays");
    assert_eq!(attempts("nohook"), Some((2, T0 + DAY + MINUTE)));

    fx.h.clock().set(T0 + DAY + MINUTE);
    let (log, _) = ferrobase_testlog::capture_async(inst.after_commit.run_due(&inst)).await;
    for kind in ["test.retry", "nohook"] {
        assert_eq!(attempts(kind), None, "the {kind} row is dropped");
        let dropped = lines(&log, "mail_after_commit_dropped", Some(kind));
        assert_eq!(dropped.len(), 1, "{:?}", log.events);
        assert_eq!(dropped[0].level, tracing::Level::WARN);
        assert_eq!(dropped[0].field("id"), Some(m1.as_str()));
    }
}

/// N9c: a row whose message a writer deleted goes with no call; the twin with the message present gets its call.
#[tokio::test]
async fn a_deleted_message_gets_no_call() {
    let fx = fixture(MailHarness::start(&[]).await.with_after_commit_paused());
    let hook = Recorder::new("test.hook", Act::Done);
    let inst = fx.h.offline_instance_with(hooks(&[&hook]));
    verdict(&inst, Verdict::Accept);
    let gone = one(&deliver(&inst, vec![ann()], "n9c1", "Gone").await);
    let kept = one(&deliver(&inst, vec![ann()], "n9c2", "Kept").await);
    fx.h.system().delete(MESSAGES, &gone, None).expect("the delete of the message");
    inst.after_commit.run_due(&inst).await;
    assert_eq!(hook.messages(), [kept]);
    assert!(rows_of(&fx.h, &gone).is_empty(), "each row of the deleted message is gone: {:?}", rows_of(&fx.h, &gone));
}

/// N6c (carry 2): a `mailproto.delivered` entry that throws keeps the mail, writes one `warn` line
/// `mail_delivered_failed` that names the package, and its row goes. No captured event (its message, a field or a field
/// of a span) and no span holds the text of the throw or the subject (security C50).
#[tokio::test]
async fn a_failing_delivered_entry_keeps_the_mail() {
    let fx = fixture(MailHarness::with_registry(&[], THROWING_CODE).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let m1 = one(&deliver(&inst, vec![ann()], "n6c", "secret-q4-salaries").await);
    let (log, _) = ferrobase_testlog::capture_async(inst.after_commit.run_due(&inst)).await;
    let failed = lines(&log, "mail_delivered_failed", None);
    assert_eq!(failed.len(), 1, "{:?}", log.events);
    assert_eq!(failed[0].level, tracing::Level::WARN);
    assert_eq!(failed[0].field("package"), Some("crm"));
    assert_eq!(failed[0].field("id"), Some(m1.as_str()));
    for needle in ["SECRET-BODY-TEXT", "secret-q4-salaries"] {
        let held = |map: &std::collections::BTreeMap<String, String>| map.values().any(|value| value.contains(needle));
        let in_events = log
            .events
            .iter()
            .any(|event| event.message.contains(needle) || held(&event.fields) || event.spans.iter().any(|(_, fields)| held(fields)));
        assert!(!in_events && !log.spans.iter().any(|span| held(&span.fields)), "a captured line holds {needle}: {:?}", log.events);
    }
    assert!(rows_of(&fx.h, &m1).iter().all(|row| row.kind != "delivered"), "the row is gone");
    assert!(fx.h.system().get(MESSAGES, &m1).expect("the read").is_some(), "the mail stays");
}

/// N10: a push row survives a restart before the drain: the new instance loads it into its batch; the drain sends one
/// push and deletes it; one more restart has no entry.
#[tokio::test]
async fn a_push_row_survives_a_restart() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await);
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let tasks = inst.start_after_commit();
    let m1 = one(&deliver(&inst, vec![ann()], "n10", "Survive").await);
    wait_counts(&inst, "the push row in the batch", |counts| counts.batched >= 1).await;
    assert_eq!(inst.push_batch.pending(&fx.ann), 1);

    let (second, tasks) = fx.h.restart(&inst, tasks).await;
    first_pass_is_the_start(&second).await;
    assert_eq!(second.push_batch.pending(&fx.ann), 1, "loaded from its row");
    assert_eq!(second.push_batch.drain(&second).await, 1);
    assert!(rows_of(&fx.h, &m1).iter().all(|row| row.kind != "push"), "the row is gone");

    let (third, tasks) = fx.h.restart(&second, tasks).await;
    first_pass_is_the_start(&third).await;
    assert_eq!(third.push_batch.pending(&fx.ann), 0);
    stop(&third, tasks).await;
}

/// N12 (ruling 23, security C27): 101 messages are 101 entries, of which 100 keep their text; the drain sends one push
/// `101 new messages` and deletes the 101 rows. The twin: one message gives the sender title.
#[tokio::test]
async fn the_batch_has_a_cap() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    for n in 0..101 {
        deliver(&inst, vec![ann()], &format!("n12-{n}"), "Many").await;
    }
    inst.after_commit.run_due(&inst).await;
    assert_eq!((inst.push_batch.pending(&fx.ann), inst.push_batch.texts(&fx.ann)), (101, 100));
    assert_eq!(inst.push_batch.drain(&inst).await, 1);
    let requests = fx.h.push().requests();
    let [request] = requests.as_slice() else { panic!("one push: {requests:?}") };
    assert_eq!(request.title.as_deref(), Some("101 new messages"));
    assert_eq!(request.body, None);
    assert!(keys(&fx.h).iter().all(|(kind, _, _)| kind != "push"), "the 101 rows are gone");

    deliver(&inst, vec![ann()], "n12-one", "Just one").await;
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.push_batch.drain(&inst).await, 1);
    let requests = fx.h.push().requests();
    assert_eq!(requests.last().and_then(|request| request.title.as_deref()), Some("New mail from Sender"));
}

/// Carry 1 (Review Focus 5): the pending rows are in the one transaction of the copies. A store fault on the second copy
/// rolls back each copy and each pending row; the retry writes exactly one `delivered` row and one `push` row for each
/// copy.
#[tokio::test]
async fn a_failed_batch_writes_no_pending_row() {
    let fx = fixture(MailHarness::start(&[]).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let second = bob_box();
    inst.set_store_fault(Arc::new(move |mailbox| mailbox == second));
    assert_eq!(deliver(&inst, vec![ann(), bob()], "c1", "Rollback").await, InboundOutcome::StorageFailed);
    assert!(pending(&fx.h).is_empty(), "no pending row after the failed batch: {:?}", pending(&fx.h));

    inst.clear_store_fault();
    let outcome = deliver(&inst, vec![ann(), bob()], "c1", "Rollback").await;
    let copies = stored(&outcome);
    let [(to_ann, _), (to_bob, _)] = copies.as_slice() else { panic!("two copies: {outcome:?}") };
    assert_eq!(
        keys(&fx.h),
        BTreeSet::from([
            key("delivered", to_ann, ""),
            key("push", to_ann, &fx.ann),
            key("delivered", to_bob, ""),
            key("push", to_bob, &fx.bob)
        ])
    );
}

/// Review I2: a drain that runs while a pass is held sends each push one time. A batched push row is not read again by
/// a later pass, so a pass cannot put back the entry of a row that the drain deleted. The held pass reads a page with
/// a hook row (held) and, after it, the push row of a later message that an earlier pass batched.
#[tokio::test]
async fn a_drain_during_a_pass_sends_one_push() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await.with_after_commit_paused());
    let gate = GateHook::new("gated", true);
    let inst = fx.h.offline_instance_with(vec![Arc::clone(&gate) as Arc<dyn AfterCommitHook>]);
    verdict(&inst, Verdict::Accept);
    one(&deliver(&inst, vec![bob()], "i2-a", "gated").await);
    fx.h.clock().set(T0 + 1);
    one(&deliver(&inst, vec![ann()], "i2-b", "plain").await);
    inst.after_commit.run_due(&inst).await;
    assert_eq!((inst.push_batch.pending(&fx.bob), inst.push_batch.pending(&fx.ann)), (1, 1), "both push rows batched");

    // The hook row was retried; at its time the next pass holds in the hook.
    fx.h.clock().set(T0 + 1 + MINUTE);
    let held = Arc::clone(&inst);
    let pass = ferrobase_spawn::spawn(async move { held.after_commit.run_due(&held).await });
    gate.wait_entered(1).await;
    assert_eq!(inst.push_batch.drain(&inst).await, 2, "one push for bob and one for ann");
    gate.release.notify_one();
    tokio::time::timeout(HANG_GUARD, pass).await.expect("the pass in the hang guard").expect("no panic");
    assert_eq!(inst.push_batch.drain(&inst).await, 0, "the drain after the pass has no entry");
    assert_eq!(fx.h.push().requests().len(), 2, "each push one time");
}

/// Review I3: a row whose delete fails (the read-only mode) does not make the runner spin. The runner holds the row in
/// memory until the retry delay of its next attempt: a wake and a pass at the same test clock make no second call and
/// no second `warn` line, and the task starts no pass of its own after them. When the clock moves 1 min, the row runs
/// again.
#[tokio::test]
async fn a_failed_delete_does_not_spin() {
    let fx = fixture(MailHarness::with_registry(&[], DELIVERED_CODE).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    one(&deliver(&inst, vec![ann()], "i3", "Read only").await);
    fx.h.database().enter_read_only().await.expect("the read-only mode");
    let (log, ()) = ferrobase_testlog::capture_async(async {
        inst.after_commit.set_paused(false);
        let tasks = inst.start_after_commit();
        wait_counts(&inst, "the start pass", |counts| counts.passes >= 1).await;
        inst.after_commit.wake();
        wait_counts(&inst, "the pass of the wake", |counts| counts.passes >= 2).await;
        // Two calls: a task that starts a pass at once again waits for the gate before the second call (the gate is
        // fair), so its pass comes between them.
        inst.after_commit.run_due(&inst).await;
        inst.after_commit.run_due(&inst).await;
        assert_eq!(inst.after_commit.counts().borrow().passes, 4, "no pass of the task between the calls");
        // The timer of the task waits to the end of the hold (1 min), not 0.
        assert_eq!(inst.after_commit.next_wait(&inst).await, Duration::from_millis(60_000));
        assert_eq!(inst.after_commit.delivered_calls().len(), 1, "one call at the same clock");
        stop(&inst, tasks).await;
    })
    .await;
    let deletes: Vec<_> =
        lines(&log, "mail_after_commit_failed", None).into_iter().filter(|line| line.field("code") == Some("delete")).collect();
    assert_eq!(deletes.len(), 1, "{:?}", log.events);

    fx.h.clock().set(T0 + MINUTE);
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.after_commit.delivered_calls().len(), 2, "the row runs again after the retry delay");
}

/// Review M1: the stop of the runner ends the task of a hook call that runs: the future of the held call is dropped,
/// and no task of the old instance runs on after a restart.
#[tokio::test]
async fn the_stop_ends_a_running_hook() {
    let fx = fixture(MailHarness::start(&[]).await);
    let gate = GateHook::new("held", false);
    let inst = fx.h.offline_instance_with(vec![Arc::clone(&gate) as Arc<dyn AfterCommitHook>]);
    verdict(&inst, Verdict::Accept);
    let tasks = inst.start_after_commit();
    one(&deliver(&inst, vec![ann()], "m1", "held").await);
    gate.wait_entered(1).await;
    let (second, tasks) = fx.h.restart(&inst, tasks).await;
    gate.wait_dropped().await;
    stop(&second, tasks).await;
}

/// M3 of the final review: the stop ends a drain that runs. The drain task of the instance (`notifyBatch = 1s`) takes
/// the entry of ann and holds at the pause point (as a slow push service). The stop ends the task in the hang guard; the
/// drain gives its entry back, and its push row stays for the next start. No push went.
#[tokio::test]
async fn the_stop_ends_a_running_drain() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1s")]).await);
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let pause = inst.push_batch.pause_drains();
    let tasks = inst.start_after_commit();
    let message = one(&deliver(&inst, vec![ann()], "m3-drain", "Held").await);
    wait_drains(&pause, 1).await;
    stop(&inst, tasks).await;
    assert_eq!(inst.push_batch.pending(&fx.ann), 1, "the drain gave its entry back");
    assert!(rows_of(&fx.h, &message).iter().any(|row| row.kind == "push"), "the push row stays");
    assert!(fx.h.push().requests().is_empty(), "no push");
}

/// Waits until `count` drains of `pause` reached its pause point.
async fn wait_drains(pause: &DrainPause, count: usize) {
    let mut entered = pause.entered();
    tokio::time::timeout(HANG_GUARD, entered.wait_for(|entered| *entered >= count))
        .await
        .expect("the drain at the pause point in the hang guard")
        .expect("the pause is there");
}

/// Re-review R1: a hold whose time came does not end the wait of the task. The drain delete of a parked push row fails
/// (read-only mode), so the row is held for 1 min, and no pass reads it again. 2 min later a `delivered` row fails its
/// delete: the wait is the rest of that row's hold (1 min), not 0, and the stale hold is gone.
#[tokio::test]
async fn a_stale_hold_does_not_end_the_wait() {
    let fx = fixture(MailHarness::with_registry(&[("notifyBatch", "1h")], DELIVERED_CODE).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let first = one(&deliver(&inst, vec![ann()], "r1-a", "First").await);
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.push_batch.pending(&fx.ann), 1, "the push row is batched and parked");
    let second = one(&deliver(&inst, vec![ann()], "r1-b", "Second").await);
    let (first_push, second_delivered, second_push) =
        (row_id(&fx.h, "push", &first), row_id(&fx.h, "delivered", &second), row_id(&fx.h, "push", &second));
    fx.h.database().enter_read_only().await.expect("the read-only mode");
    assert_eq!(inst.push_batch.drain(&inst).await, 1, "the push goes; its delete fails");
    assert_eq!(held(&inst), BTreeSet::from([first_push]), "the parked row is held");

    fx.h.clock().set(T0 + 2 * MINUTE);
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.after_commit.next_wait(&inst).await, Duration::from_millis(60_000), "the rest of the live hold");
    assert_eq!(
        held(&inst),
        BTreeSet::from([second_delivered.clone(), second_push.clone()]),
        "the delivered and the push row of r1-b; no stale hold"
    );

    // Task 12 re-review N3: a delete that works ends the hold of its row before the time of the hold: the push row of
    // r1-b, whose park failed, is in the batch, and the drain deletes it.
    fx.h.database().leave_read_only();
    assert_eq!(inst.push_batch.drain(&inst).await, 1, "the push of r1-b goes; its delete works");
    assert!(rows_of(&fx.h, &second).iter().all(|row| row.kind != "push"), "{:?}", rows_of(&fx.h, &second));
    assert_eq!(held(&inst), BTreeSet::from([second_delivered]), "the deleted row is no longer held");
}

/// The id of the one row of `kind` of `message` in `_mailproto_after_commit`.
fn row_id(h: &MailHarness, kind: &str, message: &str) -> String {
    let params = [kind.to_string(), message.to_string()];
    h.cx()
        .db()
        .read(move |conn| {
            conn.query_row("SELECT id FROM _mailproto_after_commit WHERE kind = ?1 AND message = ?2", params, |row| row.get::<_, String>(0))
        })
        .unwrap_or_else(|error| panic!("the {kind} row of {message}: {error}"))
}

/// The ids of the rows that the runner of `inst` holds.
fn held(inst: &MailInstance) -> BTreeSet<String> {
    inst.after_commit.held_rows().into_iter().collect()
}

/// Re-review R2 (security C27): a drain that fails gives its entries back, and then at most 100 entries of a user keep
/// their text. 100 entries are taken by a drain that waits at its pause point; 100 more come in; the reads of the drain
/// fail; the join has 200 entries with 100 texts. A second failed drain keeps the cap.
#[tokio::test]
async fn a_failed_drain_keeps_the_text_cap() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    for n in 0..100 {
        deliver(&inst, vec![ann()], &format!("r2-a-{n}"), "Many").await;
    }
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.push_batch.texts(&fx.ann), 100);
    let pause = inst.push_batch.pause_drains();
    let held = Arc::clone(&inst);
    let drain = ferrobase_spawn::spawn(async move { held.push_batch.drain(&held).await });
    wait_drains(&pause, 1).await;
    inst.push_batch.resume_drains();
    for n in 0..100 {
        deliver(&inst, vec![ann()], &format!("r2-b-{n}"), "More").await;
    }
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.push_batch.texts(&fx.ann), 100, "the adds after the take count their text from 0");
    fx.h.database().script_reads_for_tests(&[true]);
    pause.release();
    assert_eq!(tokio::time::timeout(HANG_GUARD, drain).await.expect("the drain in the hang guard").expect("no panic"), 0);
    assert_eq!((inst.push_batch.pending(&fx.ann), inst.push_batch.texts(&fx.ann)), (200, 100));

    fx.h.database().script_reads_for_tests(&[true]);
    assert_eq!(inst.push_batch.drain(&inst).await, 0);
    assert_eq!((inst.push_batch.pending(&fx.ann), inst.push_batch.texts(&fx.ann)), (200, 100));
}

/// Re-review R3: a read error of the message is a retry: `attempts` 1, `next_at` 1 min later, and the wait of the task
/// is that minute (no spin); a second pass at the same clock makes no call. When the read works again 1 min later, the
/// entry gets its call. The twin: a row whose read still fails after 24 h is dropped.
#[tokio::test]
async fn a_read_error_of_the_message_is_a_retry() {
    let fx = fixture(MailHarness::with_registry(&[("notifyBatch", "1h")], DELIVERED_CODE).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    let m1 = one(&deliver(&inst, vec![ann()], "r3-a", "Read").await);
    inst.after_commit.set_read_fault(true);
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.after_commit.counts().borrow().retried, 2, "the delivered and the push row");
    let rows = rows_of(&fx.h, &m1);
    assert!(rows.iter().all(|row| (row.attempts, row.next_at) == (1, T0 + MINUTE)), "{rows:?}");
    assert_eq!(inst.after_commit.next_wait(&inst).await, Duration::from_millis(60_000));
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.after_commit.counts().borrow().retried, 2, "no row is due at the same clock");

    inst.after_commit.set_read_fault(false);
    fx.h.clock().set(T0 + MINUTE);
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.after_commit.delivered_calls().len(), 1, "the call after the retry delay");

    let m2 = one(&deliver(&inst, vec![ann()], "r3-b", "Drop").await);
    inst.after_commit.set_read_fault(true);
    fx.h.clock().set(T0 + MINUTE + DAY + 1);
    inst.after_commit.run_due(&inst).await;
    assert_eq!(inst.after_commit.counts().borrow().dropped, 2, "the delivered and the push row of r3-b");
    assert!(rows_of(&fx.h, &m2).is_empty(), "{:?}", rows_of(&fx.h, &m2));
}

/// Re-review R5: a drain whose future is dropped after its take (the stop of a `0s` batch) gives its entries back, so
/// the next drain sends them.
#[tokio::test]
async fn a_dropped_drain_gives_its_entries_back() {
    let fx = fixture(MailHarness::start(&[("notifyBatch", "1h")]).await.with_after_commit_paused());
    let inst = fx.h.offline_instance();
    verdict(&inst, Verdict::Accept);
    one(&deliver(&inst, vec![ann()], "r5", "Dropped").await);
    inst.after_commit.run_due(&inst).await;
    let pause = inst.push_batch.pause_drains();
    let held = Arc::clone(&inst);
    let drain = ferrobase_spawn::spawn(async move { held.push_batch.drain(&held).await });
    wait_drains(&pause, 1).await;
    assert_eq!(inst.push_batch.pending(&fx.ann), 0, "taken");
    drain.abort();
    assert!(tokio::time::timeout(HANG_GUARD, drain).await.expect("the end in the hang guard").is_err(), "cancelled");
    assert_eq!(inst.push_batch.pending(&fx.ann), 1, "given back");
    inst.push_batch.resume_drains();
    assert_eq!(inst.push_batch.drain(&inst).await, 1);
    assert_eq!(fx.h.push().requests().len(), 1);
}
