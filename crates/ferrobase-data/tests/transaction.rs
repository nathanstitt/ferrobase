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
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use ferrobase_data::{
    AggregateFn, AggregateQuery, AuditEvent, Authority, CheckOperation, CollectionName, Commit, Database, DbError, HookCall, HookDeadline,
    HookError, HookKind, HookLimits, HookReply, HookSession, HookTable, KvOp, Measure, NewJob, Op, OpKind, Operation, Options, Origin,
    PackageName, RequestFault, Row, Schema, TxHandle, TxReply, TxRequest, TxServer, User, Value, WriteError, test_id,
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
    TxRequest::Write { records: true, authority: Authority::Full, ops }
}

fn all_notes() -> TxRequest {
    TxRequest::Find {
        authority: Authority::Full,
        collection: name("notes"),
        filter: None,
        order: Vec::new(),
        limit: None,
        expand: None,
        shape: ferrobase_data::ReadShape::default(),
    }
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
    let get =
        TxRequest::Get { authority: Authority::Full, collection: name("notes"), id: test_id("a").into(), fields: None, memory_bytes: None };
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

/// This test keeps a real wall backstop of 20 ms: the writer waits for the next request with `recv_timeout` on the
/// real clock, and only a real limit can end that wait. The result does not depend on the speed of the machine: no
/// request goes to the transaction, and the test waits for the event "the next write got its answer".
#[test]
fn the_limit_of_db_transaction_ends_an_idle_transaction() {
    let fx = open_with(HookLimits {
        db_transaction: Duration::from_millis(20),
        db_transaction_wall: Duration::from_millis(20),
        ..HookLimits::default()
    });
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
    assert_eq!(closed.reason.as_deref(), Some("db_transaction_wall"), "the reason names the limit that ended it");
    assert_eq!(fx.db.seq().unwrap(), before.seq + 1, "the transaction made no commit");
    let logged: Vec<_> =
        events::with_field("request_id", "tx-idle").into_iter().filter(|event| event.level == tracing::Level::ERROR).collect();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].fields.get("limit").map(String::as_str), Some("db_transaction_wall"));
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("tx-idle");
}

/// The hook timer, not the real clock, chooses the limit. The test moves it to one minute before the wall backstop of
/// `db.transaction` (here the CPU limit of 1 hour, which is above the default backstop), so that end (1 minute left)
/// comes before the record limit and the transaction limit for hooks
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
    assert_eq!(error.reason.as_deref(), Some("db_transaction_wall"), "the limit of db.transaction ended first");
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
        timer.advance_writer(Duration::from_secs(3601));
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
    timer.advance_writer(Duration::from_secs(3601));
    let late = failed(tx.request(all_notes()));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    assert_eq!(late.message, "the server could not do this read in time");
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((closed.code, closed.reason.as_deref()), ("transaction_closed", Some("hook_timeout")));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
    assert_closed_by_its_end("past-end-read");
}

fn kv_get() -> KvOp {
    KvOp::Get { package: "demo".into(), key: "k".into() }
}

fn kv_set() -> KvOp {
    KvOp::Set { package: "demo".into(), key: "k".into(), value: "1".into(), ttl_ms: None, if_absent: false }
}

/// The message of `request` when it comes after the end of `db.transaction`.
fn late_message(request_id: &str, request: TxRequest) -> String {
    let (fx, timer) = open_timed(long_limits());
    let tx = begin(&fx, request_id);
    timer.advance_writer(Duration::from_secs(3601));
    let late = failed(tx.request(request));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    late.message
}

#[test]
fn a_kv_get_past_the_end_of_db_transaction_is_the_timeout_of_a_read() {
    assert_eq!(late_message("late-kv-get", TxRequest::Kv(kv_get())), "the server could not do this read in time");
}

#[test]
fn a_kv_set_past_the_end_of_db_transaction_is_the_timeout_of_a_write() {
    assert_eq!(late_message("late-kv-set", TxRequest::Kv(kv_set())), "the server could not do this write in time");
}

#[test]
fn each_request_of_a_transaction_is_a_read_or_a_write() {
    let package = PackageName::parse("demo").unwrap();
    let id = || ferrobase_data::RowId::from(test_id("a"));
    let sum = AggregateQuery {
        group_by: Vec::new(),
        measures: vec![Measure { function: AggregateFn::Sum, field: Some("count".into()), name: "total".into() }],
    };
    let job = NewJob { package: "demo".into(), name: "send".into(), payload: "{}".into(), key: None, delay_ms: 0 };
    let event = AuditEvent::new(&package, "note.read", None, None, serde_json::json!({})).unwrap();
    let table = [
        (
            TxRequest::Get { authority: Authority::Full, collection: name("notes"), id: id(), fields: None, memory_bytes: None },
            OpKind::Read,
        ),
        (all_notes(), OpKind::Read),
        (TxRequest::Aggregate { authority: Authority::Full, collection: name("notes"), filter: None, query: sum }, OpKind::Read),
        (
            TxRequest::Check { user: bob(), operation: CheckOperation::Create, collection: name("notes"), record: row(&[]), set: None },
            OpKind::Read,
        ),
        (TxRequest::SeedOwned { package: package.clone(), env: "dev".into(), collection: name("notes"), id: id() }, OpKind::Read),
        (TxRequest::Kv(kv_get()), OpKind::Read),
        (TxRequest::Kv(KvOp::List { package: "demo".into(), prefix: String::new(), after: None, limit: 1 }), OpKind::Read),
        (TxRequest::Kv(kv_set()), OpKind::Write),
        (TxRequest::Kv(KvOp::Delete { package: "demo".into(), key: "k".into() }), OpKind::Write),
        (TxRequest::Kv(KvOp::Limit { package: "demo".into(), key: "k".into(), max: 1, window_ms: 1, cost: 1 }), OpKind::Write),
        (full_write(Vec::new()), OpKind::Write),
        (TxRequest::Sql { text: "SELECT 1".into(), params: Vec::new(), scope: None }, OpKind::Write),
        (TxRequest::Enqueue(job), OpKind::Write),
        (TxRequest::SeedMark { package: package.clone(), env: "dev".into(), collection: name("notes"), id: id(), run: 1 }, OpKind::Write),
        (TxRequest::BuildDone { package, build_id: "b1".into() }, OpKind::Write),
        (TxRequest::AuditEvent(event), OpKind::Write),
        (TxRequest::Commit { key: None }, OpKind::Write),
        (TxRequest::Rollback, OpKind::Write),
    ];
    for (request, kind) in table {
        assert_eq!(request.op_kind(), kind, "{request:?}");
    }
}

/// A read of a hook is part of a write: past the end, its timeout says `write`, as the write does.
#[test]
fn a_read_of_a_hook_past_the_end_of_db_transaction_is_the_timeout_of_its_write() {
    let (fx, timer) = open_timed(long_limits());
    let found = Arc::new(Mutex::new(None));
    let slot = found.clone();
    let late_read = script(move |call, tx, session, _| {
        timer.advance_writer(Duration::from_secs(3601));
        *slot.lock().unwrap() = Some(tx.serve(all_notes(), session));
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, _) = Scripted::boxed(notes_table(&[], &[0]), vec![late_read]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("hook-read"), session).unwrap();
    failed(tx.request(full_write(vec![note("a", "one")])));
    let read = failed(found.lock().unwrap().take().unwrap());
    assert_eq!((read.code, read.message.as_str()), ("hook_timeout", "the server could not do this write in time"));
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
    timer.advance_writer(Duration::from_secs(3601));
    let late = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((closed.code, closed.reason.as_deref()), ("transaction_closed", Some("hook_timeout")));
    assert_eq!(state(&fx), before, "nothing is stored");
    assert_writer_serves(&fx, "next");

    let before = state(&fx);
    let tx = begin(&fx, "late-rollback");
    written(tx.request(full_write(vec![note("b", "two")])));
    timer.advance_writer(Duration::from_secs(3601));
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    assert_eq!(state(&fx), before);
}

/// The name of the writer thread, whose CPU clock the test timer moves.
const WRITER: &str = "ferrobase-writer";

/// G112: the limit of `db.transaction` counts CPU time. A transaction that waits (2 s of wall time, past its limit of
/// 1 s) but uses little CPU commits, while the wall backstop (3 s) is not past.
#[test]
fn a_transaction_that_waits_on_the_clock_but_uses_little_cpu_commits() {
    let (fx, timer) = open_timed(HookLimits::default());
    let before = state(&fx);
    let tx = begin(&fx, "waits");
    written(tx.request(full_write(vec![note("a", "one")])));
    timer.advance_wall(Duration::from_secs(2));
    timer.advance_cpu_of(WRITER, Duration::from_millis(10));
    assert_eq!(committed(tx.request(TxRequest::Commit { key: None })), before.seq + 1);
}

/// G112: past its CPU limit (1.1 s of writer CPU with a limit of 1 s, and no wall time) the next request fails with the
/// name that apps know.
#[test]
fn a_transaction_past_its_cpu_limit_fails_at_the_next_request() {
    let (fx, timer) = open_timed(HookLimits::default());
    let before = state(&fx);
    let tx = begin(&fx, "past-cpu");
    written(tx.request(full_write(vec![note("a", "one")])));
    timer.advance_cpu_of(WRITER, Duration::from_millis(1100));
    let late = failed(tx.request(all_notes()));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((closed.code, closed.reason.as_deref()), ("transaction_closed", Some("hook_timeout")));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
}

/// G112: the wall backstop (3 s) ends a transaction that waits and uses no CPU, and the write that is queued behind it
/// runs.
#[test]
fn the_wall_backstop_ends_a_transaction_that_waits() {
    let (fx, timer) = open_timed(HookLimits::default());
    let before = state(&fx);
    let tx = begin(&fx, "past-wall");
    written(tx.request(full_write(vec![note("a", "one")])));
    let queued = write_on_a_thread(&fx, vec![note("queued", "queued")]);
    timer.advance_wall(Duration::from_secs(3));
    let late = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction_wall")));
    let seq = queued.recv_timeout(HANG_GUARD).expect("the writer serves the queued write").unwrap();
    assert_eq!(seq, before.seq + 1, "only the queued write committed");
}

/// G112: the CPU time of the JS turns of the holding call, which the runtime adds to the meter of the handle, counts in
/// the limit: 1.1 s of it refuses the commit.
#[test]
fn the_js_cpu_of_the_holding_call_counts() {
    let (fx, _timer) = open_timed(HookLimits::default());
    let before = state(&fx);
    let tx = begin(&fx, "js-cpu");
    written(tx.request(full_write(vec![note("a", "one")])));
    tx.cpu_meter().store(1_100_000_000, Ordering::SeqCst);
    let late = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
}

/// A fixture whose request fault moves only the CPU clock of the writer past the limit of `db.transaction`, for the
/// next request that `moves` chooses once the flag is set: the progress handler then stops its statement.
fn open_cpu_moved(moves: fn(&TxRequest) -> bool) -> (Fx, Arc<AtomicBool>) {
    let timer = Arc::new(TestTimer::default());
    let mover = timer.clone();
    let armed = Arc::new(AtomicBool::new(false));
    let trigger = armed.clone();
    let fault: RequestFault = Box::new(move |_conn: &rusqlite::Connection, request: &TxRequest| {
        if moves(request) && trigger.swap(false, Ordering::SeqCst) {
            mover.advance_cpu_of(WRITER, Duration::from_secs(2));
        }
        None
    });
    let options = Options { hook_limits: HookLimits::default(), hook_timer: timer, request_fault: Some(fault), ..Options::default() };
    (open_options(options), armed)
}

/// G112: the CPU limit stops a statement that runs, a find and a raw statement.
#[test]
fn the_cpu_limit_stops_a_statement_that_runs() {
    let (fx, armed) = open_cpu_moved(|request| matches!(request, TxRequest::Find { .. }));
    many_notes(&fx);
    let before = state(&fx);
    let tx = begin(&fx, "cpu-find");
    written(tx.request(full_write(vec![author("a")])));
    armed.store(true, Ordering::SeqCst);
    let reply = tx.request(all_notes());
    assert_stopped_at_the_end(&fx, &tx, reply, &before, "cpu-find");

    let (fx, armed) = open_cpu_moved(|request| matches!(request, TxRequest::Sql { .. }));
    many_notes(&fx);
    let before = state(&fx);
    let tx = begin(&fx, "cpu-sql");
    written(tx.request(full_write(vec![author("a")])));
    armed.store(true, Ordering::SeqCst);
    let text = "SELECT count(*) AS n FROM \"demo_notes\" AS a, \"demo_notes\" AS b".into();
    let reply = tx.request(TxRequest::Sql { text, params: Vec::new(), scope: None });
    assert_stopped_at_the_end(&fx, &tx, reply, &before, "cpu-sql");
}

/// A timer with no thread CPU clock, over the wall clock of a test timer.
struct NoCpuClock(Arc<TestTimer>);

impl ferrobase_data::HookTimer for NoCpuClock {
    fn now(&self) -> std::time::Instant {
        self.0.now()
    }

    fn thread_cpu(&self) -> Option<Duration> {
        None
    }
}

/// G112, fail closed: with no CPU clock the wall time counts, so the limit of 1 s ends at 1 s of wall time.
#[test]
fn a_transaction_with_no_cpu_clock_counts_wall_time() {
    let timer = Arc::new(TestTimer::default());
    let options = Options { hook_limits: HookLimits::default(), hook_timer: Arc::new(NoCpuClock(timer.clone())), ..Options::default() };
    let fx = open_options(options);
    let tx = begin(&fx, "no-cpu-clock");
    written(tx.request(full_write(vec![note("a", "one")])));
    timer.advance_wall(Duration::from_millis(1100));
    let late = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((late.code, late.reason.as_deref()), ("hook_timeout", Some("db_transaction")));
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
            mover.advance_writer(Duration::from_secs(3601));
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
    let error = failed(tx.request(TxRequest::Write { records: true, authority: Authority::User(bob()), ops: vec![note("a", "one")] }));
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
    written(tx.request(TxRequest::Write { records: true, authority: Authority::User(bob()), ops: vec![note("a", "one")] }));
    let kinds: Vec<HookKind> = seen.calls().iter().map(|(call, _, _)| call.kind).collect();
    assert_eq!(kinds, vec![HookKind::Guard, HookKind::Before]);

    written(tx.request(full_write(vec![note("b", "two")])));
    let kinds: Vec<HookKind> = seen.calls().iter().map(|(call, _, _)| call.kind).collect();
    assert_eq!(kinds, vec![HookKind::Guard, HookKind::Before, HookKind::Before], "a full write has no guard call");

    // The rules run for the user and not for full authority.
    let denied = failed(tx.request(TxRequest::Write { records: true, authority: Authority::User(bob()), ops: vec![note("c", "frozen")] }));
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
        let nested = tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author("by-hook")] }, session);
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
    TxRequest::Find {
        authority: Authority::Full,
        collection: name("authors"),
        filter: None,
        order: Vec::new(),
        limit: None,
        expand: None,
        shape: ferrobase_data::ReadShape::default(),
    }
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
    written(tx.request(TxRequest::Write { records: true, authority: Authority::User(bob()), ops: vec![note("a", "one")] }));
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

/// A request fault that moves the hook timer past the end of `db.transaction` (one hour) on the writer thread, in the
/// first request that `moves` matches after the test arms it: after the end check of the request, before it runs.
fn moves_past_the_end(timer: &Arc<TestTimer>, moves: fn(&TxRequest) -> bool) -> (RequestFault, Arc<AtomicBool>) {
    let mover = timer.clone();
    let armed = Arc::new(AtomicBool::new(false));
    let trigger = armed.clone();
    let fault: RequestFault = Box::new(move |_conn: &rusqlite::Connection, request: &TxRequest| {
        if moves(request) && trigger.swap(false, Ordering::SeqCst) {
            mover.advance_writer(Duration::from_secs(3601));
        }
        None
    });
    (fault, armed)
}

/// A fixture whose request fault moves the hook timer past the end (`moves_past_the_end`), and the flag that arms it.
fn open_moved(moves: fn(&TxRequest) -> bool) -> (Fx, Arc<AtomicBool>) {
    let timer = Arc::new(TestTimer::default());
    let (fault, armed) = moves_past_the_end(&timer, moves);
    let fx = open_options(Options { hook_limits: long_limits(), hook_timer: timer, request_fault: Some(fault), ..Options::default() });
    (fx, armed)
}

/// 500 notes: a read of them all runs many more SQLite instructions than one step of the progress handler (1,000).
fn many_notes(fx: &Fx) {
    let ops = (0..500).map(|index| note(&format!("n{index}"), "many")).collect();
    fx.db.write_as(&Authority::Full, ops).unwrap();
}

/// `reply` is the stop of a statement at the end of `db.transaction`: the fatal `hook_timeout`. The next request gets
/// `transaction_closed` with the reason `hook_timeout`, the state is as `before`, and the writer serves the next write.
/// Gives the message of the stop.
fn assert_stopped_at_the_end(fx: &Fx, tx: &TxHandle, reply: TxReply, before: &State, request_id: &str) -> String {
    let stopped = failed(reply);
    assert_eq!((stopped.code, stopped.reason.as_deref()), ("hook_timeout", Some("db_transaction")), "{stopped:?}");
    let closed = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((closed.code, closed.reason.as_deref()), ("transaction_closed", Some("hook_timeout")));
    assert_eq!(&state(fx), before);
    assert_writer_serves(fx, "next");
    assert_closed_by_its_end(request_id);
    stopped.message
}

/// The end of `db.transaction` stops a find that runs (G93), not only the next request: the timer passes the end after
/// the end check of the find, and the progress handler stops the find.
#[test]
fn the_end_of_db_transaction_stops_a_find_that_runs() {
    let (fx, armed) = open_moved(|request| matches!(request, TxRequest::Find { .. }));
    many_notes(&fx);
    let before = state(&fx);
    let tx = begin(&fx, "stopped-find");
    written(tx.request(full_write(vec![author("a")])));
    armed.store(true, Ordering::SeqCst);
    let reply = tx.request(all_notes());
    let message = assert_stopped_at_the_end(&fx, &tx, reply, &before, "stopped-find");
    assert_eq!(message, "the server could not do this read in time");
}

/// As `the_end_of_db_transaction_stops_a_find_that_runs`, for an aggregate: a sum reads each row.
#[test]
fn the_end_of_db_transaction_stops_an_aggregate_that_runs() {
    let (fx, armed) = open_moved(|request| matches!(request, TxRequest::Aggregate { .. }));
    many_notes(&fx);
    let before = state(&fx);
    let tx = begin(&fx, "stopped-sum");
    written(tx.request(full_write(vec![author("a")])));
    armed.store(true, Ordering::SeqCst);
    let sum = TxRequest::Aggregate {
        authority: Authority::Full,
        collection: name("notes"),
        filter: None,
        query: AggregateQuery {
            group_by: Vec::new(),
            measures: vec![Measure { function: AggregateFn::Sum, field: Some("count".into()), name: "total".into() }],
        },
    };
    let reply = tx.request(sum);
    let message = assert_stopped_at_the_end(&fx, &tx, reply, &before, "stopped-sum");
    assert_eq!(message, "the server could not do this read in time");
}

/// One project with 2,000 docs: the delete of the project cascades to each doc in one statement, which runs many more
/// SQLite instructions than one step of the progress handler.
fn project_with_many_docs(fx: &Fx) {
    let project = Op::Insert { collection: name("projects"), row: row(&[("id", text(&test_id("p")))]) };
    fx.db.write_as(&Authority::Full, vec![project]).unwrap();
    let docs = (0..2000)
        .map(|index| Op::Insert {
            collection: name("docs"),
            row: row(&[("id", text(&test_id(&format!("d{index}")))), ("project", text(&test_id("p"))), ("title", text("doc"))]),
        })
        .collect();
    fx.db.write_as(&Authority::Full, docs).unwrap();
}

/// The count of the stored projects and of the stored docs.
fn projects_and_docs(fx: &Fx) -> (usize, usize) {
    let count = |collection: &str| fx.db.find_records(&Authority::Full, &name(collection), None, &[], None).unwrap().len();
    (count("projects"), count("docs"))
}

/// The delete of the project `p`, whose `before` hook is `hook`: the session, the record of its calls, and the request.
fn delete_project_with(hook: Script) -> (Box<dyn HookSession>, scripted::Seen, TxRequest) {
    let mut table = HookTable::default();
    table.before.insert((name("projects"), Operation::Delete), vec![0]);
    let (session, seen) = Scripted::boxed(table, vec![hook]);
    (session, seen, full_write(vec![Op::Delete { collection: name("projects"), id: test_id("p").into() }]))
}

/// The end of `db.transaction` stops the SQL of a record write that runs (G93): the `before` hook of the delete moves
/// the timer past the end, and the progress handler stops the cascade of the delete. Nothing of the op commits.
#[test]
fn the_end_of_db_transaction_stops_the_sql_of_a_record_write_that_runs() {
    let (fx, timer) = open_timed(long_limits());
    project_with_many_docs(&fx);
    let before = state(&fx);
    let passes_the_end = script(move |_, _, _, _| {
        timer.advance_writer(Duration::from_secs(3601));
        Ok(HookReply::Done)
    });
    let (session, seen, delete) = delete_project_with(passes_the_end);
    let tx = crate::scripted::full_transaction(&fx.db, origin("stopped-delete"), session).unwrap();
    let reply = tx.request(delete);
    assert_eq!(seen.count(), 1);
    let message = assert_stopped_at_the_end(&fx, &tx, reply, &before, "stopped-delete");
    assert_eq!(message, "the server could not do this write in time");
    assert_eq!(projects_and_docs(&fx), (1, 2000), "nothing of the op committed");
}

/// The handlers nest (G93): the `before` hook of the delete runs a raw statement (its own handler, on top of the handler
/// of the request), and then moves the timer past the end. The handler of the request is back after the raw statement,
/// so it stops the cascade of the delete.
#[test]
fn the_end_still_stops_a_record_write_after_a_raw_statement_of_its_hook() {
    let (fx, timer) = open_timed(long_limits());
    project_with_many_docs(&fx);
    let before = state(&fx);
    let raw_reply = Arc::new(Mutex::new(None));
    let slot = raw_reply.clone();
    let raw_then_late = script(move |_, tx, session, _| {
        let reply = tx.serve(TxRequest::Sql { text: "SELECT 1 AS one".into(), params: Vec::new(), scope: None }, session);
        *slot.lock().unwrap() = Some(reply);
        timer.advance_writer(Duration::from_secs(3601));
        Ok(HookReply::Done)
    });
    let (session, seen, delete) = delete_project_with(raw_then_late);
    let tx = crate::scripted::full_transaction(&fx.db, origin("raw-then-delete"), session).unwrap();
    let reply = tx.request(delete);
    assert_eq!(seen.count(), 1);
    let raw = raw_reply.lock().unwrap().take();
    assert!(matches!(&raw, Some(TxReply::SqlRows(rows)) if rows.len() == 1), "the raw statement ran: {raw:?}");
    assert_stopped_at_the_end(&fx, &tx, reply, &before, "raw-then-delete");
    assert_eq!(projects_and_docs(&fx), (1, 2000), "nothing of the op committed");
}

/// As `the_end_of_db_transaction_stops_a_find_that_runs`, for a find with an expand: 500 notes of one author, each with
/// its author expanded.
#[test]
fn the_end_of_db_transaction_stops_a_find_with_an_expand_that_runs() {
    let (fx, armed) = open_moved(|request| matches!(request, TxRequest::Find { expand: Some(_), .. }));
    fx.db.write_as(&Authority::Full, vec![author("ann")]).unwrap();
    let notes = (0..500)
        .map(|index| Op::Insert {
            collection: name("notes"),
            row: row(&[("id", text(&test_id(&format!("n{index}")))), ("title", text("many")), ("author", text(&test_id("ann")))]),
        })
        .collect();
    fx.db.write_as(&Authority::Full, notes).unwrap();
    let before = state(&fx);
    let tx = begin(&fx, "stopped-expand");
    written(tx.request(full_write(vec![author("a")])));
    armed.store(true, Ordering::SeqCst);
    let expand = schema().expand_plan(&name("notes"), &["author".to_string()]).unwrap();
    let find = TxRequest::Find {
        authority: Authority::Full,
        collection: name("notes"),
        filter: None,
        order: Vec::new(),
        limit: None,
        expand: Some(expand),
        shape: ferrobase_data::ReadShape::default(),
    };
    let reply = tx.request(find);
    assert_stopped_at_the_end(&fx, &tx, reply, &before, "stopped-expand");
}

/// What the statement trace of the writer thread of `the_end_of_db_transaction_stops_the_expand_statement_that_runs`
/// does: when `armed` is set, it keeps the text of each statement that starts, and at the first statement on `authors`
/// it moves `timer` past the end of `db.transaction`.
struct ExpandMove {
    timer: Arc<TestTimer>,
    armed: Arc<AtomicBool>,
    started: Arc<Mutex<Vec<String>>>,
}

thread_local! {
    static EXPAND_MOVE: std::cell::RefCell<Option<ExpandMove>> = const { std::cell::RefCell::new(None) };
}

fn move_at_the_expand(event: rusqlite::trace::TraceEvent<'_>) {
    let rusqlite::trace::TraceEvent::Stmt(_, sql) = event else { return };
    EXPAND_MOVE.with(|slot| {
        let slot = slot.borrow();
        let Some(mover) = slot.as_ref().filter(|mover| mover.armed.load(Ordering::SeqCst)) else { return };
        mover.started.lock().unwrap().push(sql.to_string());
        if sql.contains("authors") {
            mover.armed.store(false, Ordering::SeqCst);
            mover.timer.advance_writer(Duration::from_secs(3601));
        }
    });
}

/// The end of `db.transaction` stops the expand statement of a find (G93): the timer passes the end when the expand
/// statement starts, after the find statement ended. 1,000 notes, each with its own author: the read of the 1,000
/// authors runs many more SQLite instructions than one step of the progress handler (1,000).
#[test]
fn the_end_of_db_transaction_stops_the_expand_statement_that_runs() {
    let timer = Arc::new(TestTimer::default());
    let fx = open_options(Options { hook_limits: long_limits(), hook_timer: timer.clone(), ..Options::default() });
    fx.db.write_as(&Authority::Full, (0..1000).map(|index| author(&format!("a{index}"))).collect()).unwrap();
    let notes = (0..1000)
        .map(|index| Op::Insert {
            collection: name("notes"),
            row: row(&[
                ("id", text(&test_id(&format!("n{index}")))),
                ("title", text("many")),
                ("author", text(&test_id(&format!("a{index}")))),
            ]),
        })
        .collect();
    fx.db.write_as(&Authority::Full, notes).unwrap();
    let armed = Arc::new(AtomicBool::new(false));
    let started: Arc<Mutex<Vec<String>>> = Arc::default();
    let mover = ExpandMove { timer, armed: armed.clone(), started: started.clone() };
    fx.db
        .with_writer(move |conn| {
            EXPAND_MOVE.with(|slot| *slot.borrow_mut() = Some(mover));
            conn.trace_v2(rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT, Some(move_at_the_expand));
        })
        .unwrap();
    let before = state(&fx);
    let tx = begin(&fx, "stopped-expand-statement");
    written(tx.request(full_write(vec![author("a")])));
    armed.store(true, Ordering::SeqCst);
    let expand = schema().expand_plan(&name("notes"), &["author".to_string()]).unwrap();
    let find = TxRequest::Find {
        authority: Authority::Full,
        collection: name("notes"),
        filter: None,
        order: Vec::new(),
        limit: None,
        expand: Some(expand),
        shape: ferrobase_data::ReadShape::default(),
    };
    let reply = tx.request(find);
    let started = started.lock().unwrap().clone();
    assert!(!armed.load(Ordering::SeqCst), "the expand statement started: {started:?}");
    assert!(
        started.first().is_some_and(|sql| sql.contains("notes") && !sql.contains("authors")),
        "the find statement ran first: {started:?}"
    );
    assert_stopped_at_the_end(&fx, &tx, reply, &before, "stopped-expand-statement");
}
