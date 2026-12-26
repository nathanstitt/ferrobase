//! The `beforeCommit` hooks (spec sections 8.7, 9.3, 9.5 and 10.4), the origin of a commit and the mark of a
//! record change, with a scripted `HookSession` and no JS. Each test asserts the number of hook calls. A test that
//! needs time moves a `TestTimer`; no real time passes.
use crate::events;
use crate::scripted;
use crate::support;
use crate::timer;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_data::{
    Authority, CollectionName, Commit, Database, DbError, HookCall, HookDeadline, HookError, HookInput, HookKind, HookLimits, HookReply,
    HookSession, HookTable, Limit, OldRow, Op, OpKind, Operation, Options, Origin, PackageName, RecordChange, RequestFault, Row, RowId,
    Schema, SqlValue, TimeoutKind, TxReply, TxRequest, TxServer, User, Value, WriteError, WriteKey, Written, test_id,
};
use scripted::{Script, Scripted, Seen, keeps, never_ends, spends};
use timer::TestTimer;

/// `lines` belong to an entry and go with it (`cascade`); `tags` lose their entry (`setNull`). All rules are open. The
/// text `memo` of a line can hold bytes that are not UTF-8 when a test writes them on the raw connection.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "entries": {
            "fields": {
                "title": { "type": "text", "required": true },
                "total": { "type": "int", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "lines": {
            "fields": {
                "entry": { "type": "relation", "target": "entries", "required": true, "onDelete": "cascade" },
                "amount": { "type": "int", "required": true },
                "memo": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "tags": {
            "fields": {
                "entry": { "type": "relation", "target": "entries", "required": false, "onDelete": "setNull" },
                "label": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// A wait for an event that does not come within this time is a hang: the test fails. It is not a limit of the code.
const HANG_GUARD: Duration = Duration::from_secs(60);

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

fn id(short: &str) -> RowId {
    test_id(short).into()
}

fn entry(short: &str, title: &str) -> Op {
    Op::Insert { collection: name("entries"), row: row(&[("id", text(&test_id(short))), ("title", text(title))]) }
}

fn line(short: &str, entry: &str, amount: i64) -> Op {
    Op::Insert {
        collection: name("lines"),
        row: row(&[("id", text(&test_id(short))), ("entry", text(&test_id(entry))), ("amount", Value::Int(amount))]),
    }
}

fn tag(short: &str, entry: &str) -> Op {
    Op::Insert { collection: name("tags"), row: row(&[("id", text(&test_id(short))), ("entry", text(&test_id(entry)))]) }
}

fn set(collection: &str, short: &str, fields: &[(&str, Value)]) -> Op {
    Op::Update { collection: name(collection), id: id(short), set: row(fields) }
}

fn delete(collection: &str, short: &str) -> Op {
    Op::Delete { collection: name(collection), id: id(short) }
}

struct Fx {
    db: Arc<Database>,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

/// Limits for a test that is not about a limit: long, so that no test passes because a limit ended a write.
fn long_limits() -> HookLimits {
    HookLimits {
        record: Duration::from_secs(3600),
        commit: Duration::from_secs(3600),
        transaction: Duration::from_secs(4 * 3600),
        wall: Duration::from_secs(4 * 3600),
        db_transaction: Duration::from_secs(3600),
        ..HookLimits::default()
    }
}

/// Opens with `options`; its `on_commit` is replaced by the recorder of the fixture. The entry `e1` with the line
/// `l0` and the tag `t1` is there, as commit 1.
fn open_options(mut options: Options) -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    options.on_commit = Box::new(move |commit| sink.lock().unwrap().push(commit));
    options.durability = ferrobase_data::Durability::Off;
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db.write_as(&Authority::Full, vec![entry("e1", "one"), line("l0", "e1", 1), tag("t1", "e1")]).unwrap();
    Fx { db: Arc::new(db), commits, _dir: dir }
}

fn open() -> Fx {
    open_options(Options { hook_limits: long_limits(), ..Options::default() })
}

/// A fixture with a hook timer that only the test moves.
fn open_timed(limits: HookLimits) -> (Fx, Arc<TestTimer>) {
    let timer = Arc::new(TestTimer::default());
    (open_options(Options { hook_limits: limits, hook_timer: timer.clone(), ..Options::default() }), timer)
}

fn origin(request_id: &str) -> Origin {
    Origin::new(request_id.into(), Some(alice()))
}

/// A client write of alice with a session.
fn write(fx: &Fx, request_id: &str, ops: Vec<Op>, session: Box<dyn HookSession>) -> Result<Written, WriteError> {
    fx.db.write_keyed_with(&Authority::User(alice()), origin(request_id), None, ops, Some(session))
}

fn script(
    f: impl Fn(&HookCall, &mut dyn TxServer, &mut dyn HookSession, HookDeadline) -> Result<HookReply, HookError> + Send + Sync + 'static,
) -> Script {
    Arc::new(f)
}

/// A table whose `beforeCommit` hooks are `hooks` (index, collection), in this order.
fn commit_hooks(hooks: &[(usize, &str)]) -> HookTable {
    HookTable { before_commit: hooks.iter().map(|(index, collection)| (*index, name(collection))).collect(), ..HookTable::default() }
}

/// The changes that a `beforeCommit` call got.
fn changes_of(call: &HookCall) -> Vec<RecordChange> {
    match &call.input {
        HookInput::BeforeCommit { changes } => changes.clone(),
        other => panic!("expected a beforeCommit call, got {other:?}"),
    }
}

/// The calls of `seen`, as (index, collection) pairs.
fn order(seen: &Seen) -> Vec<(usize, CollectionName)> {
    seen.calls().into_iter().map(|(call, _, _)| (call.index, call.collection)).collect()
}

/// A hook that does nothing.
fn done() -> Script {
    script(|_, _, _, _| Ok(HookReply::Done))
}

/// A hook that sets the total of the entry `e1` with a full-authority write, and asserts that the write passed.
fn sets_total(total: i64) -> Script {
    script(move |_, tx, session, _| {
        let reply = tx.serve(
            TxRequest::Write {
                records: true,
                authority: Authority::Full,
                ops: vec![set("entries", "e1", &[("total", Value::Int(total))])],
            },
            session,
        );
        assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
        Ok(HookReply::Done)
    })
}

fn stored(fx: &Fx, collection: &str, short: &str) -> Option<Row> {
    fx.db.get_record(&Authority::Full, &name(collection), &id(short)).unwrap()
}

/// What the database holds, the commits that it sent and the stored write keys: a refused write leaves it as it was.
#[derive(Debug, PartialEq)]
struct State {
    entries: Vec<Row>,
    lines: Vec<Row>,
    tags: Vec<Row>,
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
        entries: all("entries"),
        lines: all("lines"),
        tags: all("tags"),
        seq: fx.db.seq().unwrap(),
        commits: fx.commits.lock().unwrap().len(),
        writes: count("_writes"),
        tombstones: count("_tombstones"),
    }
}

/// The writer serves the next command: a plain write from another thread commits.
fn assert_writer_serves(fx: &Fx, short: &str) {
    let before = fx.db.seq().unwrap();
    let (sent, result) = std::sync::mpsc::channel();
    let db = fx.db.clone();
    let op = entry(short, "plain");
    ferrobase_spawn::spawn_thread(move || {
        let _ = sent.send(db.write_as(&Authority::Full, vec![op]));
    });
    let seq = result.recv_timeout(HANG_GUARD).expect("the next write is served").unwrap();
    assert_eq!(seq, before + 1);
    assert!(stored(fx, "entries", short).is_some());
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

fn full_write(ops: Vec<Op>) -> TxRequest {
    TxRequest::Write { records: true, authority: Authority::Full, ops }
}

/// The events of the request `request_id` whose field `event` is `name`.
fn events_named(request_id: &str, name: &str) -> Vec<events::Logged> {
    events::with_field("request_id", request_id)
        .into_iter()
        .filter(|event| event.fields.get("event").is_some_and(|text| text == name))
        .collect()
}

#[test]
fn the_hook_runs_once_with_one_entry_for_each_record() {
    let fx = open();
    let l0 = stored(&fx, "lines", "l0").unwrap();
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let ops = vec![line("l1", "e1", 5), set("lines", "l1", &[("amount", Value::Int(6))]), line("l2", "e1", 7), delete("lines", "l0")];
    write(&fx, "once", ops, session).unwrap();

    let calls = seen.calls();
    assert_eq!(calls.len(), 1, "one call for the whole batch");
    let call = &calls[0].0;
    assert_eq!(call.kind, HookKind::BeforeCommit);
    assert_eq!(call.operation, None);
    assert_eq!(call.collection, name("lines"));
    assert_eq!(call.origin, origin("once"));
    let changes = changes_of(call);
    let expected = vec![
        RecordChange { operation: Operation::Create, id: id("l1"), record: stored(&fx, "lines", "l1"), old: None },
        RecordChange { operation: Operation::Create, id: id("l2"), record: stored(&fx, "lines", "l2"), old: None },
        RecordChange { operation: Operation::Delete, id: id("l0"), record: None, old: Some(l0) },
    ];
    assert_eq!(changes, expected);
    assert_eq!(changes[0].record.as_ref().unwrap()["amount"], Value::Int(6), "the record after the last change");
}

/// The capture's view of each record: the record before its first change and after its last.
#[test]
fn the_changes_of_one_record_merge_into_one_entry() {
    let fx = open();
    let l0 = stored(&fx, "lines", "l0").unwrap();
    let run = |request_id: &str, ops: Vec<Op>| {
        let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
        write(&fx, request_id, ops, session).unwrap();
        seen
    };

    // An update, then a delete: one delete with the first old record.
    let seen = run("merge-update-delete", vec![set("lines", "l0", &[("amount", Value::Int(9))]), delete("lines", "l0")]);
    assert_eq!(seen.count(), 1);
    assert_eq!(
        changes_of(&seen.calls()[0].0),
        vec![RecordChange { operation: Operation::Delete, id: id("l0"), record: None, old: Some(l0.clone()) }]
    );

    // A delete, then an insert of the same id: one update from the old record to the new one.
    let seen = run("merge-insert", vec![line("l1x", "e1", 3)]);
    assert_eq!(seen.count(), 1, "a plain insert");
    let before = stored(&fx, "lines", "l1x").unwrap();
    let seen = run("merge-delete-insert-2", vec![delete("lines", "l1x"), line("l1x", "e1", 4)]);
    assert_eq!(seen.count(), 1);
    assert_eq!(
        changes_of(&seen.calls()[0].0),
        vec![RecordChange { operation: Operation::Update, id: id("l1x"), record: stored(&fx, "lines", "l1x"), old: Some(before) }]
    );

    // An insert, then a delete: no change of the record, so the hook has nothing and is not called. The batch has no
    // net change, so it makes no commit (`a_batch_whose_changes_cancel_out_makes_no_commit`).
    let seq = fx.db.seq().unwrap();
    let seen = run("merge-insert-delete", vec![line("l9", "e1", 1), delete("lines", "l9")]);
    assert_eq!(seen.count(), 0, "a record that the transaction made and removed is not a change");
    assert_eq!(fx.db.seq().unwrap(), seq);
}

#[test]
fn a_cascaded_row_is_in_the_changes_and_fires_no_before_hook() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![line("l1", "e1", 2)]).unwrap();
    let (e1, l0, l1, t1) = (
        stored(&fx, "entries", "e1").unwrap(),
        stored(&fx, "lines", "l0").unwrap(),
        stored(&fx, "lines", "l1").unwrap(),
        stored(&fx, "tags", "t1").unwrap(),
    );
    let mut table = commit_hooks(&[(2, "lines"), (3, "tags"), (4, "entries")]);
    table.before.insert((name("lines"), Operation::Delete), vec![0]);
    table.before.insert((name("tags"), Operation::Update), vec![1]);
    table.before.insert((name("entries"), Operation::Delete), vec![5]);
    let (session, seen) = Scripted::boxed(table, vec![keeps(), keeps(), done(), done(), done(), keeps()]);
    write(&fx, "cascade", vec![delete("entries", "e1")], session).unwrap();

    let calls = seen.calls();
    let indexes: Vec<usize> = calls.iter().map(|(call, _, _)| call.index).collect();
    assert_eq!(indexes, vec![5, 2, 3, 4], "the before hook of the named row, then one beforeCommit call for each collection");
    let mut lines = changes_of(&calls[1].0);
    lines.sort_by(|a, b| a.id.cmp(&b.id));
    let mut expected = vec![
        RecordChange { operation: Operation::Delete, id: id("l0"), record: None, old: Some(l0) },
        RecordChange { operation: Operation::Delete, id: id("l1"), record: None, old: Some(l1) },
    ];
    expected.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(lines, expected, "the rows that the cascade deleted");
    let tags = changes_of(&calls[2].0);
    let mut nulled = t1.clone();
    nulled.insert("entry".into(), Value::Null);
    nulled.insert("_version".into(), Value::Int(2));
    assert_eq!(tags, vec![RecordChange { operation: Operation::Update, id: id("t1"), record: Some(nulled.clone()), old: Some(t1) }]);
    assert_eq!(stored(&fx, "tags", "t1"), Some(nulled), "the hook saw the row as it is stored");
    assert_eq!(changes_of(&calls[3].0), vec![RecordChange { operation: Operation::Delete, id: id("e1"), record: None, old: Some(e1) }]);
    let commit = fx.commits.lock().unwrap().last().cloned().unwrap();
    assert_eq!(commit.changes.len(), 4);
    assert!(commit.changes.iter().all(|change| change.by_record), "a foreign-key action of a record write counts as a record write");
}

#[test]
fn a_hook_can_write_and_the_write_is_in_the_commit() {
    let fx = open();
    let depth: Arc<Mutex<Vec<u8>>> = Arc::default();
    let slot = depth.clone();
    let before_entry = script(move |call, _, _, _| {
        slot.lock().unwrap().push(call.origin.depth);
        let HookInput::Before { record, .. } = &call.input else { panic!("a before call") };
        Ok(HookReply::Record(record.clone()))
    });
    let mut table = commit_hooks(&[(0, "lines"), (1, "entries")]);
    table.before.insert((name("entries"), Operation::Update), vec![2]);
    let (session, seen) = Scripted::boxed(table, vec![sets_total(42), done(), before_entry]);
    let seq = write(&fx, "writes", vec![line("l1", "e1", 42)], session).unwrap().seq;

    assert_eq!(order(&seen), vec![(0, name("lines")), (2, name("entries")), (1, name("entries"))]);
    assert_eq!(*depth.lock().unwrap(), vec![1], "the write of a beforeCommit hook is one level deeper, with its before hooks");
    let entries = changes_of(&seen.calls()[2].0);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].operation, Operation::Update);
    assert_eq!(entries[0].record.as_ref().unwrap()["total"], Value::Int(42));
    assert_eq!(stored(&fx, "entries", "e1").unwrap()["total"], Value::Int(42));
    let commit = fx.commits.lock().unwrap().last().cloned().unwrap();
    assert_eq!(commit.seq, seq);
    let collections: Vec<&CollectionName> = commit.changes.iter().map(|change| &change.collection).collect();
    assert_eq!(collections, vec![&name("lines"), &name("entries")], "one commit with the hook's write");
}

/// The stamp runs after the hooks: a row that a hook deletes gets its tombstone with the commit's number, and a row
/// that it changes gets that number in `_seq`.
#[test]
fn the_writes_of_a_hook_are_stamped_with_the_commit() {
    let fx = open();
    let hook = script(|_, tx, session, _| {
        let reply = tx.serve(full_write(vec![delete("tags", "t1"), set("entries", "e1", &[("total", Value::Int(2))])]), session);
        assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
        Ok(HookReply::Done)
    });
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![hook]);
    let seq = write(&fx, "stamped", vec![line("l1", "e1", 2)], session).unwrap().seq;
    assert_eq!(seen.count(), 1);
    let t1 = test_id("t1");
    let e1 = test_id("e1");
    let (tombstone, entry_seq) = fx
        .db
        .with_writer(move |conn| {
            let tombstone: i64 = conn.query_row("SELECT seq FROM _tombstones WHERE id = ?1", [t1.as_str()], |r| r.get(0)).unwrap();
            let entry_seq: i64 = conn.query_row("SELECT _seq FROM demo_entries WHERE id = ?1", [e1.as_str()], |r| r.get(0)).unwrap();
            (tombstone, entry_seq)
        })
        .unwrap();
    assert_eq!((tombstone, entry_seq), (i64::try_from(seq).unwrap(), i64::try_from(seq).unwrap()));
}

/// What a `beforeCommit` hook does after its own write: each outcome fails the write.
fn outcomes() -> Vec<(&'static str, Script, &'static str)> {
    let after_write = |then: fn() -> Result<HookReply, HookError>| {
        script(move |_, tx, session, _| {
            let reply = tx.serve(full_write(vec![set("entries", "e1", &[("total", Value::Int(7))])]), session);
            assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
            then()
        })
    };
    vec![
        (
            "reject",
            after_write(|| Err(HookError::Rejected { reason: "unbalanced".into(), message: "no".into(), field: Some("amount".into()) })),
            "rejected",
        ),
        ("forbidden", after_write(|| Err(HookError::Denied)), "rule_denied"),
        ("error", after_write(|| Err(HookError::Failed("TypeError at server/index.ts:3".into()))), "server_error"),
        ("memory", after_write(|| Err(HookError::OutOfMemory)), "server_error"),
        ("time-out", after_write(|| Err(HookError::Timeout(TimeoutKind::Cpu))), "hook_timeout"),
        ("session gone", after_write(|| Err(HookError::Failed("the runtime's channel is closed".into()))), "server_error"),
        ("panic", after_write(|| panic!("a session defect")), "server_error"),
        ("a record", after_write(|| Ok(HookReply::Record(Row::new()))), "server_error"),
    ]
}

#[test]
fn a_reject_rolls_the_whole_transaction_back() {
    let fx = open();
    let cases = outcomes();
    assert_eq!(cases.len(), 8);
    for (case, hook, code) in cases {
        let start = state(&fx);
        let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![hook]);
        let error = write(&fx, &format!("batch-{case}"), vec![line("l1", "e1", 1), delete("lines", "l0")], session).unwrap_err();
        assert_eq!(error.code(), code, "{case}: {error}");
        assert_eq!(seen.count(), 1, "{case}");
        assert_eq!(state(&fx), start, "{case}: no row, no number, no key, no tombstone and no commit");
    }
    assert_writer_serves(&fx, "after-batch");
}

#[test]
fn a_refusal_at_the_commit_of_an_explicit_transaction_rolls_it_back() {
    let fx = open();
    let cases = outcomes();
    assert_eq!(cases.len(), 8);
    for (case, hook, code) in cases {
        let start = state(&fx);
        let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![hook]);
        let tx = crate::scripted::full_transaction(&fx.db, origin(&format!("tx-{case}")), session).unwrap();
        assert!(matches!(tx.request(full_write(vec![line("l1", "e1", 1), delete("lines", "l0")])), TxReply::Written(_)));
        let error = failed(tx.request(TxRequest::Commit { key: None }));
        assert_eq!(error.code, code, "{case}: {error:?}");
        assert_eq!(seen.count(), 1, "{case}");
        assert_eq!(state(&fx), start, "{case}");
        let after = failed(tx.request(TxRequest::Commit { key: None }));
        assert_eq!(after.code, "transaction_closed", "{case}");
        assert_eq!(after.reason.as_deref(), Some(code), "{case}");
    }
    assert_writer_serves(&fx, "after-tx");
}

/// A refusal is a decision about the payload: it is stored with the key and given again with no hook. A time-out
/// is not: the same key runs again.
#[test]
fn a_keyed_refusal_of_a_before_commit_hook_is_stored_and_a_time_out_is_not() {
    let fx = open();
    let rejects =
        script(|_, _, _, _| Err(HookError::Rejected { reason: "unbalanced".into(), message: "no".into(), field: Some("amount".into()) }));
    let send = |k: &str, hook: Script| {
        let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![hook]);
        let key = WriteKey::parse(k).unwrap();
        let result =
            fx.db.write_keyed_with(&Authority::User(alice()), origin("keyed"), Some(&key), vec![line("l1", "e1", 1)], Some(session));
        (result, seen.count())
    };
    let (first, calls) = send("refused-key-00001", rejects.clone());
    let first = first.unwrap_err();
    assert_eq!((first.code(), first.reason(), first.field(), calls), ("rejected", Some("unbalanced"), Some("amount"), 1));
    let (again, calls) = send("refused-key-00001", rejects);
    let again = again.unwrap_err();
    assert_eq!((again.code(), again.reason(), again.field(), calls), ("rejected", Some("unbalanced"), Some("amount"), 0));
    assert_eq!(again.to_string(), first.to_string());

    let (timed_out, calls) = send("timeout-key-00001", never_ends());
    assert_eq!((timed_out.unwrap_err().code(), calls), ("hook_timeout", 1));
    let (retry, calls) = send("timeout-key-00001", done());
    assert_eq!(calls, 1, "a time-out is not stored: the retry runs");
    assert_eq!(retry.unwrap().seq, fx.db.seq().unwrap());
}

#[test]
fn hooks_run_in_registration_order_and_a_hook_with_no_changes_does_not_run() {
    let fx = open();
    let table = commit_hooks(&[(0, "lines"), (1, "tags"), (2, "entries"), (3, "lines")]);
    let (session, seen) = Scripted::boxed(table, vec![done(), done(), done(), done()]);
    write(&fx, "order", vec![entry("e2", "two"), line("l1", "e2", 1)], session).unwrap();
    assert_eq!(order(&seen), vec![(0, name("lines")), (2, name("entries")), (3, name("lines"))]);

    // A batch with no op and a session: no change, no hook.
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let seq = fx.db.seq().unwrap();
    assert_eq!(write(&fx, "empty", Vec::new(), session).unwrap().seq, seq);
    assert_eq!(seen.count(), 0);
}

#[test]
fn a_change_for_a_hook_that_has_not_had_its_turn_reaches_it() {
    let fx = open();
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines"), (1, "entries")]), vec![sets_total(5), done()]);
    write(&fx, "in-order", vec![line("l1", "e1", 5)], session).unwrap();
    assert_eq!(order(&seen), vec![(0, name("lines")), (1, name("entries"))]);
    let entries = changes_of(&seen.calls()[1].0);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].record.as_ref().unwrap()["total"], Value::Int(5));
}

#[test]
fn a_late_change_fails_and_names_both_hooks() {
    let fx = open();
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "entries"), (1, "lines")]), vec![done(), sets_total(5)]);
    let error = write(&fx, "late-ran", vec![entry("e2", "two"), line("l1", "e1", 5)], session).unwrap_err();
    assert_eq!(seen.count(), 2, "each hook runs one time");
    let WriteError::ServerError(detail) = &error else { panic!("expected a server error, got {error:?}") };
    assert!(detail.contains("register the hook of demo/entries after the hook of demo/lines"), "{detail}");
    assert_eq!(error.to_string(), "the server could not do this write", "the client gets no detail");
    assert!(!DbError::from(&error).message.contains("register"));
    let logged = events_named("late-ran", "before_commit_late_change");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].level, tracing::Level::ERROR);
    assert!(
        logged[0].fields["detail"].contains("register the hook of demo/entries after the hook of demo/lines"),
        "the detail is in the log"
    );
    assert_eq!(logged[0].fields.get("hook").map(String::as_str), Some("demo/entries"));
    assert_eq!(logged[0].fields.get("by").map(String::as_str), Some("demo/lines"));
    assert_eq!(state(&fx), start);

    // The hook of `entries` had its turn with no change, so it did not run; the change after it is still late.
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "entries"), (1, "lines")]), vec![done(), sets_total(5)]);
    let error = write(&fx, "late-idle", vec![line("l1", "e1", 5)], session).unwrap_err();
    assert_eq!(seen.count(), 1);
    let WriteError::ServerError(detail) = &error else { panic!("expected a server error, got {error:?}") };
    assert!(detail.contains("register the hook of demo/entries after the hook of demo/lines"), "{detail}");
    assert_eq!(state(&fx), start);
}

/// A hook that adds the line `l9` of `e1`.
fn adds_line() -> Script {
    script(|_, tx, session, _| {
        assert!(matches!(tx.serve(full_write(vec![line("l9", "e1", 9)]), session), TxReply::Written(_)));
        Ok(HookReply::Done)
    })
}

/// A hook's writes to its own collection during its own run are not late, and no hook runs a second time to see them.
#[test]
fn a_hook_s_writes_to_its_own_collection_are_not_late_and_no_hook_runs_twice() {
    let fx = open();
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![adds_line()]);
    write(&fx, "own", vec![line("l1", "e1", 1)], session).unwrap();
    assert_eq!(seen.count(), 1);
    assert!(stored(&fx, "lines", "l9").is_some());
    let commit = fx.commits.lock().unwrap().last().cloned().unwrap();
    assert_eq!(commit.changes.len(), 2, "the line of the batch and the line of the hook");

    // The first hook of `lines` writes `lines`, and the second hook sees its write; a hook of another collection
    // after them finds no late change.
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines"), (1, "lines"), (2, "entries")]), vec![adds_line(), done(), done()]);
    fx.db.write_as(&Authority::Full, vec![delete("lines", "l9")]).unwrap();
    write(&fx, "own-first", vec![entry("e2", "two"), line("l2", "e2", 1)], session).unwrap();
    assert_eq!(order(&seen), vec![(0, name("lines")), (1, name("lines")), (2, name("entries"))]);
    let lines = changes_of(&seen.calls()[1].0);
    assert_eq!(lines.len(), 2, "the second hook of lines sees the write of the first");
}

/// Two hooks of one collection: when the second writes that collection after the first had its turn, the first
/// misses the change. That is a late change, the same error as when a hook of another collection makes it.
#[test]
fn a_write_of_the_second_hook_of_one_collection_to_that_collection_is_a_late_change() {
    let fx = open();
    let start = state(&fx);
    // The same write by a hook of another collection, for the comparison.
    let (session, other) = Scripted::boxed(commit_hooks(&[(0, "lines"), (1, "entries")]), vec![done(), adds_line()]);
    let by_other = write(&fx, "late-other", vec![entry("e2", "two"), line("l1", "e1", 1)], session).unwrap_err();
    assert_eq!(other.count(), 2);
    assert_eq!(state(&fx), start);

    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines"), (1, "lines")]), vec![done(), adds_line()]);
    let error = write(&fx, "late-same", vec![line("l1", "e1", 1)], session).unwrap_err();
    assert_eq!(seen.count(), 2, "each hook runs one time");
    assert_eq!(order(&seen), vec![(0, name("lines")), (1, name("lines"))]);
    let (WriteError::ServerError(detail), WriteError::ServerError(_)) = (&error, &by_other) else {
        panic!("expected two server errors, got {error:?} and {by_other:?}")
    };
    assert_eq!(error.code(), by_other.code());
    assert_eq!(error.to_string(), by_other.to_string(), "the client gets the same fixed message");
    assert!(detail.contains("register the hook of demo/lines after the hook of demo/lines"), "{detail}");
    let logged = events_named("late-same", "before_commit_late_change");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].level, tracing::Level::ERROR);
    assert_eq!(logged[0].fields.get("hook").map(String::as_str), Some("demo/lines"));
    assert_eq!(logged[0].fields.get("by").map(String::as_str), Some("demo/lines"));
    assert_eq!(state(&fx), start, "the transaction rolled back");
    assert_writer_serves(&fx, "after-same");
}

#[test]
fn the_commit_limit_ends_a_hook_that_never_ends() {
    let fx = open_options(Options {
        hook_limits: HookLimits { db_transaction: Duration::from_secs(3600), ..HookLimits::default() },
        ..Options::default()
    });
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![never_ends()]);
    let error = write(&fx, "commit-limit", vec![line("l1", "e1", 1)], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Commit, op: OpKind::Write });
    assert_eq!(seen.count(), 1);
    let logged = events_named("commit-limit", "hook_timeout");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].fields.get("limit").map(String::as_str), Some("commit"));
    assert_eq!(logged[0].fields.get("kind").map(String::as_str), Some("before_commit"));
    assert_eq!(state(&fx), start);

    // The before hook of a write that a beforeCommit hook makes has the commit limit too.
    let mut table = commit_hooks(&[(0, "lines")]);
    table.before.insert((name("entries"), Operation::Update), vec![1]);
    let (session, seen) = Scripted::boxed(table, vec![sets_total_and_pass_the_error(), never_ends()]);
    let error = write(&fx, "commit-limit-nested", vec![line("l1", "e1", 1)], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Commit, op: OpKind::Write });
    assert_eq!(seen.count(), 2);
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "after-limit");
}

/// A hook that sets the total of `e1` and gives back the error of that write.
fn sets_total_and_pass_the_error() -> Script {
    script(|_, tx, session, _| match tx.serve(full_write(vec![set("entries", "e1", &[("total", Value::Int(1))])]), session) {
        TxReply::Failed(error) => Err(HookError::Failed(error.code.into())),
        _ => Ok(HookReply::Done),
    })
}

/// A hook that uses `by` of CPU time (and of wall time) on the timer and ends.
fn takes(timer: &Arc<TestTimer>, by: Duration) -> Script {
    let timer = timer.clone();
    script(move |_, _, _, _| {
        timer.advance_writer(by);
        Ok(HookReply::Done)
    })
}

#[test]
fn the_hooks_of_one_collection_share_the_commit_limit_and_each_collection_has_its_own() {
    let limits = HookLimits { commit: Duration::from_millis(100), ..long_limits() };
    let (fx, timer) = open_timed(limits);
    let start = state(&fx);
    let (session, seen) = Scripted::timed(
        commit_hooks(&[(0, "lines"), (1, "lines")]),
        vec![takes(&timer, Duration::from_millis(100)), done()],
        timer.clone(),
    );
    let error = write(&fx, "shared", vec![line("l1", "e1", 1)], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Commit, op: OpKind::Write });
    assert_eq!(seen.count(), 1, "the second hook of the collection is not called: the limit is used up");
    assert_eq!(state(&fx), start);

    let table = commit_hooks(&[(0, "lines"), (1, "entries")]);
    let (session, seen) =
        Scripted::timed(table, vec![takes(&timer, Duration::from_millis(90)), takes(&timer, Duration::from_millis(90))], timer.clone());
    write(&fx, "each", vec![entry("e2", "two"), line("l1", "e2", 1)], session).unwrap();
    assert_eq!(seen.count(), 2);
}

/// The commit limit counts CPU time: a `beforeCommit` hook that waits off the CPU past the commit limit does not use it
/// up, and the next hook of the collection gets the rest of the commit limit.
#[test]
fn the_commit_limit_counts_cpu_time() {
    let ms = Duration::from_millis;
    let (fx, timer) = open_timed(HookLimits { commit: ms(100), ..long_limits() });
    let table = commit_hooks(&[(0, "lines"), (1, "lines")]);
    let (session, seen) = Scripted::timed(table, vec![spends(&timer, ms(10), ms(150)), done()], timer.clone());
    write(&fx, "commit-cpu", vec![line("l1", "e1", 1)], session).unwrap();
    let budgets: Vec<Option<Duration>> = seen.calls().iter().map(|(_, deadline, _)| deadline.cpu).collect();
    assert_eq!(budgets, vec![Some(ms(100)), Some(ms(90))], "the second hook gets the commit limit less the CPU time of the first");
}

#[test]
fn the_time_of_before_commit_hooks_counts_in_the_transaction_limit_for_hooks() {
    let limits = HookLimits { transaction: Duration::from_millis(150), ..long_limits() };
    let (fx, timer) = open_timed(limits);
    let start = state(&fx);
    let mut table = commit_hooks(&[(1, "lines")]);
    table.before.insert((name("lines"), Operation::Create), vec![0]);
    let slow_before = {
        let timer = timer.clone();
        script(move |call, _, _, _| {
            timer.advance_writer(Duration::from_millis(150));
            let HookInput::Before { record, .. } = &call.input else { panic!("a before call") };
            Ok(HookReply::Record(record.clone()))
        })
    };
    let (session, seen) = Scripted::timed(table, vec![slow_before, done()], timer.clone());
    let error = write(&fx, "used-up", vec![line("l1", "e1", 1)], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Transaction, op: OpKind::Write });
    assert_eq!(seen.count(), 1, "the beforeCommit hook is not called: the transaction limit for hooks is used up");
    assert_eq!(state(&fx), start);

    // The other way: the beforeCommit hooks of two collections use up the limit together.
    let table = commit_hooks(&[(0, "lines"), (1, "entries")]);
    let (session, seen) = Scripted::timed(table, vec![takes(&timer, Duration::from_millis(150)), done()], timer.clone());
    let error = write(&fx, "used-up-2", vec![entry("e2", "two"), line("l1", "e2", 1)], session).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Transaction, op: OpKind::Write });
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);
}

#[test]
fn hooks_slow_is_logged_after_the_before_commit_hooks_and_counts_their_time() {
    let limits = HookLimits { commit: Duration::from_secs(2), ..HookLimits::default() };
    let (fx, timer) = open_timed(limits);
    let (session, seen) = Scripted::timed(commit_hooks(&[(0, "lines")]), vec![takes(&timer, Duration::from_millis(1100))], timer.clone());
    write(&fx, "slow-commit", vec![line("l1", "e1", 1)], session).unwrap();
    assert_eq!(seen.count(), 1);
    let logged = events_named("slow-commit", "hooks_slow");
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(logged[0].level, tracing::Level::WARN);
    assert_eq!(logged[0].fields.get("duration_ms").map(String::as_str), Some("1100"));
    assert_eq!(logged[0].fields.get("calls").map(String::as_str), Some("1"));
    assert_eq!(logged[0].fields.get("collections").map(String::as_str), Some("demo/lines"));
}

#[test]
fn a_before_commit_hook_runs_one_time_at_the_commit_of_an_explicit_transaction() {
    let fx = open();
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![sets_total(3)]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx-commit"), session).unwrap();
    assert!(matches!(tx.request(full_write(vec![line("l1", "e1", 1)])), TxReply::Written(_)));
    assert!(matches!(tx.request(full_write(vec![line("l2", "e1", 2)])), TxReply::Written(_)));
    assert_eq!(seen.count(), 0, "not before the commit");
    let seq = committed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(seen.count(), 1);
    assert_eq!(changes_of(&seen.calls()[0].0).len(), 2, "the changes of all requests");
    let commit = fx.commits.lock().unwrap().last().cloned().unwrap();
    assert_eq!(commit.seq, seq);
    assert_eq!(commit.changes.len(), 3, "two lines and the hook's entry");
    assert_eq!(commit.origin, origin("tx-commit"));
}

#[test]
fn the_end_of_db_transaction_limits_a_before_commit_hook() {
    let limits = HookLimits {
        record: Duration::from_secs(7200),
        commit: Duration::from_secs(7200),
        transaction: Duration::from_secs(7200),
        wall: Duration::from_secs(7200),
        db_transaction: Duration::from_secs(3600),
        ..HookLimits::default()
    };
    let (fx, timer) = open_timed(limits);
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![never_ends()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx-cap"), session).unwrap();
    assert!(matches!(tx.request(full_write(vec![line("l1", "e1", 1)])), TxReply::Written(_)));
    timer.advance(Duration::from_secs(59 * 60));
    let error = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((error.code, error.reason.as_deref()), ("hook_timeout", Some("db_transaction_wall")));
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);
}

#[test]
fn a_transaction_with_no_record_change_runs_no_before_commit_hook() {
    let fx = open();
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx-read"), session).unwrap();
    let find = TxRequest::Find {
        authority: Authority::Full,
        collection: name("lines"),
        filter: None,
        order: Vec::new(),
        limit: None,
        expand: None,
        shape: ferrobase_data::ReadShape::default(),
    };
    assert!(matches!(tx.request(find), TxReply::Records(_)));
    assert_eq!(committed(tx.request(TxRequest::Commit { key: None })), start.seq);
    assert_eq!(seen.count(), 0);
    assert_eq!(state(&fx), start);

    // A record that the transaction made and removed is not a change of it: the hook is not called.
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx-cancel"), session).unwrap();
    assert!(matches!(tx.request(full_write(vec![line("l9", "e1", 1)])), TxReply::Written(_)));
    assert!(matches!(tx.request(full_write(vec![delete("lines", "l9")])), TxReply::Written(_)));
    committed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(seen.count(), 0);
    assert!(stored(&fx, "lines", "l9").is_none());
}

/// A transaction whose changes cancel out has no change, as an empty one (spec section 10.4): no new number, no stamp,
/// no tombstone, no `Commit` for the subscribers, and no `beforeCommit` hook runs. The two forms: a record made and
/// removed, and a record changed back to its stored values (only `_version` and `_seq` would differ).
#[test]
fn a_transaction_whose_changes_cancel_out_makes_no_commit() {
    let fx = open();
    let start = state(&fx);
    let cases: [(&str, Vec<Op>, Vec<Op>); 2] = [
        ("tx-made-gone", vec![line("l9", "e1", 1)], vec![delete("lines", "l9")]),
        ("tx-back", vec![set("lines", "l0", &[("amount", Value::Int(7))])], vec![set("lines", "l0", &[("amount", Value::Int(1))])]),
    ];
    for (case, first, second) in cases {
        let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
        let tx = crate::scripted::full_transaction(&fx.db, origin(case), session).unwrap();
        assert!(matches!(tx.request(full_write(first)), TxReply::Written(_)), "{case}");
        assert!(matches!(tx.request(full_write(second)), TxReply::Written(_)), "{case}");
        assert_eq!(committed(tx.request(TxRequest::Commit { key: None })), start.seq, "{case}: the current number");
        assert_eq!(seen.count(), 0, "{case}: no beforeCommit hook runs");
        assert_eq!(state(&fx), start, "{case}: no commit, no stamp, no tombstone");
    }
    assert_writer_serves(&fx, "after-tx");
}

/// What a caller of `db.transaction` gets when the transaction has no net change (spec section 10.4): each write
/// answers the record as the open transaction holds it; at the commit the transaction rolls back, so the stored record
/// keeps its `_version`. The last record answered for the row has the stored field values; only `_version` differs.
#[test]
fn the_records_of_a_transaction_with_no_net_change_are_those_of_the_open_transaction() {
    let fx = open();
    let start = state(&fx);
    let stored_l0 = stored(&fx, "lines", "l0").unwrap();
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx-records"), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap();
    let version = |record: &Row| record["_version"].clone();
    let TxReply::Written(first) = tx.request(full_write(vec![set("lines", "l0", &[("amount", Value::Int(7))])])) else {
        panic!("the first update is written")
    };
    let TxReply::Written(last) = tx.request(full_write(vec![set("lines", "l0", &[("amount", Value::Int(1))])])) else {
        panic!("the second update is written")
    };
    assert_eq!((first[0]["amount"].clone(), version(&first[0])), (Value::Int(7), Value::Int(2)), "the open transaction's record");
    assert_eq!(version(&last[0]), Value::Int(3));
    assert_eq!(committed(tx.request(TxRequest::Commit { key: None })), start.seq);
    let after = stored(&fx, "lines", "l0").unwrap();
    assert_eq!(after, stored_l0, "the stored record is as before, with its _version");
    let without_version =
        |record: &Row| record.iter().filter(|(k, _)| *k != "_version").map(|(k, v)| (k.clone(), v.clone())).collect::<Row>();
    assert_eq!(without_version(&last[0]), without_version(&after), "the last answer has the stored field values");
    assert_eq!(state(&fx), start);
}

/// The caller's last record of a row can show a value that is never stored: a `beforeCommit` hook sets the row back
/// to its start values, so the commit has no net change, and the caller's record still shows its own value.
#[test]
fn a_hook_that_sets_a_row_back_leaves_the_caller_a_record_that_is_never_stored() {
    let fx = open();
    let start = state(&fx);
    let stored_l0 = stored(&fx, "lines", "l0").unwrap();
    let back = script(|_, tx, session, _| {
        let reply = tx.serve(full_write(vec![set("lines", "l0", &[("amount", Value::Int(1))])]), session);
        assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
        Ok(HookReply::Done)
    });
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![back]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx-set-back"), session).unwrap();
    let TxReply::Written(last) = tx.request(full_write(vec![set("lines", "l0", &[("amount", Value::Int(7))])])) else {
        panic!("the update is written")
    };
    assert_eq!(last[0]["amount"], Value::Int(7), "the caller's last record of l0");
    assert_eq!(committed(tx.request(TxRequest::Commit { key: None })), start.seq, "no net change after the hook: no commit");
    assert_eq!(seen.count(), 1);
    assert_eq!(stored(&fx, "lines", "l0").unwrap(), stored_l0, "amount 7 was never stored");
    assert_eq!(state(&fx), start);
}

/// A batch whose changes cancel out makes no commit either. It answers the current number, its write key holds that
/// answer (`write_keys.rs` pins the resend), and its records are the stored records as they are (with their stored
/// `_version`).
#[test]
fn a_batch_whose_changes_cancel_out_makes_no_commit() {
    let fx = open();
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let written = write(&fx, "batch-gone", vec![line("l9", "e1", 1), delete("lines", "l9")], session).unwrap();
    assert_eq!(written.seq, start.seq);
    assert_eq!(written.records, Vec::<Row>::new(), "the made record is gone");
    assert_eq!(seen.count(), 0, "no beforeCommit hook runs");
    assert_eq!(state(&fx), start);

    let key = WriteKey::parse("0123456789abcdef").unwrap();
    let back = vec![set("lines", "l0", &[("amount", Value::Int(7))]), set("lines", "l0", &[("amount", Value::Int(1))])];
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let written = fx.db.write_keyed_with(&Authority::User(alice()), origin("batch-back"), Some(&key), back, Some(session)).unwrap();
    assert_eq!(written.seq, start.seq);
    let l0 = stored(&fx, "lines", "l0").unwrap();
    assert_eq!(written.records, vec![l0.clone(), l0], "the stored record, for each update");
    assert_eq!(seen.count(), 0);
    assert_eq!(state(&fx), State { writes: start.writes + 1, ..start }, "only the write key is stored");
    let start = state(&fx);

    // One update to the stored value is no change too.
    let same = fx.db.write_as(&Authority::Full, vec![set("entries", "e1", &[("title", text("one"))])]).unwrap();
    assert_eq!(same, start.seq);
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "after-batch");
}

/// A `beforeCommit` hook whose write cancels the changes of the batch: the hook runs one time, and then the
/// transaction has no change, so it makes no commit.
#[test]
fn a_before_commit_hook_that_cancels_the_changes_leaves_no_commit() {
    let fx = open();
    let start = state(&fx);
    let removes = script(|_, tx, session, _| {
        assert!(matches!(tx.serve(full_write(vec![delete("lines", "l9")]), session), TxReply::Written(_)));
        Ok(HookReply::Done)
    });
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![removes]);
    let written = write(&fx, "hook-cancels", vec![line("l9", "e1", 1)], session).unwrap();
    assert_eq!(seen.count(), 1);
    assert_eq!(written.seq, start.seq);
    assert_eq!(state(&fx), start);
}

/// A raw statement that leaves each row as it was makes no commit.
#[test]
fn a_raw_statement_that_leaves_each_row_as_it_was_makes_no_commit() {
    let fx = open();
    let start = state(&fx);
    fx.db.sql(origin("raw-same"), "UPDATE demo_lines SET amount = amount", &[]).unwrap();
    assert_eq!(state(&fx), start);
}

#[test]
fn a_commit_carries_its_origin() {
    let fx = open();
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    write(&fx, "origin-1", vec![line("l1", "e1", 1)], session).unwrap();
    assert_eq!(seen.count(), 1);
    fx.db.write(&alice(), vec![line("l2", "e1", 1)]).unwrap();
    let commits = fx.commits.lock().unwrap().clone();
    assert_eq!(commits.len(), 3);
    assert_eq!(commits[1].origin, origin("origin-1"));
    assert_eq!(commits[2].origin, Origin::new(String::new(), Some(alice())));
    assert_eq!(commits[0].origin, Origin::new(String::new(), None));
    assert!(commits.iter().flat_map(|commit| &commit.changes).all(|change| change.by_record));
}

/// A storage error inside a `beforeCommit` hook fails the write, also when the hook ignores it: nothing is stamped,
/// stored or published.
#[test]
fn a_storage_error_in_a_before_commit_hook_is_fatal() {
    let fault: RequestFault = Box::new(|conn: &rusqlite::Connection, request: &TxRequest| {
        if !matches!(request, TxRequest::Find { collection, .. } if *collection == name("tags")) {
            return None;
        }
        conn.execute_batch("ROLLBACK").unwrap();
        Some(WriteError::Storage("database or disk is full".into()))
    });
    let fx = open_options(Options { hook_limits: long_limits(), request_fault: Some(fault), ..Options::default() });
    let reads_tags = || {
        script(|_, tx, session, _| {
            let find = TxRequest::Find {
                authority: Authority::Full,
                collection: name("tags"),
                filter: None,
                order: Vec::new(),
                limit: None,
                expand: None,
                shape: ferrobase_data::ReadShape::default(),
            };
            let _ignored = tx.serve(find, session);
            Ok(HookReply::Done)
        })
    };
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![reads_tags()]);
    let error = write(&fx, "fault-batch", vec![line("l1", "e1", 1)], session).unwrap_err();
    assert_eq!((error.code(), seen.count()), ("storage", 1), "{error}");
    assert_eq!(state(&fx), start);

    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![reads_tags()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("fault-tx"), session).unwrap();
    assert!(matches!(tx.request(full_write(vec![line("l1", "e1", 1)])), TxReply::Written(_)));
    let error = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((error.code, seen.count()), ("storage", 1));
    assert_eq!(state(&fx), start);
    assert_writer_serves(&fx, "after-fault");
}

/// The statements that the writer connection runs, recorded by the trace callback of one test.
static STATEMENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn record_statement(event: rusqlite::trace::TraceEvent<'_>) {
    if let rusqlite::trace::TraceEvent::Stmt(_, sql) = event {
        STATEMENTS.lock().unwrap().push(sql.to_string());
    }
}

/// The walk of the `beforeCommit` hooks runs no statement of its own: with no session, with no hook, with a hook
/// whose collection has no change, and with a hook that makes no database request, a batch runs the same statements.
#[test]
fn a_batch_with_no_before_commit_hook_runs_the_same_statements_as_before() {
    let fx = open();
    // The first batch of a writer trims; this one is not traced.
    fx.db.write_as(&Authority::Full, vec![entry("warm", "w")]).unwrap();
    fx.db.with_writer(|conn| conn.trace_v2(rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT, Some(record_statement))).unwrap();
    let run = |short: &str, session: Option<(Box<dyn HookSession>, Seen)>| {
        STATEMENTS.lock().unwrap().clear();
        let (session, seen) = session.unzip();
        fx.db.write_keyed_with(&Authority::User(alice()), origin(short), None, vec![line(short, "e1", 1)], session).unwrap();
        (std::mem::take(&mut *STATEMENTS.lock().unwrap()), seen.map(|seen| seen.count()))
    };
    let (plain, _) = run("s1", None);
    assert!(!plain.is_empty(), "the trace records the statements of a batch");
    let (empty, calls) = run("s2", Some(Scripted::boxed(HookTable::default(), Vec::new())));
    assert_eq!((empty, calls), (plain.clone(), Some(0)));
    let (other, calls) = run("s3", Some(Scripted::boxed(commit_hooks(&[(0, "tags")]), vec![done()])));
    assert_eq!((other, calls), (plain.clone(), Some(0)));
    let (called, calls) = run("s4", Some(Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()])));
    assert_eq!((called, calls), (plain, Some(1)));
}

/// The detail of the late-change error of `error`, which must be a server error.
fn late_detail(error: &WriteError) -> &str {
    match error {
        WriteError::ServerError(detail) => detail,
        other => panic!("expected a server error, got {other:?}"),
    }
}

/// A hook that sends `ops` as one full-authority write and asserts that it passed.
fn writes(ops: fn() -> Vec<Op>) -> Script {
    script(move |_, tx, session, _| {
        let reply = tx.serve(full_write(ops()), session);
        assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
        Ok(HookReply::Done)
    })
}

/// The `before` hook of a tag insert that a `beforeCommit` hook of `lines` makes changes an entry: the change of
/// `entries` is late, and the error names the `beforeCommit` hook whose call made it.
#[test]
fn a_late_change_by_a_before_hook_of_a_hook_s_write_names_both_hooks() {
    let fx = open();
    let start = state(&fx);
    let mut table = commit_hooks(&[(0, "entries"), (1, "lines")]);
    table.before.insert((name("tags"), Operation::Create), vec![2]);
    let sets_total_of_the_tag = script(|call, tx, session, _| {
        let reply = tx.serve(full_write(vec![set("entries", "e1", &[("total", Value::Int(3))])]), session);
        assert!(matches!(reply, TxReply::Written(_)), "{reply:?}");
        let HookInput::Before { record, .. } = &call.input else { panic!("a before call") };
        Ok(HookReply::Record(record.clone()))
    });
    let (session, seen) = Scripted::boxed(table, vec![done(), writes(|| vec![tag("t2", "e1")]), sets_total_of_the_tag]);
    let error = write(&fx, "late-indirect", vec![line("l1", "e1", 1)], session).unwrap_err();
    assert_eq!(order(&seen), vec![(1, name("lines")), (2, name("tags"))]);
    assert!(late_detail(&error).contains("register the hook of demo/entries after the hook of demo/lines"), "{error:?}");
    assert_eq!(state(&fx), start);
}

/// A `beforeCommit` hook of `tags` deletes an entry; the cascade deletes lines after the hook of `lines` had its turn.
#[test]
fn a_late_change_by_a_cascade_names_both_hooks() {
    let fx = open();
    let start = state(&fx);
    let table = commit_hooks(&[(0, "lines"), (1, "tags")]);
    let (session, seen) = Scripted::boxed(table, vec![done(), writes(|| vec![delete("entries", "e1")])]);
    let error = write(&fx, "late-cascade", vec![line("l1", "e1", 1), tag("t2", "e1")], session).unwrap_err();
    assert_eq!(order(&seen), vec![(0, name("lines")), (1, name("tags"))]);
    assert!(late_detail(&error).contains("register the hook of demo/lines after the hook of demo/tags"), "{error:?}");
    assert_eq!(state(&fx), start);
}

#[test]
fn a_late_change_at_the_commit_of_an_explicit_transaction_ends_it() {
    let fx = open();
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "entries"), (1, "lines")]), vec![done(), sets_total(5)]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx-late"), session).unwrap();
    assert!(matches!(tx.request(full_write(vec![line("l1", "e1", 1)])), TxReply::Written(_)));
    let error = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(error.code, "server_error");
    assert!(!error.message.contains("register"), "server code gets the fixed text: {error:?}");
    assert_eq!(seen.count(), 1);
    assert_eq!(state(&fx), start);
    let after = failed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!((after.code, after.reason.as_deref()), ("transaction_closed", Some("server_error")));
    assert_eq!(events_named("tx-late", "before_commit_late_change").len(), 1);
}

#[test]
fn a_rollback_runs_no_before_commit_hook() {
    let fx = open();
    let start = state(&fx);
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("tx-rollback"), session).unwrap();
    assert!(matches!(tx.request(full_write(vec![line("l1", "e1", 1)])), TxReply::Written(_)));
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    assert_eq!(seen.count(), 0);
    assert_eq!(state(&fx), start);
}

fn raw(text: &str, params: Vec<SqlValue>) -> TxRequest {
    TxRequest::Sql { text: text.into(), params, scope: None }
}

/// Puts bytes that are not UTF-8 in the `memo` of the line `short`, on the writer's raw connection: a stored value
/// that its text field cannot hold. No path of server code can write it (see the raw-SQL test below).
fn break_memo(fx: &Fx, short: &str) {
    let row_id = test_id(short);
    let changed = fx
        .db
        .with_writer(move |conn| conn.execute("UPDATE demo_lines SET memo = CAST(x'ff' AS TEXT) WHERE id = ?1", [row_id.as_str()]))
        .unwrap()
        .unwrap();
    assert_eq!(changed, 1);
    assert!(fx.db.get_record(&Authority::Full, &name("lines"), &id(short)).is_err(), "the row does not convert");
}

/// The number and the commit count: `state` cannot read a collection with a row that does not convert.
fn seq_and_commits(fx: &Fx) -> (u64, usize) {
    (fx.db.seq().unwrap(), fx.commits.lock().unwrap().len())
}

/// (i) and (ii): a record update or delete of a row that does not convert fails when it reads the stored row
/// (`storage`), before any rule or hook, with a session or with none.
#[test]
fn a_record_write_of_a_row_that_does_not_convert_fails_before_its_hooks() {
    let fx = open();
    break_memo(&fx, "l0");
    let start = seq_and_commits(&fx);
    let ops = [("update", set("lines", "l0", &[("memo", text("ok"))])), ("delete", delete("lines", "l0"))];
    for (case, op) in ops {
        let mut table = commit_hooks(&[(0, "lines")]);
        table.before.insert((name("lines"), Operation::of(&op)), vec![1]);
        let (session, seen) = Scripted::boxed(table, vec![done(), keeps()]);
        let error = write(&fx, &format!("bad-{case}"), vec![op.clone()], session).unwrap_err();
        assert_eq!((error.code(), seen.count()), ("storage", 0), "{case}: {error}");
        let error = fx.db.write_as(&Authority::Full, vec![op]).unwrap_err();
        assert_eq!(error.code(), "storage", "{case} with no session: {error}");
        assert_eq!(seq_and_commits(&fx), start, "{case}");
    }
}

/// (i) and (ii) for a foreign-key action: a cascade delete of a row that does not convert. With a `beforeCommit` hook
/// on its collection the hook input cannot be built: `server_error`, and nothing changes. With no hook the commit
/// stands, and its change has the old row as `Unreadable` with its id: each sync subscriber of the collection gets a
/// delete of that id (`matching::event_with`).
#[test]
fn a_cascade_of_a_row_that_does_not_convert_fails_with_a_hook_and_commits_without_one() {
    let fx = open();
    break_memo(&fx, "l0");
    let start = seq_and_commits(&fx);
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let error = write(&fx, "bad-cascade", vec![delete("entries", "e1")], session).unwrap_err();
    assert_eq!((error.code(), seen.count()), ("server_error", 0), "{error}");
    assert_eq!(error.to_string(), "the server could not do this write");
    assert_eq!(seq_and_commits(&fx), start);

    let seq = fx.db.write_as(&Authority::Full, vec![delete("entries", "e1")]).unwrap();
    let commit = fx.commits.lock().unwrap().last().cloned().unwrap();
    assert_eq!(commit.seq, seq);
    let line = commit.changes.iter().find(|change| change.collection == name("lines")).unwrap();
    assert_eq!(line.old, OldRow::Unreadable { id: id("l0") });
    assert_eq!((line.new.as_ref(), line.by_record), (None, true));
}

/// (iii): raw SQL cannot make a row that does not convert, but it can repair one, also in a transaction whose
/// collection has a `beforeCommit` hook: a raw change gives no hook input, so its unreadable old row is not read.
#[test]
fn raw_sql_cannot_make_a_row_that_does_not_convert_and_can_repair_one() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![line("l1", "e1", 1)]).unwrap();
    let bad_update = fx
        .db
        .sql(origin("raw-bad-update"), "UPDATE demo_lines SET memo = CAST(x'ff' AS TEXT) WHERE id = ?", &[SqlValue::Text(test_id("l1"))])
        .unwrap_err();
    assert_eq!((bad_update.code, bad_update.field.as_deref()), ("invalid_row", Some("memo")));
    let bad_insert = fx
        .db
        .sql(
            origin("raw-bad-insert"),
            "INSERT INTO demo_lines (id, entry, amount, memo) VALUES (?, ?, 1, CAST(x'ff' AS TEXT))",
            &[SqlValue::Text(test_id("l2")), SqlValue::Text(test_id("e1"))],
        )
        .unwrap_err();
    assert_eq!((bad_insert.code, bad_insert.field.as_deref()), ("invalid_row", Some("memo")));
    assert_eq!(stored(&fx, "lines", "l1").unwrap()["memo"], Value::Null);
    assert!(stored(&fx, "lines", "l2").is_none());

    break_memo(&fx, "l0");
    let repair = || raw("UPDATE demo_lines SET memo = ? WHERE id = ?", vec![SqlValue::Text("ok".into()), SqlValue::Text(test_id("l0"))]);
    // A record write of the repaired row in the same transaction merges with the raw change: its first old row does
    // not convert, so the hook input cannot be built.
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("raw-repair-and-write"), session).unwrap();
    assert!(matches!(tx.request(repair()), TxReply::SqlRows(_)));
    assert!(matches!(tx.request(full_write(vec![set("lines", "l0", &[("amount", Value::Int(4))])])), TxReply::Written(_)));
    assert_eq!((failed(tx.request(TxRequest::Commit { key: None })).code, seen.count()), ("server_error", 0));
    assert!(fx.db.get_record(&Authority::Full, &name("lines"), &id("l0")).is_err(), "rolled back: the row is still bad");

    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("raw-repair"), session).unwrap();
    let repaired = tx.request(repair());
    assert!(matches!(repaired, TxReply::SqlRows(_)), "{repaired:?}");
    assert!(matches!(tx.request(full_write(vec![line("l3", "e1", 3)])), TxReply::Written(_)));
    committed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(seen.count(), 1);
    let changes = changes_of(&seen.calls()[0].0);
    assert_eq!(changes.iter().map(|change| change.id.clone()).collect::<Vec<_>>(), vec![id("l3")], "the raw repair is not hook input");
    let commit = fx.commits.lock().unwrap().last().cloned().unwrap();
    let repair = commit.changes.iter().find(|change| change.old == OldRow::Unreadable { id: id("l0") }).unwrap();
    assert_eq!((repair.new.as_ref().map(|row| row["memo"].clone()), repair.by_record), (Some(text("ok")), false));

    // The repaired row takes record writes again, with its hook.
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    write(&fx, "after-repair", vec![set("lines", "l0", &[("amount", Value::Int(5))])], session).unwrap();
    assert_eq!(seen.count(), 1);
}

/// A hook of `entries` inserts a line with raw SQL: the change of `lines` is not by a record write, so the hook of
/// `lines` gets no call for it (spec section 9.3: the list "does not include a row that only raw SQL changed").
#[test]
fn a_collection_with_only_raw_changes_gets_no_before_commit_call() {
    let fx = open();
    let raw_line = script(|_, tx, session, _| {
        let reply = tx.serve(
            raw(
                "INSERT INTO demo_lines (id, entry, amount) VALUES (?, ?, 7)",
                vec![SqlValue::Text(test_id("l7")), SqlValue::Text(test_id("e1"))],
            ),
            session,
        );
        assert!(matches!(reply, TxReply::SqlRows(_)), "{reply:?}");
        Ok(HookReply::Done)
    });
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "entries"), (1, "lines")]), vec![raw_line, done()]);
    write(&fx, "raw-only", vec![entry("e2", "two")], session).unwrap();
    assert_eq!(order(&seen), vec![(0, name("entries"))]);
    assert!(stored(&fx, "lines", "l7").is_some());
    let commit = fx.commits.lock().unwrap().last().cloned().unwrap();
    let l7 = commit.changes.iter().find(|change| change.collection == name("lines")).unwrap();
    assert!(!l7.by_record);

    // An explicit transaction whose only change is raw.
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines")]), vec![done()]);
    let tx = crate::scripted::full_transaction(&fx.db, origin("raw-only-tx"), session).unwrap();
    let reply = tx.request(raw("UPDATE demo_lines SET amount = 8 WHERE id = ?", vec![SqlValue::Text(test_id("l7"))]));
    assert!(matches!(reply, TxReply::SqlRows(_)), "{reply:?}");
    let seq = committed(tx.request(TxRequest::Commit { key: None }));
    assert_eq!(seen.count(), 0);
    assert_eq!(fx.commits.lock().unwrap().last().unwrap().seq, seq, "the raw change commits");
}

/// A later hook's raw change to a collection whose hook had its turn is not late: that hook never gets raw changes,
/// so it misses nothing (spec section 9.3).
#[test]
fn a_raw_change_by_a_later_hook_is_not_late() {
    let fx = open();
    let raw_line = script(|_, tx, session, _| {
        let reply = tx.serve(
            raw(
                "INSERT INTO demo_lines (id, entry, amount) VALUES (?, ?, 7)",
                vec![SqlValue::Text(test_id("l7")), SqlValue::Text(test_id("e1"))],
            ),
            session,
        );
        assert!(matches!(reply, TxReply::SqlRows(_)), "{reply:?}");
        Ok(HookReply::Done)
    });
    let (session, seen) = Scripted::boxed(commit_hooks(&[(0, "lines"), (1, "entries")]), vec![done(), raw_line]);
    write(&fx, "raw-not-late", vec![line("l1", "e1", 1), entry("e2", "two")], session).unwrap();
    assert_eq!(order(&seen), vec![(0, name("lines")), (1, name("entries"))]);
    assert!(stored(&fx, "lines", "l7").is_some());
}
