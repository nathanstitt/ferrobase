//! The explicit transaction of server code (spec sections 6.4, 8.5 and 8.7): `Database::transaction` opens it on
//! the writer thread, `TxHandle::request` sends its requests, and a commit, a rollback, a dropped handle or the
//! limit of `db.transaction` ends it. A scripted `HookSession` runs the hooks; no JS runs. Each test that has
//! hooks asserts the number of hook calls. A test waits on events (a channel, a barrier, a thread's end); the
//! hang guard only turns a hang into a failure.
#[path = "support/events.rs"]
mod events;
#[path = "support/scripted.rs"]
mod scripted;
mod support;

use std::{
    sync::{Arc, Barrier, Mutex, mpsc},
    time::{Duration, Instant},
};

use ferrobase_data::{
    Authority, CheckOperation, CollectionName, Commit, Database, DbError, HookCall, HookError, HookKind, HookLimits, HookReply,
    HookSession, HookTable, Op, Operation, Options, Origin, PackageName, RequestFault, Row, Schema, TxHandle, TxReply, TxRequest, TxServer,
    User, Value, WriteError, test_id,
};
use scripted::{Script, Scripted, keeps, never_ends, record_of};

/// A wait for an event that does not come within this time is a hang: the test fails. It is not a time limit
/// of the code under test.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// `notes`: the create rule refuses the title `frozen`; `author` points to `authors`. `tags` point to `notes`
/// with `restrict`, which the tables of this test make a deferred foreign key, so that a commit can fail.
/// `docs`: an editor of the doc's project (a row of `members`) creates a doc.
const SCHEMA: &str = r#"{
    "formatVersion": 4,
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
    Schema::from_compiled(&PackageName::parse("app").unwrap(), SCHEMA).unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("app/{collection}")).unwrap()
}

fn bob() -> User {
    User { id: test_id("bob").into(), role: "member".into() }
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
    HookLimits { db_transaction: Duration::from_secs(3600), ..HookLimits::default() }
}

fn open_with(limits: HookLimits) -> Fx {
    open_options(Options { hook_limits: limits, ..Options::default() })
}

/// Opens with `options`; its `on_commit` is replaced by the recorder of the fixture.
fn open_options(mut options: Options) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    options.on_commit = Box::new(move |commit| sink.lock().unwrap().push(commit));
    options.wait_for_disk = false;
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    // A deferred foreign key is checked at the commit, not at the statement.
    let ddl = support::ddl(&schema()).replace("ON DELETE RESTRICT", "ON DELETE NO ACTION DEFERRABLE INITIALLY DEFERRED");
    assert!(ddl.contains("DEFERRABLE INITIALLY DEFERRED"), "the tags table has a deferred foreign key");
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), commits, _dir: dir }
}

fn open() -> Fx {
    open_with(long_limits())
}

fn origin(request_id: &str) -> Origin {
    Origin { request_id: request_id.into(), caller: None, depth: 0 }
}

/// A session with no hooks.
fn no_hooks() -> Box<dyn HookSession> {
    Scripted::boxed(HookTable::default(), Vec::new()).0
}

fn begin(fx: &Fx, request_id: &str) -> TxHandle {
    fx.db.transaction(origin(request_id), no_hooks()).unwrap()
}

fn full_write(ops: Vec<Op>) -> TxRequest {
    TxRequest::Write { authority: Authority::Full, ops }
}

fn all_notes() -> TxRequest {
    TxRequest::Find { authority: Authority::Full, collection: name("notes"), filter: None, order: Vec::new(), limit: None }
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
    std::thread::spawn(move || {
        let _ = sent.send(db.write_as(&Authority::Full, ops));
    });
    result
}

/// The writer serves the next command: the connection has no open transaction (asked on the writer thread,
/// before the closure's own clean-up), and a plain write from another thread commits.
fn assert_writer_serves(fx: &Fx, id: &str) {
    let before = fx.db.seq().unwrap();
    let seq = write_on_a_thread(fx, vec![note(id, "plain")]).recv_timeout(HANG_GUARD).expect("the next write is served").unwrap();
    assert_eq!(seq, before + 1);
    assert!(stored_note(fx, id).is_some());
    let autocommit = fx.db.with_writer(|conn| conn.is_autocommit()).unwrap();
    assert!(autocommit, "no transaction stays open on the writer connection");
}

fn script(
    f: impl Fn(&HookCall, &mut dyn TxServer, &mut dyn HookSession, Instant) -> Result<HookReply, HookError> + Send + Sync + 'static,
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

    let seq = committed(tx.request(TxRequest::Commit));
    assert_eq!(seq, fx.db.seq().unwrap(), "the reply has the number that the database stored");
    let commits = fx.commits.lock().unwrap().clone();
    assert_eq!(commits.len(), 1, "one commit for the whole transaction, published before the reply");
    assert_eq!(commits[0].seq, seq);
    assert_eq!(commits[0].changes.len(), 2);
    assert_eq!(fx.db.find_records(&Authority::Full, &name("notes"), None, &[], None).unwrap().len(), 2);
    assert_writer_serves(&fx, "next");
}

#[test]
fn a_reader_during_the_transaction_sees_the_state_before_it_and_the_new_state_after_the_commit() {
    let fx = open();
    let tx = begin(&fx, "reader");
    written(tx.request(full_write(vec![note("a", "one")])));
    let open = Arc::new(Barrier::new(2));
    let (seen, result) = mpsc::channel();
    let (db, gate) = (fx.db.clone(), open.clone());
    let reader = std::thread::spawn(move || {
        gate.wait();
        let _ = seen.send(db.get_record(&Authority::Full, &name("notes"), &test_id("a").into()).unwrap());
    });
    // The reader runs while the transaction is open: the test holds the handle until the answer comes.
    open.wait();
    let during = result.recv_timeout(HANG_GUARD).expect("a reader is not blocked by an open transaction");
    assert_eq!(during, None);
    reader.join().unwrap();
    committed(tx.request(TxRequest::Commit));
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
}

#[test]
fn a_panic_of_the_owner_rolls_back_and_the_writer_serves_the_next_write() {
    let fx = open();
    let tx = begin(&fx, "panics");
    let owner = std::thread::spawn(move || {
        written(tx.request(full_write(vec![note("a", "one")])));
        panic!("the owner of the transaction fails");
    });
    assert!(owner.join().is_err(), "the owner panicked");
    assert_writer_serves(&fx, "next");
    assert!(stored_note(&fx, "a").is_none());
    assert_eq!(fx.commits.lock().unwrap().len(), 1, "only the next write is published");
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
}

#[test]
fn a_request_after_the_end_gets_transaction_closed_and_never_writes() {
    let fx = open();
    let tx = begin(&fx, "after-commit");
    written(tx.request(full_write(vec![note("a", "one")])));
    committed(tx.request(TxRequest::Commit));
    let before = state(&fx);
    let late = failed(tx.request(full_write(vec![note("late", "late")])));
    assert_eq!(late.code, "transaction_closed");
    assert_eq!(late.reason, None, "a commit is a plain end");
    assert_eq!(failed(tx.request(TxRequest::Commit)).code, "transaction_closed", "a second commit");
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
    committed(tx.request(TxRequest::Commit));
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
    committed(tx.request(TxRequest::Commit));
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
    let error = failed(tx.request(TxRequest::Commit));
    assert_eq!(error.code, "storage");
    assert_eq!(state(&fx), before, "no row, no number and no commit of the failed transaction");
    assert_eq!(failed(tx.request(TxRequest::Commit)).code, "transaction_closed");
    assert_writer_serves(&fx, "next");
}

#[test]
fn the_limit_of_db_transaction_ends_an_idle_transaction() {
    events::start();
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
    let closed = failed(tx.request(TxRequest::Commit));
    assert_eq!(closed.code, "transaction_closed");
    assert_eq!(closed.reason.as_deref(), Some("db_transaction"), "the reason names the limit that ended it");
    assert_eq!(fx.db.seq().unwrap(), before.seq + 1, "the transaction made no commit");
    let logged: Vec<_> =
        events::with_field("request_id", "tx-idle").into_iter().filter(|event| event.level == tracing::Level::ERROR).collect();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].fields.get("limit").map(String::as_str), Some("db_transaction"));
    assert_writer_serves(&fx, "next");
}

/// The limit of `db.transaction` is 500 ms and not smaller: the write request must reach the writer before the
/// limit ends, else it gets `transaction_closed` and no hook runs (the count of calls then fails the test).
#[test]
fn a_hook_in_a_transaction_gets_the_earliest_of_the_three_limits() {
    let fx = open_with(HookLimits {
        record: Duration::from_secs(10),
        transaction: Duration::from_secs(10),
        db_transaction: Duration::from_millis(500),
        ..HookLimits::default()
    });
    let before = state(&fx);
    let (session, seen) = Scripted::boxed(notes_table(&[], &[0]), vec![never_ends()]);
    let tx = fx.db.transaction(origin("tx-hook"), session).unwrap();
    let error = failed(tx.request(full_write(vec![note("a", "one")])));
    assert_eq!(error.code, "hook_timeout");
    assert_eq!(error.reason.as_deref(), Some("db_transaction"), "the limit of db.transaction ended first");
    assert_eq!(seen.count(), 1);
    let (_, deadline, called) = seen.calls()[0].clone();
    assert!(deadline.saturating_duration_since(called) <= Duration::from_millis(500), "the deadline is not a hook limit of 10 s");
    // A time-out is fatal: the transaction cannot commit.
    let closed = failed(tx.request(TxRequest::Commit));
    assert_eq!(closed.code, "transaction_closed");
    assert_eq!(closed.reason.as_deref(), Some("hook_timeout"));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
}

#[test]
fn a_guard_runs_before_its_op_inside_a_transaction_for_a_user_write() {
    let fx = open();
    let (session, seen) = Scripted::boxed(notes_table(&[0], &[1]), vec![keeps(), keeps()]);
    let tx = fx.db.transaction(origin("guard"), session).unwrap();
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
    committed(tx.request(TxRequest::Commit));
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
    committed(tx.request(TxRequest::Commit));
    assert!(fx.db.check(&bob(), CheckOperation::Create, &name("docs"), &doc, None).unwrap());
}

#[test]
fn a_hook_in_a_transaction_writes_and_cannot_end_the_transaction() {
    let fx = open();
    let ends: Arc<Mutex<Vec<TxReply>>> = Arc::default();
    let slot = ends.clone();
    let hook = script(move |call, tx, session, _| {
        let mut replies = slot.lock().unwrap();
        replies.push(tx.serve(TxRequest::Commit, session));
        replies.push(tx.serve(TxRequest::Rollback, session));
        let nested = tx.serve(TxRequest::Write { authority: Authority::Full, ops: vec![author("by-hook")] }, session);
        assert!(matches!(nested, TxReply::Written(_)), "{nested:?}");
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::boxed(notes_table(&[], &[0]), vec![hook]);
    let tx = fx.db.transaction(origin("nested"), session).unwrap();
    written(tx.request(full_write(vec![note("a", "one")])));
    assert_eq!(seen.count(), 1);
    assert_eq!(seen.calls()[0].0.origin.depth, 0, "a write of the transaction has the depth of its origin");
    for reply in ends.lock().unwrap().drain(..) {
        assert_eq!(failed(reply).code, "unavailable_here", "a hook cannot commit or roll back the transaction of its write");
    }
    committed(tx.request(TxRequest::Commit));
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
    TxRequest::Find { authority: Authority::Full, collection: name("authors"), filter: None, order: Vec::new(), limit: None }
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
        let closed = failed(tx.request(TxRequest::Commit));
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
    let tx = fx.db.transaction(origin("guard-write"), session).unwrap();
    written(tx.request(TxRequest::Write { authority: Authority::User(bob()), ops: vec![note("a", "one")] }));
    assert_eq!(seen.count(), 1);
    let reply = reply.lock().unwrap().take();
    assert!(matches!(&reply, Some(TxReply::Failed(DbError { code: "unavailable_here", .. }))), "{reply:?}");
    committed(tx.request(TxRequest::Commit));
    assert!(state(&fx).authors.is_empty());
}

#[test]
fn a_fatal_error_ends_the_transaction_and_it_cannot_commit() {
    let fx = open();
    let before = state(&fx);
    let deep = Origin { request_id: "deep".into(), caller: None, depth: HookLimits::default().depth + 1 };
    let tx = fx.db.transaction(deep, no_hooks()).unwrap();
    let error = failed(tx.request(full_write(vec![note("a", "one")])));
    assert_eq!(error.code, "server_error");
    let closed = failed(tx.request(TxRequest::Commit));
    assert_eq!(closed.code, "transaction_closed");
    assert_eq!(closed.reason.as_deref(), Some("server_error"));
    assert_eq!(state(&fx), before);
    assert_writer_serves(&fx, "next");
}
