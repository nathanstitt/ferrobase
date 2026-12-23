//! The explicit transaction of server code (spec sections 6.4, 8.5 and 8.7): `Database::transaction_for` opens it on
//! the writer thread, `TxHandle::request` sends its requests, and a commit, a rollback, a dropped handle or the
//! limit of `db.transaction` ends it. A scripted `HookSession` runs the hooks; no JS runs. Each test that has
//! hooks asserts the number of hook calls. A test waits on events (a channel, a barrier, a thread's end); the
//! hang guard only turns a hang into a failure.
use crate::events;
use crate::scripted;
use crate::support;
use crate::timer;

use std::{
    sync::{Arc, Barrier, Mutex, mpsc},
    time::Duration,
};

use ferrobase_data::{
    Authority, CheckOperation, CollectionName, Commit, Database, DbError, HookCall, HookDeadline, HookError, HookKind, HookLimits,
    HookReply, HookSession, HookTable, Op, Operation, Options, Origin, PackageName, RequestFault, Row, Schema, TxHandle, TxReply,
    TxRequest, TxServer, User, Value, WriteError, test_id,
};
use scripted::{Script, Scripted, keeps, never_ends, record_of, spends};
use timer::TestTimer;

/// A wait for an event that does not come within this time is a hang: the test fails. It is not a time limit
/// of the code under test.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// `notes`: the create rule refuses the title `frozen`; `author` points to `authors`. `tags` point to `notes`
/// with `restrict`, which the tables of this test make a deferred foreign key, so that a commit can fail.
/// `docs`: an editor of the doc's project (a row of `members`) creates a doc.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "authors": {
            "fields": { "name": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "count": { "type": "int", "required": false },
                "author": { "type": "relation", "target": "authors", "required": false, "onDelete": "setNull" }
            },
            "indexes": [],
            "rules": { "read": {}, "create": { "title": { "_neq": "frozen" } }, "update": {}, "delete": {} }
        },
        "tags": {
            "fields": { "note": { "type": "relation", "target": "notes", "required": true, "onDelete": "restrict" } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "projects": { "fields": { "name": { "type": "text", "required": false } }, "indexes": [], "rules": {} },
        "members": {
            "fields": {
                "user": { "type": "text", "required": true },
                "project": { "type": "relation", "target": "projects", "required": true, "onDelete": "cascade" },
                "editor": { "type": "bool", "required": true, "default": false }
            },
            "indexes": [],
            "rules": {}
        },
        "docs": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "required": true, "onDelete": "cascade" },
                "title": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" }, "editor": true } } }
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

fn bob() -> User {
    ferrobase_data::test_user(test_id("bob"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

fn note(id: &str, title: &str) -> Op {
    Op::Insert { collection: name("notes"), row: row(&[("id", text(&test_id(id))), ("title", text(title))]) }
}

fn author(id: &str) -> Op {
    Op::Insert { collection: name("authors"), row: row(&[("id", text(&test_id(id))), ("name", text("ann"))]) }
}

fn tag(id: &str, note: &str) -> Op {
    Op::Insert { collection: name("tags"), row: row(&[("id", text(&test_id(id))), ("note", text(&test_id(note)))]) }
}

struct Fx {
    db: Arc<Database>,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

/// Limits for a test that is not about a limit: `db.transaction` has one hour, longer than the hang guard, so a
/// test never passes because the limit ended a transaction in its place.
fn long_limits() -> HookLimits {
    HookLimits { wall: Duration::from_secs(4 * 3600), db_transaction: Duration::from_secs(3600), ..HookLimits::default() }
}

fn open_with(limits: HookLimits) -> Fx {
    open_options(Options { hook_limits: limits, ..Options::default() })
}

/// Opens with `options`; its `on_commit` is replaced by the recorder of the fixture.
fn open_options(mut options: Options) -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    options.on_commit = Box::new(move |commit| sink.lock().unwrap().push(commit));
    options.durability = ferrobase_data::Durability::Off;
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    // A deferred foreign key is checked at the commit, not at the statement.
    // The production DDL for every table but `tags`, which has this static table in its place: the schema has no
    // option for a deferred foreign key.
    const DEFERRED_TAGS: &str = r#"CREATE TABLE "demo_tags" (
        "id" TEXT PRIMARY KEY NOT NULL,
        "note" TEXT NOT NULL REFERENCES "demo_notes"("id") ON DELETE NO ACTION DEFERRABLE INITIALLY DEFERRED,
        "_version" INTEGER NOT NULL DEFAULT 1,
        "_seq" INTEGER NOT NULL DEFAULT 0
    ) STRICT;"#;
    let statements: Vec<String> =
        support::statements(&schema()).into_iter().filter(|statement| !statement.starts_with(r#"CREATE TABLE "demo_tags""#)).collect();
    assert_eq!(statements.len(), support::statements(&schema()).len() - 1, "one production statement is replaced");
    db.with_writer(move |conn| {
        conn.execute_batch(DEFERRED_TAGS)?;
        statements.iter().try_for_each(|statement| conn.execute_batch(statement))
    })
    .unwrap()
    .unwrap();
    Fx { db: Arc::new(db), commits, _dir: dir }
}

fn open() -> Fx {
    open_with(long_limits())
}

fn origin(request_id: &str) -> Origin {
    Origin::new(request_id.into(), None)
}

/// A session with no hooks.
fn no_hooks() -> Box<dyn HookSession> {
    Scripted::boxed(HookTable::default(), Vec::new()).0
}

fn begin(fx: &Fx, request_id: &str) -> TxHandle {
    crate::scripted::full_transaction(&fx.db, origin(request_id), no_hooks()).unwrap()
}

fn full_write(ops: Vec<Op>) -> TxRequest {
    TxRequest::Write { authority: Authority::Full, ops }
}

fn all_notes() -> TxRequest {
    TxRequest::Find { authority: Authority::Full, collection: name("notes"), filter: None, order: Vec::new(), limit: None, expand: None }
}

fn failed(reply: TxReply) -> DbError {
    match reply {
        TxReply::Failed(error) => error,
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn committed(reply: TxReply) -> u64 {
    match reply {
        TxReply::Committed(seq) => seq,
        other => panic!("expected a commit, got {other:?}"),
    }
}

fn records(reply: TxReply) -> Vec<Row> {
    match reply {
        TxReply::Records(rows) => rows,
        other => panic!("expected records, got {other:?}"),
    }
}

fn written(reply: TxReply) -> Vec<Row> {
    match reply {
        TxReply::Written(rows) => rows,
        other => panic!("expected written records, got {other:?}"),
    }
}

/// What the database holds and what it published: a transaction that does not commit leaves it as it was.
#[derive(Debug, PartialEq)]
struct State {
    notes: Vec<Row>,
    authors: Vec<Row>,
    tags: Vec<Row>,
    seq: u64,
    commits: usize,
}

fn state(fx: &Fx) -> State {
    let all = |collection: &str| fx.db.find_records(&Authority::Full, &name(collection), None, &[], None).unwrap();
    State {
        notes: all("notes"),
        authors: all("authors"),
        tags: all("tags"),
        seq: fx.db.seq().unwrap(),
        commits: fx.commits.lock().unwrap().len(),
    }
}

fn stored_note(fx: &Fx, id: &str) -> Option<Row> {
    fx.db.get_record(&Authority::Full, &name("notes"), &test_id(id).into()).unwrap()
}

/// A plain write on its own thread; its result comes on the channel. A writer that is still held then fails the
/// test at the hang guard and does not hang it.
fn write_on_a_thread(fx: &Fx, ops: Vec<Op>) -> mpsc::Receiver<Result<u64, WriteError>> {
    let (sent, result) = mpsc::channel();
    let db = fx.db.clone();
    ferrobase_spawn::spawn_thread(move || {
        let _ = sent.send(db.write_as(&Authority::Full, ops));
    });
    result
}

/// The writer serves the next command: a plain write from another thread commits.
fn assert_writer_serves(fx: &Fx, id: &str) {
    let before = fx.db.seq().unwrap();
    let seq = write_on_a_thread(fx, vec![note(id, "plain")]).recv_timeout(HANG_GUARD).expect("the next write is served").unwrap();
    assert_eq!(seq, before + 1);
    assert!(stored_note(fx, id).is_some());
}

/// The end path of the transaction `request_id` closed its transaction itself: the writer's last check found
/// nothing to close (no event `transaction_left_open`). Call it after the writer served a later command.
fn assert_closed_by_its_end(request_id: &str) {
    let left: Vec<_> = events::with_field("request_id", request_id)
        .into_iter()
        .filter(|event| event.fields.get("event").is_some_and(|name| name == "transaction_left_open"))
        .collect();
    assert!(left.is_empty(), "an end path left its transaction open: {left:?}");
}

/// A fixture with a hook timer that only the test moves.
fn open_timed(limits: HookLimits) -> (Fx, Arc<TestTimer>) {
    let timer = Arc::new(TestTimer::default());
    (open_options(Options { hook_limits: limits, hook_timer: timer.clone(), ..Options::default() }), timer)
}

fn script(
    f: impl Fn(&HookCall, &mut dyn TxServer, &mut dyn HookSession, HookDeadline) -> Result<HookReply, HookError> + Send + Sync + 'static,
) -> Script {
    Arc::new(f)
}

/// The `notes` create hooks `indexes`, and the guards `guards`.
fn notes_table(guards: &[usize], before: &[usize]) -> HookTable {
    let mut table = HookTable::default();
    if !guards.is_empty() {
        table.guard.insert((name("notes"), Operation::Create), guards.to_vec());
    }
    if !before.is_empty() {
        table.before.insert((name("notes"), Operation::Create), before.to_vec());
    }
    table
}

#[test]
fn a_transaction_reads_its_own_writes_and_commits_one_commit() {
    let fx = open();
    let tx = begin(&fx, "own-writes");
    let stored = written(tx.request(full_write(vec![note("a", "one")])));
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].get("title"), Some(&text("one")));
    assert_eq!(written(tx.request(full_write(vec![note("b", "two")]))).len(), 1);

    assert_eq!(records(tx.request(all_notes())).len(), 2, "a read in the transaction sees its own writes");
    let get = TxRequest::Get { authority: Authority::Full, collection: name("notes"), id: test_id("a").into() };
    assert!(matches!(tx.request(get), TxReply::Record(Some(_))));
    // A reader is not blocked by the open transaction, and sees the state before it.
    assert!(fx.db.find_records(&Authority::Full, &name("notes"), None, &[], None).unwrap().is_empty());
    assert!(fx.commits.lock().unwrap().is_empty(), "nothing is published before the commit");

    let seq = committed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(seq, fx.db.seq().unwrap(), "the reply has the number that the database stored");
    let commits = fx.commits.lock().unwrap().clone();
    assert_eq!(commits.len(), 1, "one commit for the whole transaction, published before the reply");
    assert_eq!(commits[0].seq, seq);
    assert_eq!(commits[0].changes.len(), 2);
    assert_eq!(fx.db.find_records(&Authority::Full, &name("notes"), None, &[], None).unwrap().len(), 2);
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("own-writes");
}

#[test]
fn a_reader_during_the_transaction_sees_the_state_before_it_and_the_new_state_after_the_commit() {
    let fx = open();
    let tx = begin(&fx, "reader");
    written(tx.request(full_write(vec![note("a", "one")])));
    let open = Arc::new(Barrier::new(2));
    let (seen, result) = mpsc::channel();
    let (db, gate) = (fx.db.clone(), open.clone());
    let reader = ferrobase_spawn::spawn_thread(move || {
        gate.wait();
        let _ = seen.send(db.get_record(&Authority::Full, &name("notes"), &test_id("a").into()).unwrap());
    });
    // The reader runs while the transaction is open: the test holds the handle until the answer comes.
    open.wait();
    let during = result.recv_timeout(HANG_GUARD).expect("a reader is not blocked by an open transaction");
    assert_eq!(during, None);
    reader.join().unwrap();
    committed(tx.request(TxRequest::Commit { key: None }));
    assert!(stored_note(&fx, "a").is_some());
}

#[test]
fn a_dropped_handle_rolls_back_and_the_writer_serves_the_next_write() {
    let fx = open();
    let before = state(&fx);
    let tx = begin(&fx, "dropped");
    written(tx.request(full_write(vec![note("a", "one")])));
    drop(tx);
    assert_writer_serves(&fx, "next");
    let after = state(&fx);
    assert_eq!(after.notes.len(), 1, "only the next write is stored");
    assert_eq!(after.seq, before.seq + 1);
    assert_eq!(after.commits, before.commits + 1);
    assert!(stored_note(&fx, "a").is_none());
    assert_closed_by_its_end("dropped");
}

#[test]
fn a_panic_of_the_owner_rolls_back_and_the_writer_serves_the_next_write() {
    let fx = open();
    let tx = begin(&fx, "panics");
    let owner = ferrobase_spawn::spawn_thread(move || {
        written(tx.request(full_write(vec![note("a", "one")])));
        panic!("the owner of the transaction fails");
    });
    assert!(owner.join().is_err(), "the owner panicked");
    assert_writer_serves(&fx, "next");
    assert!(stored_note(&fx, "a").is_none());
    assert_eq!(fx.commits.lock().unwrap().len(), 1, "only the next write is published");
    assert_closed_by_its_end("panics");
}

#[test]
fn a_rollback_publishes_nothing_and_leaves_the_state_as_it_was() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![note("old", "kept")]).unwrap();
    let before = state(&fx);
    let tx = begin(&fx, "rollback");
    written(tx.request(full_write(vec![note("a", "one"), author("b")])));
    let update = Op::Update { collection: name("notes"), id: test_id("old").into(), set: row(&[("title", text("changed"))]) };
    written(tx.request(full_write(vec![update])));
    assert!(matches!(tx.request(TxRequest::Rollback), TxReply::Done));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("rollback");
}

#[test]
fn a_request_after_the_end_gets_transaction_closed_and_never_writes() {
    let fx = open();
    let tx = begin(&fx, "after-commit");
    written(tx.request(full_write(vec![note("a", "one")])));
    committed(tx.request(TxRequest::Commit { key: None }));
    let before = state(&fx);
    let late = failed(tx.request(full_write(vec![note("late", "late")])));
    assert_eq!(late.code, "transaction_closed");
    assert_eq!(late.reason, None, "a commit is a plain end");
    assert_eq!(failed(tx.request(TxRequest::Commit { key: None })).code, "transaction_closed", "a second commit");
    assert_eq!(failed(tx.request(all_notes())).code, "transaction_closed");
    assert_eq!(state(&fx), before, "the late write ran nowhere");

    let tx = begin(&fx, "after-rollback");
    assert!(matches!(tx.request(TxRequest::Rollback), TxReply::Done));
    assert_eq!(failed(tx.request(full_write(vec![note("late2", "late")]))).code, "transaction_closed");
    assert_eq!(failed(tx.request(TxRequest::Rollback)).code, "transaction_closed");
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
}

#[test]
fn a_failed_write_request_leaves_the_transaction_usable() {
    let fx = open();
    let tx = begin(&fx, "usable");
    let missing = Op::Update { collection: name("notes"), id: test_id("nobody").into(), set: row(&[("title", text("x"))]) };
    assert_eq!(failed(tx.request(full_write(vec![missing]))).code, "not_found");
    written(tx.request(full_write(vec![note("good", "good")])));
    committed(tx.request(TxRequest::Commit { key: None }));
    assert!(stored_note(&fx, "good").is_some());
    assert_eq!(fx.commits.lock().unwrap()[0].changes.len(), 1);
}

#[test]
fn a_failed_write_request_is_undone_whole() {
    let fx = open();
    let tx = begin(&fx, "whole");
    let missing = Op::Update { collection: name("notes"), id: test_id("nobody").into(), set: row(&[("title", text("x"))]) };
    assert_eq!(failed(tx.request(full_write(vec![note("first", "first"), missing]))).code, "not_found");
    assert!(records(tx.request(all_notes())).is_empty(), "the op before the failed op is undone with it");
    written(tx.request(full_write(vec![note("good", "good")])));
    committed(tx.request(TxRequest::Commit { key: None }));
    assert!(stored_note(&fx, "first").is_none());
    assert!(stored_note(&fx, "good").is_some());
    assert_eq!(fx.commits.lock().unwrap()[0].changes.len(), 1, "the commit has no change of the undone request");
}

#[test]
fn a_failed_commit_reports_an_error_and_publishes_nothing() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![note("n", "note"), tag("t", "n")]).unwrap();
    let before = state(&fx);
    let tx = begin(&fx, "failed-commit");
    written(tx.request(full_write(vec![note("other", "other")])));
    // The tag still points to the note: the deferred foreign key fails at the commit.
    written(tx.request(full_write(vec![Op::Delete { collection: name("notes"), id: test_id("n").into() }])));
    let error = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(error.code, "storage");
    assert_eq!(state(&fx), before, "no row, no number and no commit of the failed transaction");
    assert_eq!(failed(tx.request(TxRequest::Commit { key: None })).code, "transaction_closed");
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("failed-commit");
}

/// This test keeps a real limit of 20 ms: the writer waits for the next request with `recv_timeout` on the real
/// clock, and only a real limit can end that wait. The result does not depend on the speed of the machine: no
/// request goes to the transaction, and the test waits for the event "the next write got its answer".
#[test]
fn the_limit_of_db_transaction_ends_an_idle_transaction() {
    let fx = open_with(HookLimits { db_transaction: Duration::from_millis(20), ..HookLimits::default() });
    let before = state(&fx);
    // No request goes to the transaction before its limit: a request could come after the limit on a slow machine.
    let tx = begin(&fx, "tx-idle");
    // The second write can only be served after the writer rolled the transaction back at its limit.
    let seq = write_on_a_thread(&fx, vec![note("second", "second")])
        .recv_timeout(HANG_GUARD)
        .expect("the limit ends the transaction and the writer serves the next write")
        .unwrap();
    assert_eq!(seq, before.seq + 1);
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(closed.code, "transaction_closed");
    assert_eq!(closed.reason.as_deref(), Some("db_transaction"), "the reason names the limit that ended it");
    assert_eq!(fx.db.seq().unwrap(), before.seq + 1, "the transaction made no commit");
    let logged: Vec<_> =
        events::with_field("request_id", "tx-idle").into_iter().filter(|event| event.level == tracing::Level::ERROR).collect();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].fields.get("limit").map(String::as_str), Some("db_transaction"));
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("tx-idle");
}

/// The hook timer, not the real clock, chooses the limit. The test moves it to one minute before the end of
/// `db.transaction`, so that limit (1 minute left) ends before the record limit and the transaction limit for hooks
/// (2 hours each), however slow the machine is.
#[test]
fn a_hook_in_a_transaction_gets_the_earliest_of_the_three_limits() {
    let (fx, timer) = open_timed(HookLimits {
        record: Duration::from_secs(7200),
        transaction: Duration::from_secs(7200),
        wall: Duration::from_secs(7200),
        db_transaction: Duration::from_secs(3600),
        ..HookLimits::default()
    });
    let before = state(&fx);
    let (session, seen) = Scripted::boxed(notes_table(&[], &[0]), vec![never_ends()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx-hook"), session).unwrap();
    timer.advance(Duration::from_secs(3540));
    let error = failed(tx.request(full_write(vec![note("a", "one")])));
    assert_eq!(error.code, "hook_timeout");
    assert_eq!(error.reason.as_deref(), Some("db_transaction"), "the limit of db.transaction ended first");
    assert_eq!(seen.count(), 1);
    let (_, deadline, called) = seen.calls()[0].clone();
    // The session waits on the real clock: it gets the real end of db.transaction (1 hour from "begun"), not a hook
    // limit (2 hours).
    assert!(deadline.wall.saturating_duration_since(called) <= Duration::from_secs(3600), "the deadline is the end of db.transaction");
    assert_eq!(deadline.cpu, Some(Duration::from_secs(7200)), "the CPU budget is the earliest CPU limit");
    // A time-out is fatal: the transaction cannot commit.
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(closed.code, "transaction_closed");
    assert_eq!(closed.reason.as_deref(), Some("hook_timeout"));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("tx-hook");
}

/// One request cannot hold the writer past the end of `db.transaction`: the end is checked before each op, also
/// before an op with no hook. The `before` hook of op 1 moves the hook timer past the end. Op 2 has no hook, and it
/// would fail with `conflict` if it ran (its id exists): the reply shows that it did not run.
#[test]
fn a_request_past_the_end_of_db_transaction_stops_before_its_next_op() {
    let (fx, timer) = open_timed(long_limits());
    fx.db.write_as(&Authority::Full, vec![author("taken")]).unwrap();
    let before = state(&fx);
    let passes_the_end = script(move |call, _, _, _| {
        timer.advance(Duration::from_secs(3601));
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::boxed(notes_table(&[], &[0]), vec![passes_the_end]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("past-end-op"), session).unwrap();
    let error = failed(tx.request(full_write(vec![note("a", "one"), author("taken")])));
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("db_transaction")), "op 2 did not run");
    assert_eq!(seen.count(), 1);
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((closed.code, closed.reason.as_deref()), ("transaction_closed", Some("hook_timeout")));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("past-end-op");
}

/// A read that comes after the end of `db.transaction` (as the hook timer says) does not run: it ends the
/// transaction as the fatal `hook_timeout`. The writer waits on the real clock, so it gets the request and checks
/// the end before it runs it.
#[test]
fn a_read_past_the_end_of_db_transaction_does_not_run() {
    let (fx, timer) = open_timed(long_limits());
    let before = state(&fx);
    let tx = begin(&fx, "past-end-read");
    written(tx.request(full_write(vec![note("a", "one")])));
    timer.advance(Duration::from_secs(3601));
    let late = failed(tx.request(all_notes()));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((closed.code, closed.reason.as_deref()), ("transaction_closed", Some("hook_timeout")));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("past-end-read");
}

/// A commit that comes after the end of `db.transaction` is refused as any request after it (spec section 8.7: the
/// limit counts to the commit): `hook_timeout` with the reason `db_transaction`, nothing is stored, and the
/// transaction is closed. A rollback after the end answers `Done`: the transaction rolls back, as asked.
#[test]
fn a_commit_after_the_end_of_db_transaction_is_refused_and_a_rollback_is_done() {
    let (fx, timer) = open_timed(long_limits());
    let before = state(&fx);
    let tx = begin(&fx, "late-commit");
    written(tx.request(full_write(vec![note("a", "one")])));
    timer.advance(Duration::from_secs(3601));
    let late = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((closed.code, closed.reason.as_deref()), ("transaction_closed", Some("hook_timeout")));
    assert_eq!(state(&fx), before, "nothing is stored");
    assert_writer_serves(&fx, "next");

    let before = state(&fx);
    let tx = begin(&fx, "late-rollback");
    written(tx.request(full_write(vec![note("b", "two")])));
    timer.advance(Duration::from_secs(3601));
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    assert_eq!(state(&fx), before);
}

/// The order that `a_read_past_the_end_of_db_transaction_does_not_run` leaves to the threads, made fixed: the timer moves on the writer thread, inside a
/// read (in its request fault: after the read's own end check, before the writer begins its wait for the next
/// request). The read runs. The next request comes after the end and gets `hook_timeout`; the wait for it does not
/// end the transaction at once as an idle one (`transaction_closed`).
#[test]
fn a_request_after_the_timer_moved_before_the_writer_waits_gets_hook_timeout() {
    let timer = Arc::new(TestTimer::default());
    let mover = timer.clone();
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let trigger = armed.clone();
    let fault: RequestFault = Box::new(move |_conn: &rusqlite::Connection, request: &TxRequest| {
        if matches!(request, TxRequest::Find { .. }) && trigger.swap(false, std::sync::atomic::Ordering::SeqCst) {
            mover.advance(Duration::from_secs(3601));
        }
        None
    });
    let fx = open_options(Options { hook_limits: long_limits(), hook_timer: timer, request_fault: Some(fault), ..Options::default() });
    let before = state(&fx);
    let tx = begin(&fx, "moved-in-read");
    written(tx.request(full_write(vec![note("a", "one")])));
    armed.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(records(tx.request(all_notes())).len(), 1, "the read ran: its end check came before the move");
    let late = failed(tx.request(all_notes()));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
}

/// A transaction with no change makes no commit: no number, no stamp, no publish. Its `Committed` has the current
/// number.
#[test]
fn a_transaction_with_no_change_makes_no_commit() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![note("old", "kept")]).unwrap();
    let before = state(&fx);

    let tx = begin(&fx, "read-only");
    assert_eq!(records(tx.request(all_notes())).len(), 1);
    assert_eq!(committed(tx.request(TxRequest::Commit { key: None })), before.seq);
    assert_eq!(state(&fx), before);

    let tx = begin(&fx, "undone-only");
    let missing = Op::Update { collection: name("notes"), id: test_id("nobody").into(), set: row(&[("title", text("x"))]) };
    assert_eq!(failed(tx.request(full_write(vec![note("first", "first"), missing]))).code, "not_found");
    assert_eq!(committed(tx.request(TxRequest::Commit { key: None })), before.seq);
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("read-only");
    assert_closed_by_its_end("undone-only");
}

/// `on_commit` runs after the commit: a reader connection that it opens sees the committed rows, for a plain
/// batch and for an explicit transaction.
#[test]
fn on_commit_runs_after_the_commit_is_visible_to_a_reader() {
    let dir = ferrobase_testlog::private_tempdir();
    let file = dir.path().join("data").join("data.sqlite");
    let seen: Arc<Mutex<Vec<i64>>> = Arc::default();
    let sink = seen.clone();
    assert_eq!(name("notes").table(), "demo_notes");
    let count = "SELECT count(*) FROM \"demo_notes\"";
    let options = Options {
        hook_limits: long_limits(),
        durability: ferrobase_data::Durability::Off,
        on_commit: Box::new(move |_| {
            let reader = ferrobase_data::connection::open(&file).unwrap();
            sink.lock().unwrap().push(reader.query_row(count, [], |r| r.get(0)).unwrap());
        }),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();

    db.write_as(&Authority::Full, vec![note("a", "one")]).unwrap();
    let tx = crate::scripted::full_transaction(&db, origin("published"), no_hooks()).unwrap();
    written(tx.request(full_write(vec![note("b", "two"), note("c", "three")])));
    committed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(*seen.lock().unwrap(), vec![1, 3]);
}

/// A guard inside a transaction shares the record limit of its op (ruling 13): its CPU time is less CPU time for the
/// `before` hook of the op, which ends with the limit `record` when it uses the rest.
#[test]
fn a_guard_in_a_transaction_shares_the_cpu_budget_of_its_op() {
    let ms = Duration::from_millis;
    let (fx, timer) = open_timed(HookLimits { record: ms(100), ..long_limits() });
    let before = state(&fx);
    let scripts = vec![spends(&timer, ms(60), ms(60)), spends(&timer, ms(50), ms(50))];
    let (session, seen) = Scripted::timed(notes_table(&[0], &[1]), scripts, timer.clone());
    let tx = crate::scripted::full_transaction(&fx.db, origin("guard-cpu"), session).unwrap();
    let error = failed(tx.request(TxRequest::Write { authority: Authority::User(bob()), ops: vec![note("a", "one")] }));
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("record")));
    let budgets: Vec<(HookKind, Option<Duration>)> = seen.calls().iter().map(|(call, deadline, _)| (call.kind, deadline.cpu)).collect();
    assert_eq!(budgets, vec![(HookKind::Guard, Some(ms(100))), (HookKind::Before, Some(ms(40)))]);
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((closed.code, closed.reason.as_deref()), ("transaction_closed", Some("hook_timeout")));
    assert_eq!(state(&fx), before);
}

#[test]
fn a_guard_runs_before_its_op_inside_a_transaction_for_a_user_write() {
    let fx = open();
    let (session, seen) = Scripted::boxed(notes_table(&[0], &[1]), vec![keeps(), keeps()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("guard"), session).unwrap();
    written(tx.request(TxRequest::Write { authority: Authority::User(bob()), ops: vec![note("a", "one")] }));
    let kinds: Vec<HookKind> = seen.calls().iter().map(|(call, _, _)| call.kind).collect();
    assert_eq!(kinds, vec![HookKind::Guard, HookKind::Before]);

    written(tx.request(full_write(vec![note("b", "two")])));
    let kinds: Vec<HookKind> = seen.calls().iter().map(|(call, _, _)| call.kind).collect();
    assert_eq!(kinds, vec![HookKind::Guard, HookKind::Before, HookKind::Before], "a full write has no guard call");

    // The rules run for the user and not for full authority.
    let denied = failed(tx.request(TxRequest::Write { authority: Authority::User(bob()), ops: vec![note("c", "frozen")] }));
    assert_eq!(denied.code, "rule_denied");
    written(tx.request(full_write(vec![note("d", "frozen")])));
    assert_eq!(seen.count(), 5, "the denied write ran its guard and stopped at the rule");
    committed(tx.request(TxRequest::Commit { key: None }));
    assert!(stored_note(&fx, "d").is_some());
    assert!(stored_note(&fx, "c").is_none());
}

#[test]
fn check_reads_the_transaction() {
    let fx = open();
    let project = test_id("p");
    fx.db.write_as(&Authority::Full, vec![Op::Insert { collection: name("projects"), row: row(&[("id", text(&project))]) }]).unwrap();
    let tx = begin(&fx, "check");
    let member = Op::Insert {
        collection: name("members"),
        row: row(&[
            ("id", text(&test_id("m"))),
            ("user", text(bob().id.as_str())),
            ("project", text(&project)),
            ("editor", Value::Bool(true)),
        ]),
    };
    written(tx.request(full_write(vec![member])));
    let doc = row(&[("id", text(&test_id("d"))), ("project", text(&project)), ("title", text("t"))]);
    let check =
        TxRequest::Check { user: bob(), operation: CheckOperation::Create, collection: name("docs"), record: doc.clone(), set: None };
    assert_eq!(tx.request(check), TxReply::Allowed(true), "the check reads the transaction's own member row");
    assert!(!fx.db.check(&bob(), CheckOperation::Create, &name("docs"), &doc, None).unwrap(), "a reader sees no member yet");
    committed(tx.request(TxRequest::Commit { key: None }));
    assert!(fx.db.check(&bob(), CheckOperation::Create, &name("docs"), &doc, None).unwrap());
}

#[test]
fn a_hook_in_a_transaction_writes_and_cannot_end_the_transaction() {
    let fx = open();
    let ends: Arc<Mutex<Vec<TxReply>>> = Arc::default();
    let slot = ends.clone();
    let hook = script(move |call, tx, session, _| {
        let mut replies = slot.lock().unwrap();
        replies.push(tx.serve(TxRequest::Commit { key: None }, session));
        replies.push(tx.serve(TxRequest::Rollback, session));
        let nested = tx.serve(TxRequest::Write { authority: Authority::Full, ops: vec![author("by-hook")] }, session);
        assert!(matches!(nested, TxReply::Written(_)), "{nested:?}");
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::boxed(notes_table(&[], &[0]), vec![hook]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("nested"), session).unwrap();
    written(tx.request(full_write(vec![note("a", "one")])));
    assert_eq!(seen.count(), 1);
    assert_eq!(seen.calls()[0].0.origin.depth, 0, "a write of the transaction has the depth of its origin");
    for reply in ends.lock().unwrap().drain(..) {
        assert_eq!(failed(reply).code, "unavailable_here", "a hook cannot commit or roll back the transaction of its write");
    }
    committed(tx.request(TxRequest::Commit { key: None }));
    let commits = fx.commits.lock().unwrap().clone();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].changes.len(), 2, "the note and the hook's author");
}

/// A test failure point on the writer connection: a `Find` of `authors` runs `ROLLBACK` (the state that SQLite
/// leaves when an error such as SQLITE_FULL ended the transaction by itself) and gives `error` as its result.
fn authors_find_ends_the_transaction(error: fn() -> WriteError) -> RequestFault {
    Box::new(move |conn: &rusqlite::Connection, request: &TxRequest| {
        if !matches!(request, TxRequest::Find { collection, .. } if *collection == name("authors")) {
            return None;
        }
        conn.execute_batch("ROLLBACK").unwrap();
        Some(error())
    })
}

/// A case of a test: its name and the error that a failure point gives.
type ErrorCase = (&'static str, fn() -> WriteError);

fn find_authors() -> TxRequest {
    TxRequest::Find { authority: Authority::Full, collection: name("authors"), filter: None, order: Vec::new(), limit: None, expand: None }
}

#[test]
fn a_request_that_ended_the_transaction_ends_the_explicit_transaction_and_leaves_nothing() {
    let errors: [ErrorCase; 2] = [
        ("a storage error", || WriteError::Storage("database or disk is full".into())),
        ("another error", || WriteError::NotFound { collection: name("authors"), id: test_id("x").into() }),
    ];
    for (case, error) in errors {
        let fx = open_options(Options {
            hook_limits: long_limits(),
            request_fault: Some(authors_find_ends_the_transaction(error)),
            ..Options::default()
        });
        let before = state(&fx);
        let tx = begin(&fx, "fault");
        written(tx.request(full_write(vec![note("a", "one")])));
        assert_eq!(failed(tx.request(find_authors())).code, "storage", "{case}");
        // The owner goes on: nothing that follows may run outside a transaction.
        let late = failed(tx.request(full_write(vec![note("b", "two")])));
        assert_eq!(late.code, "transaction_closed", "{case}");
        let closed = failed(tx.request(TxRequest::Commit { key: None }));
        assert_eq!((closed.code, closed.reason.as_deref()), ("transaction_closed", Some("storage")), "{case}");
        assert_eq!(state(&fx), before, "{case}: no row, no number and no commit");
        assert_writer_serves(&fx, "next");
    }
}

#[test]
fn a_guard_in_a_transaction_cannot_write() {
    let fx = open();
    let reply: Arc<Mutex<Option<TxReply>>> = Arc::default();
    let slot = reply.clone();
    let guard = script(move |_, tx, session, _| {
        *slot.lock().unwrap() = Some(tx.serve(full_write(vec![author("by-guard")]), session));
        Ok(HookReply::Done)
    });
    let (session, seen) = Scripted::boxed(notes_table(&[0], &[]), vec![guard]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("guard-write"), session).unwrap();
    written(tx.request(TxRequest::Write { authority: Authority::User(bob()), ops: vec![note("a", "one")] }));
    assert_eq!(seen.count(), 1);
    let reply = reply.lock().unwrap().take();
    assert!(matches!(&reply, Some(TxReply::Failed(DbError { code: "unavailable_here", .. }))), "{reply:?}");
    committed(tx.request(TxRequest::Commit { key: None }));
    assert!(state(&fx).authors.is_empty());
}

#[test]
fn a_fatal_error_ends_the_transaction_and_it_cannot_commit() {
    let fx = open();
    let before = state(&fx);
    let deep = Origin { depth: HookLimits::default().depth + 1, ..Origin::new("deep".into(), None) };
    let tx = crate::scripted::full_transaction(&fx.db, deep, no_hooks()).unwrap();
    let error = failed(tx.request(full_write(vec![note("a", "one")])));
    assert_eq!(error.code, "server_error");
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(closed.code, "transaction_closed");
    assert_eq!(closed.reason.as_deref(), Some("server_error"));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("deep");
}
