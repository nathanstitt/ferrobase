//! Hook sessions in the write path (spec sections 8.4, 8.7, 8.8, 9.1, 9.2, 9.5 and 16.2), with a scripted
//! `HookSession` and no JS. Each test asserts the number of hook calls.
use crate::events;
use crate::scripted;
use crate::support;
use crate::timer;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ferrobase_data::{
    AggregateFn, AggregateQuery, Authority, CollectionName, Commit, Database, DbError, HookCall, HookDeadline, HookError, HookInput,
    HookKind, HookLimits, HookReply, HookSession, HookTable, Limit, Measure, Op, OpKind, OpenError, Operation, Options, Origin,
    PackageName, RequestFault, Row, Schema, TimeoutKind, TxReply, TxRequest, User, Value, WriteError, WriteKey, Written, test_id,
};
use scripted::{Script, Scripted, Seen, keeps, never_ends, record_of, spends};
use timer::TestTimer;

/// `notes`: the create rule refuses the title `frozen`; `secret` is written only by an admin; `count` has no
/// rule; `author` points to `authors`. `authors`: open rules.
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
                "secret": { "type": "int", "required": false, "write": { "_user": { "role": { "_eq": "admin" } } } },
                "author": { "type": "relation", "target": "authors", "required": false, "onDelete": "setNull" }
            },
            "indexes": [],
            "rules": { "read": {}, "create": { "title": { "_neq": "frozen" } }, "update": {}, "delete": {} }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

/// A note whose id is `test_id(id)`.
fn note(id: &str, title: &str) -> Op {
    Op::Insert { collection: name("notes"), row: row(&[("id", text(&test_id(id))), ("title", text(title))]) }
}

fn author(id: &str) -> Op {
    Op::Insert { collection: name("authors"), row: row(&[("id", text(&test_id(id))), ("name", text("ann"))]) }
}

fn key(text: &str) -> WriteKey {
    WriteKey::parse(text).unwrap()
}

struct Fx {
    db: Database,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

fn open_with(limits: HookLimits) -> Fx {
    open_options(Options { hook_limits: limits, ..Options::default() })
}

/// Opens with `options`; its `on_commit` is replaced by the recorder of the fixture.
fn open_options(mut options: Options) -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    options.on_commit = Box::new(move |commit| sink.lock().unwrap().push(commit));
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db, commits, _dir: dir }
}

fn open() -> Fx {
    open_with(HookLimits::default())
}

fn origin(request_id: &str) -> Origin {
    Origin::new(request_id.into(), Some(alice()))
}

fn as_alice() -> Authority {
    Authority::User(alice())
}

/// A client write of alice with a session.
fn write(fx: &Fx, ops: Vec<Op>, session: Box<dyn HookSession>) -> Result<Written, WriteError> {
    fx.db.write_keyed_with(&as_alice(), origin("w"), None, ops, Some(session))
}

/// A table with the given `before` hooks.
fn before(entries: &[(&str, Operation, &[usize])]) -> HookTable {
    let mut table = HookTable::default();
    for (collection, operation, indexes) in entries {
        table.before.insert((name(collection), *operation), indexes.to_vec());
    }
    table
}

fn script(
    f: impl Fn(&HookCall, &mut dyn ferrobase_data::TxServer, &mut dyn HookSession, HookDeadline) -> Result<HookReply, HookError>
    + Send
    + Sync
    + 'static,
) -> Script {
    Arc::new(f)
}

/// A create or update hook that sets `field` to `value`.
fn sets(field: &'static str, value: Value) -> Script {
    script(move |call, _, _, _| {
        let mut record = record_of(call).expect("a create or update hook");
        record.insert(field.into(), value.clone());
        Ok(HookReply::Record(record))
    })
}

fn rejects(reason: &'static str) -> Script {
    script(move |_, _, _, _| {
        Err(HookError::Rejected { reason: reason.into(), message: "not this one".into(), field: Some("title".into()) })
    })
}

/// What the database holds, the commits that it sent and the stored write keys: a refused batch leaves it as it was.
#[derive(Debug, PartialEq)]
struct State {
    notes: Vec<Row>,
    authors: Vec<Row>,
    seq: u64,
    commits: usize,
    writes: i64,
    tombstones: i64,
}

fn state(fx: &Fx) -> State {
    let all = |collection: &str| fx.db.find_records(&Authority::Full, &name(collection), None, &[], None).unwrap();
    let count = |table: &'static str| {
        let sql = match table {
            "_writes" => "SELECT count(*) FROM _writes",
            "_tombstones" => "SELECT count(*) FROM _tombstones",
            other => panic!("no count statement for {other}"),
        };
        fx.db.with_writer(move |conn| conn.query_row(sql, [], |r| r.get::<_, i64>(0))).unwrap().unwrap()
    };
    State {
        notes: all("notes"),
        authors: all("authors"),
        seq: fx.db.seq().unwrap(),
        commits: fx.commits.lock().unwrap().len(),
        writes: count("_writes"),
        tombstones: count("_tombstones"),
    }
}

fn stored_note(fx: &Fx, id: &str) -> Option<Row> {
    fx.db.get_record(&Authority::Full, &name("notes"), &test_id(id).into()).unwrap()
}

/// A plain write with no session commits: the writer serves the next command.
fn assert_writer_serves(fx: &Fx, id: &str) {
    let before = fx.db.seq().unwrap();
    let seq = fx.db.write(&alice(), vec![note(id, "plain")]).unwrap();
    assert_eq!(seq, before + 1);
    assert!(stored_note(fx, id).is_some());
}

#[test]
fn the_order_is_rule_then_type_check_then_hook_then_statement() {
    let fx = open();
    let read: Arc<Mutex<Option<TxReply>>> = Arc::default();
    let slot = read.clone();
    let hook = script(move |call, tx, session, _| {
        let id = test_id("c").into();
        *slot.lock().unwrap() = Some(tx.serve(
            TxRequest::Get { authority: Authority::Full, collection: name("notes"), id, fields: None, memory_bytes: None },
            session,
        ));
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let table = || before(&[("notes", Operation::Create, &[0])]);

    let (session, seen) = Scripted::boxed(table(), vec![hook.clone()]);
    let refused = write(&fx, vec![note("a", "frozen")], session).unwrap_err();
    assert_eq!(refused.code(), "rule_denied");
    assert_eq!(seen.count(), 0);

    let (session, seen) = Scripted::boxed(table(), vec![hook.clone()]);
    let wrong =
        Op::Insert { collection: name("notes"), row: row(&[("id", text(&test_id("b"))), ("title", text("t")), ("count", text("x"))]) };
    let refused = write(&fx, vec![wrong], session).unwrap_err();
    assert_eq!(refused.code(), "invalid_row");
    assert_eq!(refused.field(), Some("count"));
    assert_eq!(seen.count(), 0);

    let (session, seen) = Scripted::boxed(table(), vec![hook]);
    write(&fx, vec![note("c", "good")], session).unwrap();
    assert_eq!(seen.count(), 1);
    // Inside the hook the statement had not run yet.
    assert_eq!(read.lock().unwrap().take(), Some(TxReply::Record(None)));
    assert!(stored_note(&fx, "c").is_some());
}

#[test]
fn two_hooks_run_in_registration_order_and_the_second_sees_the_first() {
    let fx = open();
    let append = |suffix: &'static str| {
        script(move |call, _, _, _| {
            let mut record = record_of(call).unwrap();
            let Some(Value::Text(title)) = record.get("title").cloned() else { panic!("a title") };
            record.insert("title".into(), text(&format!("{title}{suffix}")));
            Ok(HookReply::Record(record))
        })
    };
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[1, 0])]), vec![append("2"), append("1")]);
    write(&fx, vec![note("a", "a")], session).unwrap();
    assert_eq!(stored_note(&fx, "a").unwrap()["title"], text("a12"));
    let calls = seen.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls.iter().map(|(call, _, _)| call.index).collect::<Vec<_>>(), [1, 0]);
    let HookInput::Before { record, old } = &calls[1].0.input else { panic!("a before call") };
    assert_eq!(record["title"], text("a1"));
    assert_eq!(*old, None);
    assert_eq!(calls[0].0.kind, HookKind::Before);
    assert_eq!(calls[0].0.operation, Some(Operation::Create));
    assert_eq!(calls[0].0.collection, name("notes"));
    assert_eq!(calls[0].0.origin, origin("w"));
}

#[test]
fn an_update_hook_gets_the_stored_row_and_a_delete_hook_gets_the_record_and_answers_done() {
    let fx = open();
    fx.db.write(&alice(), vec![note("a", "old")]).unwrap();
    let table = before(&[("notes", Operation::Update, &[0]), ("notes", Operation::Delete, &[1])]);
    let done = script(|_, _, _, _| Ok(HookReply::Done));
    let (session, seen) = Scripted::boxed(table, vec![keeps(), done]);
    let update = Op::Update { collection: name("notes"), id: test_id("a").into(), set: row(&[("title", text("new"))]) };
    let delete = Op::Delete { collection: name("notes"), id: test_id("a").into() };
    write(&fx, vec![update, delete], session).unwrap();
    let calls = seen.calls();
    assert_eq!(calls.len(), 2);
    let HookInput::Before { record, old: Some(old) } = &calls[0].0.input else { panic!("an update call") };
    assert_eq!((record["title"].clone(), old["title"].clone()), (text("new"), text("old")));
    let HookInput::Before { record, old: None } = &calls[1].0.input else { panic!("a delete call") };
    assert_eq!(record["title"], text("new"));
    assert_eq!(calls[1].0.operation, Some(Operation::Delete));
    assert!(stored_note(&fx, "a").is_none());
}

#[test]
fn a_rejection_stops_the_rest_and_stores_nothing() {
    let fx = open();
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0, 1])]), vec![rejects("no"), keeps()]);
    let error = write(&fx, vec![note("a", "a")], session).unwrap_err();
    assert_eq!(error, WriteError::Rejected { reason: "no".into(), message: "not this one".into(), field: Some("title".into()) });
    assert_eq!(
        (error.code(), error.to_string(), error.reason(), error.field()),
        ("rejected", "not this one".into(), Some("no"), Some("title"))
    );
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);
}

#[test]
fn a_reject_in_the_middle_of_a_batch() {
    let fx = open();
    let start = state(&fx);
    let reject_fourth = || {
        script(|call, _, _, _| {
            let record = record_of(call).unwrap();
            if record["title"] == text("n4") {
                return Err(HookError::Rejected { reason: "no".into(), message: "not the fourth".into(), field: Some("title".into()) });
            }
            Ok(HookReply::Record(record))
        })
    };
    let ops: Vec<Op> = (1..=5).map(|n| note(&format!("n{n}"), &format!("n{n}"))).collect();
    let k = key("reject-in-the-middle-1");
    let seen = Seen::default();
    let table = || before(&[("notes", Operation::Create, &[0])]);
    let first = fx.db.write_keyed_with(
        &as_alice(),
        origin("k1"),
        Some(&k),
        ops.clone(),
        Some(Scripted::with_seen(table(), vec![reject_fourth()], &seen)),
    );
    let rejected = WriteError::Rejected { reason: "no".into(), message: "not the fourth".into(), field: Some("title".into()) };
    assert_eq!(first.unwrap_err(), rejected);
    assert_eq!(seen.count(), 4);
    let after = state(&fx);
    assert_eq!((after.notes.clone(), after.seq, after.commits), (start.notes.clone(), start.seq, start.commits));
    assert_eq!(after.writes, 1, "the refusal is stored with the key");

    let again =
        fx.db.write_keyed_with(&as_alice(), origin("k2"), Some(&k), ops, Some(Scripted::with_seen(table(), vec![reject_fourth()], &seen)));
    let again = again.unwrap_err();
    assert!(matches!(&again, WriteError::Stored { .. }), "{again:?}");
    assert_eq!(
        (again.code(), again.to_string(), again.reason(), again.field()),
        ("rejected", "not the fourth".into(), Some("no"), Some("title"))
    );
    assert_eq!(seen.count(), 4, "a replay runs no hook");
    assert_eq!(state(&fx), after);
}

#[test]
fn a_forbidden_hook_is_stored_and_a_time_out_is_not() {
    let fx = open_with(HookLimits { record: Duration::from_millis(20), ..HookLimits::default() });
    let table = || before(&[("notes", Operation::Create, &[0])]);
    let denied = script(|_, _, _, _| Err(HookError::Denied));
    let seen = Seen::default();
    let k = key("forbidden-hook-key-1");
    let first = fx.db.write_keyed_with(
        &as_alice(),
        origin("f1"),
        Some(&k),
        vec![note("a", "a")],
        Some(Scripted::with_seen(table(), vec![denied.clone()], &seen)),
    );
    let first = first.unwrap_err();
    assert_eq!((first.code(), first.to_string()), ("rule_denied", "this write is not permitted".into()));
    let again = fx.db.write_keyed_with(
        &as_alice(),
        origin("f2"),
        Some(&k),
        vec![note("a", "a")],
        Some(Scripted::with_seen(table(), vec![denied], &seen)),
    );
    let again = again.unwrap_err();
    assert!(matches!(&again, WriteError::Stored { .. }), "{again:?}");
    assert_eq!((again.code(), again.to_string()), ("rule_denied", "this write is not permitted".into()));
    assert_eq!(seen.count(), 1);

    // A time-out is not a decision about the payload: the same key runs the batch again, and it can pass.
    let k = key("timed-out-hook-key-1");
    let first = fx.db.write_keyed_with(
        &as_alice(),
        origin("t1"),
        Some(&k),
        vec![note("b", "b")],
        Some(Scripted::with_seen(table(), vec![never_ends()], &seen)),
    );
    assert_eq!(first.unwrap_err(), WriteError::HookTimeout { limit: Limit::Record, op: OpKind::Write });
    let retry = fx.db.write_keyed_with(
        &as_alice(),
        origin("t2"),
        Some(&k),
        vec![note("b", "b")],
        Some(Scripted::with_seen(table(), vec![keeps()], &seen)),
    );
    retry.unwrap();
    assert_eq!(seen.count(), 3);
    assert!(stored_note(&fx, "b").is_some());
}

#[test]
fn the_record_limit_ends_a_hook_that_never_ends() {
    let fx = open_with(HookLimits { record: Duration::from_millis(20), transaction: Duration::from_secs(10), ..HookLimits::default() });
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![never_ends()]);
    let error = write(&fx, vec![note("a", "a")], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Record, op: OpKind::Write });
    assert_eq!((error.code(), error.to_string()), ("hook_timeout", "the server could not do this write in time".into()));
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "p");
}

#[test]
fn the_transaction_limit_ends_first_when_the_record_limit_is_larger() {
    let fx = open_with(HookLimits { record: Duration::from_secs(10), transaction: Duration::from_millis(20), ..HookLimits::default() });
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![never_ends()]);
    let error = write(&fx, vec![note("a", "a")], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Transaction, op: OpKind::Write });
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "p");
}

#[test]
fn a_time_out_in_the_middle_of_a_batch_rolls_back_and_the_next_session_is_fresh() {
    let fx = open_with(HookLimits { record: Duration::from_millis(20), ..HookLimits::default() });
    let start = state(&fx);
    let third_never_ends = script(|call, tx, session, deadline| {
        let record = record_of(call).unwrap();
        if record["title"] == text("n3") {
            return never_ends()(call, tx, session, deadline);
        }
        Ok(HookReply::Record(record))
    });
    let ops: Vec<Op> = (1..=4).map(|n| note(&format!("n{n}"), &format!("n{n}"))).collect();
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![third_never_ends]);
    assert_eq!(write(&fx, ops.clone(), session).unwrap_err(), WriteError::HookTimeout { limit: Limit::Record, op: OpKind::Write });
    assert_eq!(seen.count(), 3);
    assert_eq!(state(&fx), start);
    // The next batch, with a new session, runs each hook again from the start.
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![keeps()]);
    write(&fx, ops, session).unwrap();
    assert_eq!(seen.count(), 4);
    assert_eq!(state(&fx).notes.len(), 4);
}

#[test]
fn a_batch_of_500_inserts_passes_and_each_record_gets_a_new_record_limit() {
    let fx = open();
    let ops: Vec<Op> = (0..500).map(|n| note(&format!("n{n}"), "t")).collect();
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![keeps()]);
    write(&fx, ops, session).unwrap();
    let calls = seen.calls();
    assert_eq!(calls.len(), 500);
    for (_, deadline, _) in &calls {
        assert_eq!(deadline.cpu, Some(HookLimits::default().record), "each record gets the whole record limit of CPU time");
    }
    for (_, deadline, at) in &calls {
        assert!(deadline.wall <= *at + HookLimits::default().wall);
    }
    assert_eq!(state(&fx).notes.len(), 500);
}

#[test]
fn a_nested_write_runs_its_hooks_one_level_deeper_with_the_outer_deadline() {
    let fx = open();
    let outer = script(|call, tx, session, _| {
        let reply = tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author("au")] }, session);
        let TxReply::Written(rows) = reply else { panic!("{reply:?}") };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["_version"], Value::Int(1));
        let mut record = record_of(call).unwrap();
        record.insert("author".into(), text(&test_id("au")));
        Ok(HookReply::Record(record))
    });
    let table = before(&[("notes", Operation::Create, &[0]), ("authors", Operation::Create, &[1])]);
    let (session, seen) = Scripted::boxed(table, vec![outer, keeps()]);
    let written = write(&fx, vec![note("a", "a")], session).unwrap();
    let calls = seen.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0].0.origin.depth, calls[1].0.origin.depth), (0, 1));
    assert_eq!(calls[1].0.collection, name("authors"));
    assert_eq!(calls[1].0.origin.request_id, "w");
    assert_eq!(calls[1].1, calls[0].1, "the nested hook has the deadline of the outer hook");
    assert_eq!(written.records.len(), 1);
    assert_eq!(written.records[0]["author"], text(&test_id("au")));
    // One commit holds both rows.
    let commits = fx.commits.lock().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].changes.len(), 2);
    assert_eq!(written.seq, commits[0].seq);
}

#[test]
fn a_nested_write_that_fails_is_undone_and_the_hook_can_go_on() {
    let fx = open();
    let outer = script(|call, tx, session, _| {
        // The second op is refused by the create rule: the first op of the nested write must not stay.
        let ops = vec![author("gone"), note("frozen", "frozen")];
        let reply = tx.serve(TxRequest::Write { records: true, authority: as_alice(), ops }, session);
        let TxReply::Failed(error) = reply else { panic!("{reply:?}") };
        assert_eq!(error.code, "rule_denied");
        let reply = tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author("kept")] }, session);
        assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![outer]);
    write(&fx, vec![note("a", "a")], session).unwrap();
    assert_eq!(seen.count(), 1);
    let after = state(&fx);
    assert_eq!(after.authors.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(), [text(&test_id("kept"))]);
    assert_eq!(after.notes.len(), 1);
    let commits = fx.commits.lock().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].changes.len(), 2, "the commit holds no change of the undone write");
}

#[test]
fn a_nested_user_write_runs_its_guards_and_rules_in_the_transaction() {
    let fx = open();
    let replies: Arc<Mutex<Vec<TxReply>>> = Arc::default();
    let sink = replies.clone();
    let outer = script(move |call, tx, session, _| {
        let user = tx.serve(TxRequest::Write { records: true, authority: as_alice(), ops: vec![author("u1")] }, session);
        let full = tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author("f1")] }, session);
        sink.lock().unwrap().extend([user, full]);
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let guard = script(|call, _, _, _| {
        let HookInput::Guard { values: Some(values), old: None, .. } = &call.input else { panic!("{:?}", call.input) };
        if values["id"] == text(&test_id("u1")) {
            return Err(HookError::Rejected { reason: "guarded".into(), message: "no".into(), field: None });
        }
        Ok(HookReply::Done)
    });
    let mut table = before(&[("notes", Operation::Create, &[0])]);
    table.guard.insert((name("authors"), Operation::Create), vec![1]);
    let (session, seen) = Scripted::boxed(table, vec![outer, guard]);
    write(&fx, vec![note("a", "a")], session).unwrap();
    let calls = seen.calls();
    assert_eq!(calls.len(), 2, "the guard runs for the user write only");
    assert_eq!(calls[1].0.kind, HookKind::Guard);
    let HookInput::Guard { user, .. } = &calls[1].0.input else { panic!("a guard call") };
    assert_eq!(*user, alice());
    assert_eq!(calls[1].0.origin.depth, 1);
    let replies = replies.lock().unwrap();
    let TxReply::Failed(DbError { code, reason, .. }) = &replies[0] else { panic!("{:?}", replies[0]) };
    assert_eq!((*code, reason.as_deref()), ("rejected", Some("guarded")));
    assert!(matches!(replies[1], TxReply::Written(_)));
    assert_eq!(state(&fx).authors.len(), 1);
}

#[test]
fn depth_9_fails_with_the_chain() {
    let fx = open();
    let start = state(&fx);
    let made = Arc::new(AtomicUsize::new(0));
    let writes_again = script(move |call, tx, session, _| {
        let n = made.fetch_add(1, Ordering::SeqCst);
        // The hook ignores the reply: a depth above the limit fails the transaction all the same.
        let _ =
            tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![note(&format!("d{n}"), "deep")] }, session);
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![writes_again]);
    let error = write(&fx, vec![note("a", "a")], session).unwrap_err();
    let WriteError::ServerError(detail) = &error else { panic!("{error:?}") };
    assert_eq!(detail.matches("demo/notes").count(), 9, "{detail}");
    assert_eq!((error.code(), error.to_string()), ("server_error", "the server could not do this write".into()));
    assert_eq!(seen.count(), 9);
    assert_eq!(seen.calls().iter().map(|(call, _, _)| call.origin.depth).max(), Some(8));
    assert_eq!(state(&fx), start);
}

#[test]
fn a_hook_that_returns_done_for_a_create_is_a_server_error() {
    let fx = open();
    let start = state(&fx);
    let done = script(|_, _, _, _| Ok(HookReply::Done));
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![done]);
    let error = write(&fx, vec![note("a", "a")], session).unwrap_err();
    assert_eq!(error.code(), "server_error");
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);

    fx.db.write(&alice(), vec![note("b", "b")]).unwrap();
    let start = state(&fx);
    // A delete hook can only reject: a record is a wrong answer.
    let record = script(|_, _, _, _| Ok(HookReply::Record(Row::new())));
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Delete, &[0])]), vec![record]);
    let error = write(&fx, vec![Op::Delete { collection: name("notes"), id: test_id("b").into() }], session).unwrap_err();
    assert_eq!(error.code(), "server_error");
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);
}

#[test]
fn a_panic_in_the_session_fails_only_its_batch() {
    let fx = open();
    let start = state(&fx);
    let panics = script(|_, _, _, _| panic!("the session broke"));
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![panics]);
    let error = write(&fx, vec![note("a", "a")], session).unwrap_err();
    assert_eq!((error.code(), error.to_string()), ("server_error", "the server could not do this write".into()));
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "p");
}

#[test]
fn values_of_a_hook_pass_the_validation_and_not_the_field_write_rules() {
    let fx = open();
    let cases: Vec<(&str, Script, &str)> = vec![
        ("a wrong type", sets("count", text("x")), "count"),
        ("an unknown field", sets("nope", Value::Int(1)), "nope"),
        ("a changed id", sets("id", text(&test_id("other"))), "id"),
        ("a relation to no row", sets("author", text(&test_id("nobody"))), "author"),
    ];
    assert!(!cases.is_empty());
    for (case, hook, field) in cases {
        let start = state(&fx);
        let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![hook]);
        let error = write(&fx, vec![note("a", "a")], session).unwrap_err();
        assert_eq!((error.code(), error.field()), ("invalid_row", Some(field)), "{case}: {error}");
        assert_eq!(seen.count(), 1, "{case}");
        assert_eq!(state(&fx), start, "{case}");
    }
    // The field write rule of `secret` refuses alice, but a hook is full-trust code (spec section 9.2).
    let (session, _) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![sets("secret", Value::Int(7))]);
    write(&fx, vec![note("s", "s")], session).unwrap();
    assert_eq!(stored_note(&fx, "s").unwrap()["secret"], Value::Int(7));
    // A field that alice may write.
    let (session, _) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![sets("count", Value::Int(3))]);
    write(&fx, vec![note("c", "c")], session).unwrap();
    assert_eq!(stored_note(&fx, "c").unwrap()["count"], Value::Int(3));
    // alice herself cannot write `secret`.
    let sent =
        Op::Insert { collection: name("notes"), row: row(&[("id", text(&test_id("x"))), ("title", text("x")), ("secret", Value::Int(1))]) };
    assert_eq!(fx.db.write(&alice(), vec![sent]).unwrap_err().code(), "rule_denied");
}

/// Each refused outcome of a `before` hook, for each operation, leaves the rows, the change log, the
/// sequence number and the commits as they were.
#[test]
fn every_refused_outcome_of_a_hook_leaves_the_database_as_it_was() {
    let fx = open_with(HookLimits { record: Duration::from_millis(20), ..HookLimits::default() });
    fx.db.write(&alice(), vec![note("u", "u"), note("d", "d")]).unwrap();
    let outcomes: Vec<(&str, Script, &str)> = vec![
        ("refuse with a code", rejects("no"), "rejected"),
        ("forbidden", script(|_, _, _, _| Err(HookError::Denied)), "rule_denied"),
        ("an error", script(|_, _, _, _| Err(HookError::Failed("TypeError at /app/server/index.ts:3".into()))), "server_error"),
        ("the memory limit", script(|_, _, _, _| Err(HookError::OutOfMemory)), "server_error"),
        ("a time-out", never_ends(), "hook_timeout"),
        ("the session's channel closed", script(|_, _, _, _| Err(HookError::Failed("the runtime stopped".into()))), "server_error"),
        ("a panic in the session", script(|_, _, _, _| panic!("broke")), "server_error"),
        (
            "a nested write, then a refusal",
            script(|_, tx, session, _| {
                let reply = tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author("nested")] }, session);
                assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
                Err(HookError::Rejected { reason: "late".into(), message: "no".into(), field: None })
            }),
            "rejected",
        ),
    ];
    let operations: Vec<(Operation, Op)> = vec![
        (Operation::Create, note("c", "c")),
        (Operation::Update, Op::Update { collection: name("notes"), id: test_id("u").into(), set: row(&[("title", text("v"))]) }),
        (Operation::Delete, Op::Delete { collection: name("notes"), id: test_id("d").into() }),
    ];
    let mut cases = 0;
    for (operation, op) in &operations {
        for (outcome, hook, code) in &outcomes {
            let start = state(&fx);
            let (session, seen) = Scripted::boxed(before(&[("notes", *operation, &[0])]), vec![hook.clone()]);
            let error = write(&fx, vec![note("first", "first"), op.clone()], session).unwrap_err();
            assert_eq!(error.code(), *code, "{operation:?}, {outcome}");
            // No detail of the hook reaches the client.
            assert!(!error.to_string().contains("index.ts"), "{operation:?}, {outcome}: {error}");
            assert!(!DbError::from(&error).message.contains("index.ts"));
            assert_eq!(seen.count(), 1, "{operation:?}, {outcome}");
            assert_eq!(state(&fx), start, "{operation:?}, {outcome}");
            cases += 1;
        }
    }
    assert_eq!(cases, 24);
    assert_writer_serves(&fx, "p");
}

#[test]
fn a_write_with_no_session_runs_no_hook_and_returns_the_stored_records() {
    let fx = open();
    let written = fx.db.write_keyed_with(&as_alice(), origin("n"), None, vec![note("a", "a"), author("b")], None).unwrap();
    assert_eq!(written.records.len(), 2);
    assert_eq!(written.records[0]["_version"], Value::Int(1));
    assert_eq!(written.records[0]["count"], Value::Null);
    assert_eq!(written.seq, fx.db.seq().unwrap());
}

#[test]
fn hooks_slow_is_logged_once() {
    events::start();
    let timer = Arc::new(TestTimer::default());
    let fx = open_options(Options {
        hook_limits: HookLimits { transaction: Duration::from_millis(100), ..HookLimits::default() },
        hook_timer: timer.clone(),
        ..Options::default()
    });
    // A slow hook: it uses 30 ms of CPU time on the hook timer, above one fifth of the transaction limit for hooks. No
    // real time passes, so the result does not depend on the speed of the machine.
    let mover = timer.clone();
    let slow = script(move |call, _, _, _| {
        mover.advance_writer(Duration::from_millis(30));
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::timed(before(&[("notes", Operation::Create, &[0])]), vec![slow], timer);
    fx.db.write_keyed_with(&as_alice(), origin("slow-request"), None, vec![note("a", "a"), note("b", "b")], Some(session)).unwrap();
    assert_eq!(seen.count(), 2);
    let slow_events: Vec<_> = events::with_field("request_id", "slow-request");
    let slow_events: Vec<_> = slow_events.iter().filter(|e| e.fields.get("event").is_some_and(|name| name == "hooks_slow")).collect();
    assert_eq!(slow_events.len(), 1, "{slow_events:?}");
    let event = slow_events[0];
    assert_eq!(event.level, tracing::Level::WARN);
    assert_eq!(event.fields.get("calls").map(String::as_str), Some("2"));
    assert!(event.fields.get("collections").is_some_and(|text| text.contains("demo/notes")));
    assert_eq!(event.fields.get("duration_ms").map(String::as_str), Some("60"), "the hook time is what the timer says");
}

/// The transaction limit for hooks is checked before each hook call: when the hooks of the ops before used it up,
/// the next op's hooks do not run, also when the session would answer at once (spec section 8.7).
#[test]
fn a_batch_whose_hook_time_is_used_up_calls_no_more_hooks() {
    let timer = Arc::new(TestTimer::default());
    let fx = open_options(Options {
        hook_limits: HookLimits {
            record: Duration::from_secs(7200),
            transaction: Duration::from_secs(3600),
            wall: Duration::from_secs(7200),
            ..HookLimits::default()
        },
        hook_timer: timer.clone(),
        ..Options::default()
    });
    let before_state = state(&fx);
    // The hook of op 1 uses the whole transaction limit for hooks in CPU time, as the timer says.
    let mover = timer.clone();
    let slow = script(move |call, _, _, _| {
        mover.advance_writer(Duration::from_secs(3600));
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::timed(before(&[("notes", Operation::Create, &[0])]), vec![slow], timer);
    let error = write(&fx, vec![note("a", "a"), note("b", "b")], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Transaction, op: OpKind::Write });
    assert_eq!(seen.count(), 1, "the hook of op 2 is not called");
    assert_eq!(state(&fx), before_state);
    assert_writer_serves(&fx, "next");
}

/// A fixture with a hook timer that only the test moves, and the limits `limits`.
fn open_timed(limits: HookLimits) -> (Fx, Arc<TestTimer>) {
    events::start();
    let timer = Arc::new(TestTimer::default());
    (open_options(Options { hook_limits: limits, hook_timer: timer.clone(), ..Options::default() }), timer)
}

/// Limits whose wall limit for hooks is long: a test of a CPU limit does not end by wall time.
fn cpu_limits(record: Duration, transaction: Duration) -> HookLimits {
    HookLimits { record, transaction, wall: Duration::from_secs(3600), ..HookLimits::default() }
}

/// The events named `name` of the request `request_id`.
fn limit_events(request_id: &str, name: &str) -> Vec<events::Logged> {
    events::with_field("request_id", request_id).into_iter().filter(|e| e.fields.get("event").is_some_and(|n| n == name)).collect()
}

/// The record limit counts CPU time: a hook that waits off the CPU past the record limit does not use it up, and the
/// next hook of the op gets the rest of the record limit (spec section 8.7).
#[test]
fn a_hook_that_waits_past_the_record_limit_off_the_cpu_passes() {
    let ms = Duration::from_millis;
    let (fx, timer) = open_timed(cpu_limits(ms(100), Duration::from_secs(5)));
    let table = before(&[("notes", Operation::Create, &[0, 1])]);
    let (session, seen) = Scripted::timed(table, vec![spends(&timer, ms(10), ms(150)), keeps()], timer.clone());
    write(&fx, vec![note("a", "a")], session).unwrap();
    let calls = seen.calls();
    assert_eq!(calls.len(), 2, "the second hook of the op is called");
    assert_eq!(calls[0].1.cpu, Some(ms(100)), "the first hook gets the record limit");
    assert_eq!(calls[1].1.cpu, Some(ms(90)), "the second hook gets the record limit less the CPU time of the first");
}

/// A hook whose CPU time reaches the record limit ends with `hook_timeout` and the limit `record`: the session got a
/// CPU budget equal to the record limit.
#[test]
fn a_hook_whose_cpu_time_reaches_the_record_limit_fails_with_the_record_limit() {
    let ms = Duration::from_millis;
    let (fx, timer) = open_timed(cpu_limits(ms(100), Duration::from_secs(5)));
    let start = state(&fx);
    let table = before(&[("notes", Operation::Create, &[0])]);
    let (session, seen) = Scripted::timed(table, vec![spends(&timer, ms(100), ms(100))], timer.clone());
    let error = write(&fx, vec![note("a", "a"), note("b", "b")], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Record, op: OpKind::Write });
    assert_eq!(seen.count(), 1);
    assert_eq!(seen.calls()[0].1.cpu, Some(ms(100)));
    assert_eq!(state(&fx), start);
}

/// The hooks of one op share its record limit: when the first hook reports CPU time equal to the record limit and ends
/// `Ok`, the second hook of the op is refused before its call (fail closed: a zero budget never reaches a session).
#[test]
fn a_hook_after_its_op_used_the_record_limit_is_refused_before_its_call() {
    let ms = Duration::from_millis;
    let (fx, timer) = open_timed(cpu_limits(ms(100), Duration::from_secs(5)));
    let start = state(&fx);
    let mover = timer.clone();
    let uses_all = script(move |call, _, _, _| {
        mover.advance_writer(ms(100));
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let table = before(&[("notes", Operation::Create, &[0, 1])]);
    let (session, seen) = Scripted::timed(table, vec![uses_all, keeps()], timer.clone());
    let error = write(&fx, vec![note("a", "a")], session).err();
    assert_eq!(error, Some(WriteError::HookTimeout { limit: Limit::Record, op: OpKind::Write }));
    assert_eq!(seen.count(), 1, "the second hook of the op was called");
    assert_eq!(state(&fx), start);
}

/// The transaction limit for hooks is a sum of the CPU time of the outermost calls of the batch: each op's hook gets the
/// smaller of the record limit and the rest of it.
#[test]
fn the_cpu_time_of_a_batch_passes_the_transaction_limit_for_hooks() {
    let ms = Duration::from_millis;
    let (fx, timer) = open_timed(cpu_limits(ms(100), ms(150)));
    let start = state(&fx);
    let table = before(&[("notes", Operation::Create, &[0])]);
    let (session, seen) = Scripted::timed(table, vec![spends(&timer, ms(60), ms(60))], timer.clone());
    let error = write(&fx, vec![note("a", "a"), note("b", "b"), note("c", "c")], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Transaction, op: OpKind::Write });
    let budgets: Vec<Option<Duration>> = seen.calls().iter().map(|(_, deadline, _)| deadline.cpu).collect();
    assert_eq!(budgets, vec![Some(ms(100)), Some(ms(90)), Some(ms(30))]);
    assert_eq!(state(&fx), start);
}

/// The wall limit for hooks is a sum of the wall time of the outermost calls of the batch, also when they use no CPU
/// time: a batch of hooks that wait ends with `hook_timeout` and the limit `hook_wall` (log field `limit`).
#[test]
fn the_wall_time_of_a_batch_passes_the_wall_limit_for_hooks() {
    let ms = Duration::from_millis;
    let (fx, timer) =
        open_timed(HookLimits { record: ms(100), transaction: Duration::from_secs(5), wall: ms(150), ..HookLimits::default() });
    let start = state(&fx);
    let table = before(&[("notes", Operation::Create, &[0])]);
    let (session, seen) = Scripted::timed(table, vec![spends(&timer, Duration::ZERO, ms(75))], timer.clone());
    let ops = vec![note("a", "a"), note("b", "b"), note("c", "c")];
    let error = fx.db.write_keyed_with(&as_alice(), origin("wall-sum"), None, ops, Some(session)).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::HookWall, op: OpKind::Write });
    assert_eq!((error.code(), DbError::from(&error).reason.as_deref()), ("hook_timeout", Some("hook_wall")));
    assert_eq!(seen.count(), 2, "the hook of op 3 is not called: the wall limit for hooks is used up");
    let logged = limit_events("wall-sum", "hook_timeout");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].fields.get("limit").map(String::as_str), Some("hook_wall"));
    assert_eq!(state(&fx), start);
}

/// The wall time of the hooks of a batch grows with its ops, so a large batch with hooks fails on a loaded host where a
/// small one passes (Task 12 of plan test-e2e). Each hook here waits 6 ms off the CPU, as on a host so loaded that a
/// thread waits for the OS scheduler. With the default limits, the batch of 1,000 notes that `e2e/reconnect.spec.ts`
/// wrote ends at the wall limit for hooks (5 s) after 834 calls, and the batch of 11 notes that the spec writes now
/// passes. No real time passes: the result does not depend on the speed of the machine.
#[test]
fn a_batch_of_1000_hooked_inserts_on_a_loaded_host_ends_at_the_wall_limit_and_a_batch_of_11_passes() {
    let wait = Duration::from_millis(6);
    let batch = |count: usize| -> Vec<Op> { (0..count).map(|n| note(&format!("n{n}"), "t")).collect() };
    let (fx, timer) = open_timed(HookLimits::default());
    let start = state(&fx);
    let table = || before(&[("notes", Operation::Create, &[0])]);
    let (session, seen) = Scripted::timed(table(), vec![spends(&timer, Duration::ZERO, wait)], timer.clone());
    let error = write(&fx, batch(1000), session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::HookWall, op: OpKind::Write });
    assert_eq!(seen.count(), 834, "the wall limit for hooks is used up after 834 waits of 6 ms");
    assert_eq!(state(&fx), start);
    let (session, seen) = Scripted::timed(table(), vec![spends(&timer, Duration::ZERO, wait)], timer.clone());
    write(&fx, batch(11), session).unwrap();
    assert_eq!(seen.count(), 11);
    assert_eq!(state(&fx).notes.len(), 11);
}

/// The deadline that a session gets: its CPU budget is the earliest CPU limit, and its wall end the earliest wall end.
#[test]
fn the_deadline_of_a_hook_has_the_earliest_cpu_limit_and_the_earliest_wall_end() {
    let ms = Duration::from_millis;
    let table = || before(&[("notes", Operation::Create, &[0])]);
    for (limits, cpu) in [
        (
            HookLimits { record: ms(40), transaction: Duration::from_secs(5), wall: Duration::from_secs(60), ..HookLimits::default() },
            ms(40),
        ),
        (HookLimits { record: ms(100), transaction: ms(50), wall: Duration::from_secs(60), ..HookLimits::default() }, ms(50)),
    ] {
        let fx = open_with(limits);
        let (session, seen) = Scripted::boxed(table(), vec![keeps()]);
        let before_write = std::time::Instant::now();
        write(&fx, vec![note("a", "a")], session).unwrap();
        let (_, deadline, called) = seen.calls()[0].clone();
        assert_eq!(deadline.cpu, Some(cpu), "{limits:?}");
        assert!(deadline.wall <= called + Duration::from_secs(60), "the wall end is the wall limit for hooks: {limits:?}");
        assert!(deadline.wall >= before_write + Duration::from_secs(60), "the wall end is the wall limit for hooks: {limits:?}");
    }
}

/// `hooks_slow` reads the CPU time of the hooks (spec section 8.7): hooks that wait off the CPU for longer than one
/// fifth of the transaction limit for hooks, with little CPU time, do not log it.
#[test]
fn hooks_slow_counts_cpu_time_and_not_wall_time() {
    let ms = Duration::from_millis;
    let (fx, timer) = open_timed(cpu_limits(ms(100), ms(100)));
    let table = before(&[("notes", Operation::Create, &[0])]);
    let (session, seen) = Scripted::timed(table, vec![spends(&timer, ms(5), Duration::from_secs(1))], timer.clone());
    fx.db.write_keyed_with(&as_alice(), origin("slow-wall"), None, vec![note("a", "a"), note("b", "b")], Some(session)).unwrap();
    assert_eq!(seen.count(), 2);
    let slow = limit_events("slow-wall", "hooks_slow");
    assert!(slow.is_empty(), "{slow:?}");
}

/// Only the outermost hook calls of a batch add to its CPU sum and to its wall sum: the CPU time and the wall time of
/// a nested call are in the time of the outer call already (ruling 2 of the plan of hook limits that count CPU time).
#[test]
fn a_nested_call_does_not_add_to_the_time_of_the_batch() {
    let ms = Duration::from_millis;
    let (fx, timer) =
        open_timed(HookLimits { record: Duration::from_secs(3600), transaction: ms(1000), wall: ms(45), ..HookLimits::default() });
    let made = Arc::new(AtomicUsize::new(0));
    let mover = timer.clone();
    // The outer hook uses 10 ms of CPU time and wall time, and its nested write's hook 20 ms more: the outer call reports
    // 30 ms, the nested call 20 ms.
    let outer = script(move |call, tx, session, _| {
        mover.advance_writer(ms(10));
        let id = format!("au{}", made.fetch_add(1, Ordering::SeqCst));
        let reply = tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author(&id)] }, session);
        assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let table = before(&[("notes", Operation::Create, &[0]), ("authors", Operation::Create, &[1])]);
    let (session, seen) = Scripted::timed(table, vec![outer, spends(&timer, ms(20), ms(20))], timer.clone());
    // A sum of all the calls would be 50 ms: past the wall limit of 45 ms before op 2, and 950 ms left of the CPU sum.
    write(&fx, vec![note("a", "a"), note("b", "b")], session).unwrap();
    let calls = seen.calls();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[2].0.collection, name("notes"));
    assert_eq!(calls[2].1.cpu, Some(ms(970)), "op 2 gets the transaction limit less the CPU time of the outer call of op 1");
}

/// A session that panicked reports no CPU time: its wall time counts as its CPU time (fail closed), so `hooks_slow`
/// counts it.
#[test]
fn a_session_that_panics_is_charged_its_wall_time() {
    let ms = Duration::from_millis;
    let (fx, timer) = open_timed(cpu_limits(ms(100), ms(100)));
    let mover = timer.clone();
    let panics = script(move |_, _, _, _| {
        mover.advance_wall(ms(50));
        panic!("the session broke after 50 ms of wall time")
    });
    let (session, _) = Scripted::timed(before(&[("notes", Operation::Create, &[0])]), vec![panics], timer.clone());
    let error = fx.db.write_keyed_with(&as_alice(), origin("panic-wall"), None, vec![note("a", "a")], Some(session)).unwrap_err();
    assert_eq!(error.code(), "server_error");
    let slow = limit_events("panic-wall", "hooks_slow");
    assert_eq!(slow.len(), 1, "{slow:?}");
    assert_eq!(slow[0].fields.get("duration_ms").map(String::as_str), Some("50"));
}

/// A session that ends a call at its wall end (`Timeout(Wall)`) fails the write with the wall limit for hooks, outside
/// `db.transaction`.
#[test]
fn a_wall_time_out_of_a_session_is_the_wall_limit_for_hooks() {
    let fx = open();
    let start = state(&fx);
    let ends = script(|_, _, _, _| Err(HookError::Timeout(ferrobase_data::TimeoutKind::Wall)));
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![ends]);
    let error = write(&fx, vec![note("a", "a")], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::HookWall, op: OpKind::Write });
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);
}

/// A test failure point on the writer connection: for a request that `matches`, it runs `ROLLBACK` when `roll_back`
/// (the state that SQLite leaves when SQLITE_FULL, SQLITE_IOERR, SQLITE_NOMEM, SQLITE_BUSY or SQLITE_INTERRUPT
/// ended the transaction by itself) and gives `error` as the result of the request.
fn fault(matches: fn(&TxRequest) -> bool, roll_back: bool, error: fn() -> WriteError) -> RequestFault {
    Box::new(move |conn: &rusqlite::Connection, request: &TxRequest| {
        if !matches(request) {
            return None;
        }
        if roll_back {
            conn.execute_batch("ROLLBACK").unwrap();
        }
        Some(error())
    })
}

fn finds_authors(request: &TxRequest) -> bool {
    matches!(request, TxRequest::Find { collection, .. } if *collection == name("authors"))
}

fn disk_full() -> WriteError {
    WriteError::Storage("database or disk is full".into())
}

fn not_found() -> WriteError {
    WriteError::NotFound { collection: name("authors"), id: test_id("x").into() }
}

/// A keyed write of one note whose hook reads `authors`, ignores what it gets, and keeps the record.
fn write_with_a_reading_hook(fx: &Fx, k: &str) -> Result<Written, WriteError> {
    let hook = script(|call, tx, session, _| {
        let find = TxRequest::Find {
            authority: Authority::Full,
            collection: name("authors"),
            filter: None,
            order: Vec::new(),
            limit: None,
            expand: None,
            shape: ferrobase_data::ReadShape::default(),
        };
        let _ignored = tx.serve(find, session);
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![hook]);
    let written = fx.db.write_keyed_with(&as_alice(), origin("fault"), Some(&key(k)), vec![note("a", "a")], Some(session));
    assert_eq!(seen.count(), 1);
    written
}

#[test]
fn a_hook_find_whose_storage_error_ended_the_transaction_fails_the_batch_and_leaves_nothing() {
    let fx = open_options(Options { request_fault: Some(fault(finds_authors, true, disk_full)), ..Options::default() });
    let start = state(&fx);
    let error = write_with_a_reading_hook(&fx, "fault-find-key-0001").unwrap_err();
    assert_eq!(error.code(), "storage", "{error}");
    assert_eq!(state(&fx), start, "no row, no number, no stored key, no tombstone and no commit");
    assert_writer_serves(&fx, "p");
}

#[test]
fn a_storage_error_of_a_read_is_fatal_also_when_the_transaction_lives() {
    let fx = open_options(Options { request_fault: Some(fault(finds_authors, false, disk_full)), ..Options::default() });
    let start = state(&fx);
    let error = write_with_a_reading_hook(&fx, "fault-live-key-0001").unwrap_err();
    assert_eq!(error.code(), "storage", "{error}");
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "p");
}

#[test]
fn a_request_that_ended_the_transaction_fails_the_batch_whatever_its_error() {
    let fx = open_options(Options { request_fault: Some(fault(finds_authors, true, not_found)), ..Options::default() });
    let start = state(&fx);
    let error = write_with_a_reading_hook(&fx, "fault-gone-key-0001").unwrap_err();
    assert_eq!(error.code(), "storage", "{error}");
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "p");
}

fn writes_boom(request: &TxRequest) -> bool {
    let boom = Value::Text(test_id("boom"));
    matches!(request, TxRequest::Write { ops, .. } if ops.iter().any(|op| matches!(op, Op::Insert { row, .. } if row.get("id") == Some(&boom))))
}

#[test]
fn after_a_nested_write_that_ended_the_transaction_a_later_write_of_the_hook_runs_nowhere() {
    let fx = open_options(Options { request_fault: Some(fault(writes_boom, true, disk_full)), ..Options::default() });
    let start = state(&fx);
    let later: Arc<Mutex<Vec<TxReply>>> = Arc::default();
    let slot = later.clone();
    let hook = script(move |call, tx, session, _| {
        let first = tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author("boom")] }, session);
        assert!(matches!(&first, TxReply::Failed(DbError { code: "storage", .. })), "{first:?}");
        let mut later = slot.lock().unwrap();
        later.push(tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author("after")] }, session));
        later.push(tx.serve(
            TxRequest::Get {
                authority: Authority::Full,
                collection: name("notes"),
                id: test_id("a").into(),
                fields: None,
                memory_bytes: None,
            },
            session,
        ));
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![hook]);
    let k = key("fault-nest-key-0001");
    let error = fx.db.write_keyed_with(&as_alice(), origin("fault"), Some(&k), vec![note("a", "a")], Some(session)).unwrap_err();
    assert_eq!(error.code(), "storage", "{error}");
    assert_eq!(seen.count(), 1);
    let later = later.lock().unwrap();
    assert_eq!(later.len(), 2);
    for reply in later.iter() {
        assert!(matches!(reply, TxReply::Failed(DbError { code: "storage", .. })), "a request after a fatal error is refused: {reply:?}");
    }
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "p");
}

#[test]
fn a_guard_cannot_write_and_reads_only_as_its_caller() {
    let fx = open();
    let replies: Arc<Mutex<Vec<TxReply>>> = Arc::default();
    let sink = replies.clone();
    let guard = script(move |call, tx, session, _| {
        let HookInput::Guard { user, .. } = &call.input else { panic!("a guard call") };
        let find = |authority| TxRequest::Find {
            authority,
            collection: name("notes"),
            filter: None,
            order: Vec::new(),
            limit: None,
            expand: None,
            shape: ferrobase_data::ReadShape::default(),
        };
        let mut replies = sink.lock().unwrap();
        replies.push(tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author("by-guard")] }, session));
        replies.push(tx.serve(find(Authority::Full), session));
        replies.push(tx.serve(
            TxRequest::Get {
                authority: Authority::Full,
                collection: name("notes"),
                id: test_id("x").into(),
                fields: None,
                memory_bytes: None,
            },
            session,
        ));
        replies.push(tx.serve(find(Authority::User(ferrobase_data::test_user(test_id("mallory"), "admin"))), session));
        replies.push(tx.serve(find(Authority::User(user.clone())), session));
        Ok(HookReply::Done)
    });
    let outer = script(|call, tx, session, _| {
        let reply = tx.serve(TxRequest::Write { records: true, authority: as_alice(), ops: vec![note("inner", "inner")] }, session);
        assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let mut table = before(&[("authors", Operation::Create, &[0])]);
    table.guard.insert((name("notes"), Operation::Create), vec![1]);
    let (session, seen) = Scripted::boxed(table, vec![outer, guard]);
    write(&fx, vec![author("a")], session).unwrap();
    assert_eq!(seen.count(), 2);
    let replies = replies.lock().unwrap();
    assert_eq!(replies.len(), 5);
    for reply in &replies[..4] {
        assert!(matches!(reply, TxReply::Failed(DbError { code: "unavailable_here", .. })), "{reply:?}");
    }
    assert!(matches!(replies[4], TxReply::Records(_)), "{:?}", replies[4]);
    assert_eq!(state(&fx).authors.len(), 1, "the guard's write ran nowhere");
}

/// A guard aggregates only as its caller: another authority, also full authority, is `unavailable_here` (the same arm as
/// `get` and `find`).
#[test]
fn a_guard_aggregates_only_as_its_caller() {
    let fx = open();
    let replies: Arc<Mutex<Vec<TxReply>>> = Arc::default();
    let sink = replies.clone();
    let guard = script(move |call, tx, session, _| {
        let HookInput::Guard { user, .. } = &call.input else { panic!("a guard call") };
        let aggregate = |authority| TxRequest::Aggregate {
            authority,
            collection: name("notes"),
            filter: None,
            query: AggregateQuery {
                group_by: Vec::new(),
                measures: vec![Measure { function: AggregateFn::Count, field: None, name: "n".to_string() }],
            },
        };
        let mut replies = sink.lock().unwrap();
        replies.push(tx.serve(aggregate(Authority::Full), session));
        replies.push(tx.serve(aggregate(Authority::User(ferrobase_data::test_user(test_id("mallory"), "admin"))), session));
        replies.push(tx.serve(aggregate(Authority::User(user.clone())), session));
        Ok(HookReply::Done)
    });
    let outer = script(|call, tx, session, _| {
        let reply = tx.serve(TxRequest::Write { records: true, authority: as_alice(), ops: vec![note("inner", "inner")] }, session);
        assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let mut table = before(&[("authors", Operation::Create, &[0])]);
    table.guard.insert((name("notes"), Operation::Create), vec![1]);
    let (session, _) = Scripted::boxed(table, vec![outer, guard]);
    write(&fx, vec![author("a")], session).unwrap();
    let replies = replies.lock().unwrap();
    assert_eq!(replies.len(), 3);
    for reply in &replies[..2] {
        assert!(matches!(reply, TxReply::Failed(DbError { code: "unavailable_here", .. })), "{reply:?}");
    }
    assert!(matches!(replies[2], TxReply::Groups(_)), "{:?}", replies[2]);
}

#[test]
fn a_stored_refusal_keeps_at_most_its_byte_caps_and_gives_the_same_answer_again() {
    let fx = open();
    // 1 MiB of two-byte characters, so that a cut in the middle of a character would show.
    let huge = "é".repeat(512 * 1024);
    assert_eq!(huge.len(), 1024 * 1024);
    let refuse =
        script(move |_, _, _, _| Err(HookError::Rejected { reason: huge.clone(), message: huge.clone(), field: Some(huge.clone()) }));
    let k = key("huge-refusal-key-0001");
    let send = |hook: Script| {
        let session = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![hook]).0;
        fx.db.write_keyed_with(&as_alice(), origin("huge"), Some(&k), vec![note("a", "a")], Some(session)).unwrap_err()
    };
    let first = send(refuse.clone());
    let message = first.to_string();
    assert!(!message.is_empty() && message.len() <= 8 * 1024, "{}", message.len());
    assert!(first.reason().is_some_and(|reason| !reason.is_empty() && reason.len() <= 256));
    assert!(first.field().is_some_and(|field| !field.is_empty() && field.len() <= 256));
    let again = send(refuse);
    assert!(matches!(&again, WriteError::Stored { .. }), "{again:?}");
    assert_eq!((again.to_string(), again.reason(), again.field()), (message, first.reason(), first.field()));
}

/// The wall end of a hook in a client batch stops a find of the hook that runs (G93), not only its next request: the
/// request fault moves the wall clock of the timer past the wall end after the end check of the find, and the progress
/// handler stops the find. The stop is the fatal `hook_timeout` with the limit of the hook's wall end, and the batch
/// leaves nothing.
#[test]
fn the_wall_end_of_a_hook_stops_a_find_of_the_hook_that_runs() {
    let timer = Arc::new(TestTimer::default());
    let mover = timer.clone();
    let fault: RequestFault = Box::new(move |_conn: &rusqlite::Connection, request: &TxRequest| {
        if finds_authors(request) {
            mover.advance_wall(Duration::from_secs(3601));
        }
        None
    });
    let fx = open_options(Options { hook_timer: timer, request_fault: Some(fault), ..Options::default() });
    // 500 authors: a read of them all runs many more SQLite instructions than one step of the progress handler (1,000).
    fx.db.write_as(&Authority::Full, (0..500).map(|index| author(&format!("a{index}"))).collect()).unwrap();
    let start = state(&fx);
    let found: Arc<Mutex<Option<TxReply>>> = Arc::default();
    let slot = found.clone();
    let hook = script(move |call, tx, session, _| {
        let find = TxRequest::Find {
            authority: Authority::Full,
            collection: name("authors"),
            filter: None,
            order: Vec::new(),
            limit: None,
            expand: None,
            shape: ferrobase_data::ReadShape::default(),
        };
        *slot.lock().unwrap() = Some(tx.serve(find, session));
        Ok(HookReply::Record(record_of(call).unwrap()))
    });
    let (session, seen) = Scripted::boxed(before(&[("notes", Operation::Create, &[0])]), vec![hook]);
    let error = write(&fx, vec![note("a", "a")], session).unwrap_err();
    assert_eq!(seen.count(), 1);
    let found = found.lock().unwrap().take();
    assert!(
        matches!(&found, Some(TxReply::Failed(DbError { code: "hook_timeout", reason: Some(reason), .. })) if reason == "hook_wall"),
        "the find is stopped: {found:?}"
    );
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::HookWall, op: OpKind::Write });
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "next");
}

/// The message of the event of a statement that the end of its time stopped (`dispatch_in_time`), not of a request that
/// came after the end (`past_end`).
const STATEMENT_STOPPED: &str = "a statement of server code ran past the end of its time; it is stopped and its transaction fails";

/// A note hook whose nested write deletes the author `ann` of 2,000 notes. The `before` hook of the delete moves the wall
/// clock past the wall end of hooks, after the check of the end before the op: the end comes while the delete statement
/// sets `author` to null on the 2,000 notes (many more SQLite instructions than one step of the progress handler,
/// 1,000). After the stop the note hook asks for one more write (the author `bob`), keeps the two replies, and then
/// ends with `end`. Gives the state before the write, the result of the write, and the two replies.
fn stopped_nested_write(
    request_id: &str,
    end: fn(&HookCall) -> Result<HookReply, HookError>,
) -> (Fx, State, Result<Written, WriteError>, Vec<TxReply>) {
    let (fx, timer) = open_timed(HookLimits::default());
    fx.db.write_as(&Authority::Full, vec![author("ann")]).unwrap();
    let notes = (0..2000)
        .map(|index| Op::Insert {
            collection: name("notes"),
            row: row(&[("id", text(&test_id(&format!("n{index}")))), ("title", text("t")), ("author", text(&test_id("ann")))]),
        })
        .collect();
    fx.db.write_as(&Authority::Full, notes).unwrap();
    let start = state(&fx);
    let replies: Arc<Mutex<Vec<TxReply>>> = Arc::default();
    let slot = replies.clone();
    let note_hook = script(move |call, tx, session, _| {
        let delete = TxRequest::Write {
            authority: Authority::Full,
            ops: vec![Op::Delete { collection: name("authors"), id: test_id("ann").into() }],
            records: true,
        };
        let stopped = tx.serve(delete, session);
        let later = tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![author("bob")] }, session);
        slot.lock().unwrap().extend([stopped, later]);
        end(call)
    });
    let mover = timer.clone();
    let delete_hook = script(move |_, _, _, _| {
        mover.advance_wall(Duration::from_secs(3601));
        Ok(HookReply::Done)
    });
    let table = before(&[("notes", Operation::Create, &[0]), ("authors", Operation::Delete, &[1])]);
    let (session, seen) = Scripted::boxed(table, vec![note_hook, delete_hook]);
    let result = fx.db.write_keyed_with(&as_alice(), origin(request_id), None, vec![note("x", "x")], Some(session));
    assert_eq!(seen.count(), 2, "the note hook and the delete hook");
    let replies = replies.lock().unwrap().clone();
    (fx, start, result, replies)
}

/// The worst path after a stop (G93): a nested write of a hook is stopped in its statement, which can make SQLite roll
/// back the whole transaction of the batch. After it the hook asks for one more write, and then its op writes its own
/// row. No statement after the stop may run outside a transaction and commit by itself: the later write of the hook
/// runs nothing, the op of the hook fails, and the batch leaves nothing.
#[test]
fn after_a_stopped_nested_write_nothing_of_the_batch_commits() {
    let (fx, start, result, replies) = stopped_nested_write("stopped-nested", |call| Ok(HookReply::Record(record_of(call).unwrap())));
    let logged = limit_events("stopped-nested", "hook_timeout");
    assert_eq!(logged.len(), 1, "one event for the one stop: {logged:?}");
    assert_eq!(logged[0].fields.get("message").map(String::as_str), Some(STATEMENT_STOPPED), "the delete statement is stopped");
    let timed_out = |reply: &TxReply| matches!(reply, TxReply::Failed(DbError { code: "hook_timeout", reason: Some(reason), .. }) if reason == "hook_wall");
    assert!(replies.len() == 2 && replies.iter().all(timed_out), "the nested write is stopped and the later one runs nothing: {replies:?}");
    assert_eq!(result.unwrap_err(), WriteError::HookTimeout { limit: Limit::HookWall, op: OpKind::Write });
    assert_eq!(state(&fx), start, "no note x, no author bob, and ann with her 2,000 notes as they were");
    assert_writer_serves(&fx, "next");
}

/// A hook whose call ends at the wall end of hooks after its nested write was stopped there: the engine gives
/// `HookError::Timeout(Wall)` for it. One stop is one `hook_timeout` event, not one of the stop and one of the call.
#[test]
fn a_hook_that_times_out_after_a_stopped_nested_write_logs_the_stop_once() {
    let (fx, start, result, replies) = stopped_nested_write("stopped-twice", |_| Err(HookError::Timeout(TimeoutKind::Wall)));
    let logged = limit_events("stopped-twice", "hook_timeout");
    assert_eq!(logged.len(), 1, "one event for the one stop: {logged:?}");
    assert_eq!(logged[0].fields.get("message").map(String::as_str), Some(STATEMENT_STOPPED));
    assert_eq!(replies.len(), 2);
    assert_eq!(result.unwrap_err(), WriteError::HookTimeout { limit: Limit::HookWall, op: OpKind::Write });
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "next");
}

#[test]
fn an_old_writes_table_is_refused_at_open() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let conn = ferrobase_data::connection::open(data.join("data.sqlite")).unwrap();
    conn.execute_batch(
        "CREATE TABLE _writes (
             user TEXT NOT NULL, key TEXT NOT NULL, hash BLOB NOT NULL,
             seq INTEGER, code TEXT, message TEXT, at INTEGER NOT NULL,
             PRIMARY KEY (user, key)
         ) STRICT, WITHOUT ROWID;",
    )
    .unwrap();
    drop(conn);
    let error = Database::open(&data, schema(), Options::default()).err().expect("an old _writes table is refused");
    assert!(matches!(error, OpenError::OldDataDirectory { table: "_writes", column: "reason", .. }), "{error:?}");
}
