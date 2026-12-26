//! The rows of the `after` runs of a commit (plan g88, Task 2; rulings 4, 5 and 6): the commit of a record write stores
//! one row of `_jobs` (kind `after`) for each change and each hook of its collection and operation, in the transaction
//! of the commit. The hooks come from `Database::set_after_hooks`; no JS runs, and nothing runs the rows. A test of "no
//! row" has its twin that makes the row. A read of the rows uses the writer queue (`with_writer` runs after the
//! commands before it), never a poll.
use crate::events;
use crate::scripted;
use crate::support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

use ferrobase_data::{
    AfterSet, Authority, Clock, CollectionName, Database, HookRef, HookTable, Op, Operation, Options, Origin, PackageName, Row, RowId,
    Schema, SqlValue, TxReply, TxRequest, User, Value, test_id,
};
use scripted::Scripted;
use serde_json::{Value as Json, json};

/// `lines` belong to a note and go with it (`cascade`); `tags` lose their note (`setNull`). The text `memo` of a line
/// or a tag can hold bytes that are not UTF-8 when a test writes them on the raw connection.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "lines": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "required": true, "onDelete": "cascade" },
                "memo": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "tags": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "required": false, "onDelete": "setNull" },
                "memo": { "type": "text", "required": false },
                "meta": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;

fn package() -> PackageName {
    PackageName::parse("notes").unwrap()
}

fn schema() -> Schema {
    Schema::from_compiled(&package(), SCHEMA).unwrap()
}

fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("notes/{short}")).unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn id(short: &str) -> RowId {
    test_id(short).into()
}

fn insert_note(short: &str, title: &str) -> Op {
    let row: Row = [("id".to_string(), text(&test_id(short))), ("title".to_string(), text(title))].into();
    Op::Insert { collection: name("notes"), row }
}

fn insert_line(short: &str, note: &str) -> Op {
    let row: Row = [("id".to_string(), text(&test_id(short))), ("note".to_string(), text(&test_id(note)))].into();
    Op::Insert { collection: name("lines"), row }
}

fn update_note(short: &str, title: &str) -> Op {
    Op::Update { collection: name("notes"), id: id(short), set: [("title".to_string(), text(title))].into() }
}

fn delete_note(short: &str) -> Op {
    Op::Delete { collection: name("notes"), id: id(short) }
}

/// A clock for the writer that moves only when the test moves it.
#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    /// No test of this file runs a runner, so nothing waits on this clock: a wait never ends.
    fn sleep_until(&self, _at_ms: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(std::future::pending())
    }
}

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        clock: Arc::new(TestClock(Arc::new(AtomicI64::new(NOW)))),
        durability: ferrobase_data::Durability::Off,
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), _dir: dir }
}

fn hook(ordinal: u32, fingerprint: &str) -> HookRef {
    HookRef { package: package(), ordinal, fingerprint: fingerprint.into() }
}

/// The set of `pairs`: each collection (short name) and operation with its hooks.
fn after_set(pairs: Vec<(&str, Operation, Vec<HookRef>)>) -> Arc<AfterSet> {
    let map: BTreeMap<(CollectionName, Operation), Vec<HookRef>> =
        pairs.into_iter().map(|(short, operation, hooks)| ((name(short), operation), hooks)).collect();
    Arc::new(AfterSet::new(map))
}

/// The hooks of `notes/notes` create: two hooks, with the fingerprints `fa` and `fb`.
fn create_hooks() -> Arc<AfterSet> {
    after_set(vec![("notes", Operation::Create, vec![hook(0, "fa"), hook(1, "fb")])])
}

/// One row of `_jobs` of the kind `after`, all its columns.
#[derive(Debug, Clone, PartialEq)]
struct AfterRowRead {
    id: String,
    package: String,
    name: String,
    payload: Json,
    key: Option<String>,
    state: String,
    attempts: i64,
    run_at: i64,
    origin: Option<String>,
    created_at: i64,
    updated_at: i64,
    mark: (Option<String>, Option<String>, Option<String>),
}

/// The stored context of the row `id` of `_jobs` with the `record` and `old` of its rows of `_jobs_after_values`.
fn with_values(conn: &rusqlite::Connection, id: &str, payload: &str) -> Json {
    let mut context: Json = serde_json::from_str(payload).unwrap();
    assert!(context.get("record").is_none() && context.get("old").is_none(), "a row value is in the row of _jobs");
    let mut statement = conn.prepare("SELECT part, text FROM _jobs_after_values WHERE job = ?1 ORDER BY part, piece").unwrap();
    let pieces = statement.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap();
    let mut values = BTreeMap::<String, String>::new();
    for piece in pieces {
        let (part, text) = piece.unwrap();
        values.entry(part).or_default().push_str(&text);
    }
    for (part, text) in values {
        context[part] = serde_json::from_str(&text).unwrap();
    }
    context
}

/// The `after` rows of `_jobs` in id order, read on the writer thread after each command before this one. Each row of
/// another kind is counted in the second value.
fn after_rows(fx: &Fx) -> (Vec<AfterRowRead>, i64) {
    fx.db
        .with_writer(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT id, package, name, payload, key, state, attempts, run_at, origin, created_at, updated_at, \
                     mark_session, mark_actor, mark_user FROM _jobs WHERE kind = 'after' ORDER BY id",
                )
                .unwrap();
            let rows = statement
                .query_map([], |r| {
                    let payload: String = r.get(3)?;
                    let id: String = r.get(0)?;
                    Ok(AfterRowRead {
                        payload: with_values(conn, &id, &payload),
                        id,
                        package: r.get(1)?,
                        name: r.get(2)?,
                        key: r.get(4)?,
                        state: r.get(5)?,
                        attempts: r.get(6)?,
                        run_at: r.get(7)?,
                        origin: r.get(8)?,
                        created_at: r.get(9)?,
                        updated_at: r.get(10)?,
                        mark: (r.get(11)?, r.get(12)?, r.get(13)?),
                    })
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let others: i64 = conn.query_row("SELECT count(*) FROM _jobs WHERE kind <> 'after'", [], |r| r.get(0)).unwrap();
            (rows, others)
        })
        .unwrap()
}

fn rows(fx: &Fx) -> Vec<AfterRowRead> {
    after_rows(fx).0
}

/// The record id and the hook ordinal of each row, in id order.
fn runs(rows: &[AfterRowRead]) -> Vec<(String, u64)> {
    rows.iter()
        .map(|row| (row.payload["record"]["id"].as_str().unwrap().to_string(), row.payload["hook"]["ordinal"].as_u64().unwrap()))
        .collect()
}

/// A client batch of alice (`Origin::client`) with the request id `request_id`.
fn client_write(fx: &Fx, request_id: &str, ops: Vec<Op>) -> u64 {
    fx.db.write_keyed_with(&Authority::User(alice()), Origin::client(request_id.into(), alice()), None, ops, None).unwrap().seq
}

#[test]
fn a_client_batch_writes_one_row_for_each_hook_and_change() {
    let fx = open();
    fx.db.set_after_hooks(create_hooks(), 1);
    let (mut after_wake, job_wake) = (fx.db.after_wake(), fx.db.job_wake());
    // The create of n0 has two hooks; the create of l0 (a collection with no hook) has none.
    client_write(&fx, "c0", vec![insert_note("n0", "zero"), insert_line("l0", "n0")]);
    after_wake.mark_unchanged();
    let start = rows(&fx).len();
    assert_eq!(start, 2, "the create of n0 has two hooks");
    let seq = client_write(&fx, "c1", vec![insert_note("n1", "one"), insert_line("l1", "n1"), insert_note("n2", "two")]);
    let found: Vec<AfterRowRead> = rows(&fx).into_iter().filter(|row| row.origin.as_deref() == Some("c1")).collect();
    let n = |short: &str| test_id(short);
    assert_eq!(runs(&found), vec![(n("n1"), 0), (n("n1"), 1), (n("n2"), 0), (n("n2"), 1)]);
    for (index, row) in found.iter().enumerate() {
        assert!(row.id.starts_with(&format!("{seq:016x}-{index:08x}-")), "{}", row.id);
        assert_eq!((row.package.as_str(), row.key.as_deref(), row.state.as_str(), row.attempts), ("notes", None, "waiting", 0));
        assert_eq!((row.run_at, row.created_at, row.updated_at), (NOW, NOW, NOW));
        assert_eq!(row.mark, (None, None, None));
        let ordinal = row.payload["hook"]["ordinal"].as_u64().unwrap();
        assert_eq!(row.name, format!("notes/notes:create:{ordinal}"));
        assert_eq!(row.payload["hook"]["fingerprint"], if ordinal == 0 { "fa" } else { "fb" });
    }
    assert!(after_wake.has_changed().unwrap(), "a commit that wrote after rows wakes the after runner");
    assert!(!job_wake.has_changed().unwrap(), "an after row does not wake the job runner");
    assert_eq!(after_rows(&fx).1, 0, "an after row is never a job");
}

#[test]
fn a_server_transaction_writes_rows_in_its_commit() {
    let fx = open();
    fx.db.set_after_hooks(create_hooks(), 1);
    let (session, _) = Scripted::boxed(HookTable::default(), Vec::new());
    let tx = scripted::full_transaction(&fx.db, Origin::new("t1".into(), Some(alice())), session).unwrap();
    assert!(matches!(
        tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![insert_note("n1", "one")], records: true }),
        TxReply::Written(_)
    ));
    let seq = match tx.request(TxRequest::Commit { key: None }) {
        TxReply::Committed(seq) => seq,
        other => panic!("expected Committed, got {other:?}"),
    };
    let found = rows(&fx);
    assert_eq!(runs(&found), vec![(test_id("n1"), 0), (test_id("n1"), 1)]);
    for row in &found {
        assert_eq!(row.origin.as_deref(), Some("t1"));
        assert_eq!(
            (&row.payload["authority"], &row.payload["origin"], &row.payload["seq"]),
            (&json!("full"), &json!("server"), &json!(seq))
        );
        assert_eq!(row.payload["user"]["id"], json!(test_id("alice")));
    }
}

#[test]
fn a_system_write_writes_rows() {
    let fx = open();
    fx.db.set_after_hooks(create_hooks(), 1);
    let (seq, ()) = fx.db.system_write(vec![insert_note("n1", "one")], |_| Ok(())).unwrap();
    let found = rows(&fx);
    assert_eq!(runs(&found), vec![(test_id("n1"), 0), (test_id("n1"), 1)]);
    for row in &found {
        // A system write has no caller and no request id.
        assert_eq!(
            (&row.payload["user"], &row.payload["authority"], &row.payload["origin"]),
            (&Json::Null, &json!("full"), &json!("server"))
        );
        assert_eq!((&row.payload["seq"], &row.payload["request_id"]), (&json!(seq), &json!("")));
    }
}

#[test]
fn raw_sql_that_changes_a_row_writes_no_row() {
    let fx = open();
    let hooks = after_set(vec![("notes", Operation::Update, vec![hook(0, "fu")])]);
    fx.db.set_after_hooks(hooks, 1);
    client_write(&fx, "c0", vec![insert_note("n1", "one")]);
    let params = [SqlValue::Text("raw".into()), SqlValue::Text(test_id("n1"))];
    fx.db.sql(Origin::new("r1".into(), None), "UPDATE notes_notes SET title = ? WHERE id = ?", &params).unwrap();
    assert_eq!(fx.db.get_record(&Authority::Full, &name("notes"), &id("n1")).unwrap().unwrap()["title"], text("raw"));
    assert!(rows(&fx).is_empty(), "a raw statement fires no after hook");
    // The twin: a record update of the same row writes its row.
    client_write(&fx, "c1", vec![update_note("n1", "record")]);
    assert_eq!(runs(&rows(&fx)), vec![(test_id("n1"), 0)]);
}

#[test]
fn a_rolled_back_batch_leaves_no_row() {
    let fx = open();
    fx.db.set_after_hooks(create_hooks(), 1);
    // The second op fails: the batch rolls back with its after rows.
    let failed = fx.db.write_keyed_with(
        &Authority::User(alice()),
        Origin::client("c1".into(), alice()),
        None,
        vec![insert_note("n1", "one"), update_note("missing", "x")],
        None,
    );
    assert!(failed.is_err());
    // A server transaction that rolls back.
    let (session, _) = Scripted::boxed(HookTable::default(), Vec::new());
    let tx = scripted::full_transaction(&fx.db, Origin::new("t1".into(), None), session).unwrap();
    assert!(matches!(
        tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![insert_note("n2", "two")], records: true }),
        TxReply::Written(_)
    ));
    assert_eq!(tx.request(TxRequest::Rollback), TxReply::Done);
    assert!(rows(&fx).is_empty());
    // The twin: the same ops with no failing op commit their rows.
    client_write(&fx, "c2", vec![insert_note("n1", "one")]);
    assert_eq!(rows(&fx).len(), 2);
}

#[test]
fn a_dry_run_writes_no_row() {
    let fx = open();
    fx.db.set_after_hooks(create_hooks(), 1);
    let records = fx
        .db
        .write_dry_run(
            &alice(),
            Origin::client("d1".into(), alice()),
            vec![insert_note("n1", "one")],
            None,
            None,
            ferrobase_data::Decided::default(),
        )
        .unwrap();
    assert_eq!(records.len(), 1);
    assert!(rows(&fx).is_empty());
    // The twin: the real write.
    client_write(&fx, "c1", vec![insert_note("n1", "one")]);
    assert_eq!(rows(&fx).len(), 2);
}

/// A server transaction whose origin has the depth `depth` creates the note `short`.
fn write_at_depth(fx: &Fx, request_id: &str, depth: u8, short: &str) {
    let origin = Origin { depth, chain: vec![name("lines")], ..Origin::new(request_id.into(), None) };
    let (session, _) = Scripted::boxed(HookTable::default(), Vec::new());
    let tx = scripted::full_transaction(&fx.db, origin, session).unwrap();
    assert!(matches!(
        tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![insert_note(short, "x")], records: true }),
        TxReply::Written(_)
    ));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
}

#[test]
fn a_commit_at_the_depth_limit_writes_no_row_and_logs_after_hook_depth() {
    let fx = open();
    fx.db.set_after_hooks(create_hooks(), 1);
    let limit = ferrobase_data::HookLimits::default().depth;
    write_at_depth(&fx, "deep-at-limit", limit, "n1");
    assert!(rows(&fx).is_empty(), "a commit at the depth limit wrote after rows");
    let logged = events::with_field("request_id", "deep-at-limit");
    let depth: Vec<_> =
        logged.iter().filter(|event| event.fields.get("message").is_some_and(|m| m.starts_with("after_hook_depth"))).collect();
    assert_eq!(depth.len(), 1, "{logged:?}");
    let field = |name: &str| depth[0].fields.get(name).cloned().unwrap_or_default();
    assert_eq!((field("depth"), field("limit"), field("runs")), (limit.to_string(), limit.to_string(), "2".to_string()));
    assert_eq!(
        (field("collection"), field("operation"), field("chain")),
        ("notes/notes".into(), "create".into(), "notes/lines > notes/notes".into())
    );
    // The twin: one level less writes the rows, with the depth and the chain of the commit.
    write_at_depth(&fx, "deep-below-limit", limit - 1, "n2");
    let found = rows(&fx);
    assert_eq!(found.len(), 2);
    assert_eq!((&found[0].payload["depth"], &found[0].payload["chain"]), (&json!(limit - 1), &json!(["notes/lines"])));
}

#[test]
fn a_batch_with_no_net_change_writes_no_row() {
    let fx = open();
    fx.db.set_after_hooks(
        after_set(vec![("notes", Operation::Create, vec![hook(0, "fc")]), ("notes", Operation::Delete, vec![hook(0, "fd")])]),
        1,
    );
    // A note that the batch makes and removes is no change.
    client_write(&fx, "c1", vec![insert_note("n1", "one"), delete_note("n1")]);
    assert!(rows(&fx).is_empty());
    // The twin: a create alone writes its row.
    client_write(&fx, "c2", vec![insert_note("n1", "one")]);
    assert_eq!(rows(&fx).len(), 1);
}

#[test]
fn a_commit_to_a_collection_with_no_hook_writes_no_row_and_leaves_after_wake() {
    let fx = open();
    fx.db.set_after_hooks(create_hooks(), 1);
    client_write(&fx, "c0", vec![insert_note("n0", "zero")]);
    assert_eq!(rows(&fx).len(), 2);
    let mut after_wake = fx.db.after_wake();
    after_wake.mark_unchanged();
    client_write(&fx, "c1", vec![insert_line("l0", "n0")]);
    assert_eq!(rows(&fx).len(), 2, "a create of lines, which has no hook, wrote an after row");
    assert!(!after_wake.has_changed().unwrap(), "a commit with no after row woke the after runner");
    // The twin: a create of notes wakes it.
    client_write(&fx, "c2", vec![insert_note("n1", "one")]);
    assert!(after_wake.has_changed().unwrap());
}

/// Puts bytes that are not UTF-8 in the `memo` of the row `short` of `table`, on the writer's raw connection: a stored
/// value that its text field cannot hold.
fn break_memo(fx: &Fx, table: &'static str, short: &str) {
    let row_id = test_id(short);
    let changed = fx
        .db
        .with_writer(move |conn| {
            let sql = match table {
                "lines" => "UPDATE notes_lines SET memo = CAST(x'ff' AS TEXT) WHERE id = ?1",
                _ => "UPDATE notes_tags SET memo = CAST(x'ff' AS TEXT) WHERE id = ?1",
            };
            conn.execute(sql, [row_id])
        })
        .unwrap()
        .unwrap();
    assert_eq!(changed, 1);
}

/// The `after_hook_skipped` events of the write with the request id `request_id`.
fn skipped(request_id: &str) -> Vec<events::Logged> {
    events::with_field("request_id", request_id)
        .into_iter()
        .filter(|event| event.fields.get("message").is_some_and(|m| m.starts_with("after_hook_skipped")))
        .collect()
}

#[test]
fn an_unreadable_old_row_of_a_delete_writes_a_row_with_its_id() {
    let fx = open();
    fx.db.set_after_hooks(
        after_set(vec![("notes", Operation::Delete, vec![hook(0, "fn")]), ("lines", Operation::Delete, vec![hook(0, "fl")])]),
        1,
    );
    client_write(&fx, "c0", vec![insert_note("n1", "one"), insert_line("l1", "n1")]);
    break_memo(&fx, "lines", "l1");
    // The delete of n1 deletes l1 by its cascade: the old row of l1 cannot be read.
    let seq = client_write(&fx, "unreadable-old-delete", vec![delete_note("n1")]);
    assert_eq!(fx.db.seq().unwrap(), seq, "the commit stays");
    let found = rows(&fx);
    let names: BTreeSet<&str> = found.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["notes/lines:delete:0", "notes/notes:delete:0"].into_iter().collect());
    let line = found.iter().find(|row| row.name == "notes/lines:delete:0").unwrap();
    assert_eq!(line.payload["record"], json!({ "id": test_id("l1") }), "the record of the delete is its id only");
    assert!(line.payload.get("old").is_none(), "a delete has no old");
    assert!(skipped("unreadable-old-delete").is_empty());
}

#[test]
fn an_unreadable_old_row_of_an_update_writes_old_with_its_id() {
    let fx = open();
    fx.db.set_after_hooks(after_set(vec![("lines", Operation::Update, vec![hook(0, "fu")])]), 1);
    client_write(&fx, "c0", vec![insert_note("n1", "one"), insert_line("l1", "n1")]);
    break_memo(&fx, "lines", "l1");
    // In one transaction, raw SQL repairs the memo, then a record update changes it: the change of l1 is an update whose
    // old row (from before the repair) cannot be read, and whose new row can.
    let (session, _) = Scripted::boxed(HookTable::default(), Vec::new());
    let tx = scripted::full_transaction(&fx.db, Origin::new("unreadable-old-update".into(), None), session).unwrap();
    let repair = TxRequest::Sql {
        text: "UPDATE notes_lines SET memo = 'fixed' WHERE id = ?".into(),
        params: vec![SqlValue::Text(test_id("l1"))],
        scope: None,
    };
    let repaired = tx.request(repair);
    assert!(matches!(repaired, TxReply::SqlRows(_)), "the repair: {repaired:?}");
    let set = Op::Update { collection: name("lines"), id: id("l1"), set: [("memo".to_string(), text("record"))].into() };
    assert!(matches!(tx.request(TxRequest::Write { authority: Authority::Full, ops: vec![set], records: true }), TxReply::Written(_)));
    assert!(matches!(tx.request(TxRequest::Commit { key: None }), TxReply::Committed(_)));
    let found = rows(&fx);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].payload["old"], json!({ "id": test_id("l1") }), "the old row is its id only");
    assert_eq!(found[0].payload["record"]["memo"], json!("record"));
}

#[test]
fn an_unreadable_new_row_writes_no_row_and_the_commit_stays() {
    let fx = open();
    fx.db.set_after_hooks(
        after_set(vec![("notes", Operation::Delete, vec![hook(0, "fn")]), ("tags", Operation::Update, vec![hook(0, "ft")])]),
        1,
    );
    let tag: Row = [("id".to_string(), text(&test_id("t1"))), ("note".to_string(), text(&test_id("n1")))].into();
    client_write(&fx, "c0", vec![insert_note("n1", "one"), Op::Insert { collection: name("tags"), row: tag }]);
    break_memo(&fx, "tags", "t1");
    // The delete of n1 sets the note of t1 to null: an update whose old and new rows both keep the memo that cannot be read.
    let seq = client_write(&fx, "unreadable-new", vec![delete_note("n1")]);
    assert_eq!(fx.db.seq().unwrap(), seq, "the commit stays");
    assert!(fx.db.get_record(&Authority::Full, &name("notes"), &id("n1")).unwrap().is_none());
    let found = rows(&fx);
    assert_eq!(found.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), vec!["notes/notes:delete:0"], "the tag has no row");
    let skipped = skipped("unreadable-new");
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(skipped[0].fields.get("collection").map(String::as_str), Some("notes/tags"));
    assert_eq!(skipped[0].fields.get("operation").map(String::as_str), Some("update"), "an update is not logged as a delete");
}

/// The `origin`, `mark_session`, `mark_actor` and `mark_user` of an after row.
type MarkColumns = (Option<String>, Option<String>, Option<String>, Option<String>);

#[test]
fn an_impersonation_write_stores_its_mark_on_the_after_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = crate::auth_fixture::open(dir.path(), true);
    db.system_write(vec![crate::auth_fixture::insert_user("alice", &[])], |_| Ok(())).unwrap();
    let demo = PackageName::parse("demo").unwrap();
    let hooks = BTreeMap::from([(
        (crate::auth_fixture::notes(), Operation::Create),
        vec![HookRef { package: demo, ordinal: 0, fingerprint: "fm".into() }],
    )]);
    db.set_after_hooks(Arc::new(AfterSet::new(hooks)), 1);
    let alice = ferrobase_data::test_user(crate::auth_fixture::id("alice").as_str(), "member");
    let acting =
        User { session: ferrobase_data::SessionValues::of(ferrobase_data::SessionKindValue::Impersonation, false), ..alice.clone() };
    let note = |short: &str, owner: &User| {
        let row = crate::auth_fixture::row(&[
            ("id", crate::auth_fixture::text(&crate::auth_fixture::id(short))),
            ("title", crate::auth_fixture::text("t")),
            ("owner", crate::auth_fixture::text(owner.id.as_str())),
        ]);
        Op::Insert { collection: crate::auth_fixture::notes(), row }
    };
    let mark = ferrobase_data::CommitMark {
        session: "s1".into(),
        actor: crate::auth_fixture::id("root").into(),
        user: crate::auth_fixture::id("alice").into(),
    };
    let origin = Origin::new("marked".into(), Some(acting.clone()));
    let key = ferrobase_data::WriteKey::parse("0123456789abcde1").unwrap();
    db.write_keyed_marked_with(&Authority::User(acting.clone()), origin, Some(&key), vec![note("n1", &acting)], None, Some(mark)).unwrap();
    // The twin: a write of the plain user has no mark.
    let plain = Origin::new("plain".into(), Some(alice.clone()));
    db.write_keyed_with(&Authority::User(alice.clone()), plain, None, vec![note("n2", &alice)], None).unwrap();
    let marks: Vec<MarkColumns> = db
        .with_writer(|conn| {
            let mut statement =
                conn.prepare("SELECT origin, mark_session, mark_actor, mark_user FROM _jobs WHERE kind = 'after' ORDER BY id").unwrap();
            statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
        })
        .unwrap();
    let some = |text: &str| Some(text.to_string());
    assert_eq!(
        marks,
        vec![
            (some("marked"), some("s1"), some(&crate::auth_fixture::id("root")), some(&crate::auth_fixture::id("alice"))),
            (some("plain"), None, None, None),
        ]
    );
}

#[test]
fn the_payload_has_record_old_user_authority_origin_seq_chain_depth() {
    let fx = open();
    fx.db.set_after_hooks(after_set(vec![("notes", Operation::Update, vec![hook(2, "fp")])]), 1);
    client_write(&fx, "c0", vec![insert_note("n1", "a")]);
    let old = fx.db.get_record(&Authority::Full, &name("notes"), &id("n1")).unwrap().unwrap();
    let seq = client_write(&fx, "p2", vec![update_note("n1", "b")]);
    let record = fx.db.get_record(&Authority::Full, &name("notes"), &id("n1")).unwrap().unwrap();
    assert_eq!(record["_version"], Value::Int(2), "the stored record has its last version");
    let found = rows(&fx);
    assert_eq!(found.len(), 1);
    let user = alice();
    let expected = json!({
        "record": serde_json::to_value(&record).unwrap(),
        "old": serde_json::to_value(&old).unwrap(),
        "user": {
            "id": user.id.as_str(),
            "role": "member",
            "session": { "kind": user.session.kind.as_str(), "mfa": false, "package": null, "reason": null },
        },
        "authority": "user",
        "origin": "client",
        "seq": seq,
        "chain": [],
        "depth": 0,
        "request_id": "p2",
        "hook": { "ordinal": 2, "fingerprint": "fp" },
    });
    assert_eq!(found[0].payload, expected);
    assert_eq!(found[0].name, "notes/notes:update:2");
}

/// A json field is not a value of the payload: the row has `{"t":i}` in its place, and `texts[i]` is the stored text.
/// Equal texts of `record` and `old` are stored once.
#[test]
fn the_payload_keeps_the_stored_text_of_a_json_field() {
    let fx = open();
    fx.db.set_after_hooks(after_set(vec![("tags", Operation::Update, vec![hook(0, "fp")])]), 1);
    // `1.50` tells a kept text from a written one.
    let stored = r#"{"n":1.50,"a":[1]}"#;
    let meta = Value::Json(serde_json::from_str(stored).unwrap());
    let tag: Row = [("id".to_string(), text(&test_id("t1"))), ("meta".to_string(), meta)].into();
    client_write(&fx, "c0", vec![Op::Insert { collection: name("tags"), row: tag }]);
    let set = [("memo".to_string(), text("m"))].into();
    client_write(&fx, "c1", vec![Op::Update { collection: name("tags"), id: id("t1"), set }]);
    let found = rows(&fx);
    assert_eq!(found.len(), 1);
    let payload = &found[0].payload;
    assert_eq!((&payload["record"]["meta"], &payload["old"]["meta"]), (&json!({ "t": 0 }), &json!({ "t": 0 })));
    assert_eq!(payload["texts"], json!([stored]));
}

/// The values of a large row are in rows of their own, and each still carries the stored text of its `json` field byte
/// for byte: `old` and `record` of an update of a 12 MiB field, with text that a parse and a new write would change.
#[test]
fn a_claim_gives_old_and_record_the_exact_stored_text_of_a_12_mib_json_field() {
    let fx = open();
    fx.db.set_after_hooks(after_set(vec![("tags", Operation::Update, vec![hook(0, "fp")])]), 1);
    let tag: Row = [("id".to_string(), text(&test_id("t1")))].into();
    client_write(&fx, "c0", vec![Op::Insert { collection: name("tags"), row: tag }]);
    let filler = "é".repeat(6 * 1024 * 1024);
    let old = format!(r#"{{ "n": 1.50, "2": 2, "s": "\u00e9{filler}" }}"#);
    let stored = old.clone();
    let set_meta = "UPDATE notes_tags SET meta = ?1";
    assert_eq!(fx.db.with_writer(move |conn| conn.execute(set_meta, [stored])).unwrap().unwrap(), 1);
    let meta = Value::Json(serde_json::from_str(&format!(r#"{{"n":2.50,"s":"{filler}"}}"#)).unwrap());
    let set = [("meta".to_string(), meta)].into();
    client_write(&fx, "c1", vec![Op::Update { collection: name("tags"), id: id("t1"), set }]);
    let select = "SELECT meta FROM notes_tags";
    let new: String = fx.db.with_writer(move |conn| conn.query_row(select, [], |r| r.get(0))).unwrap().unwrap();
    let context = claimed(&fx);
    let text_of = |part: &str| {
        let index = context[part]["meta"]["t"].as_u64().expect("a marker of a text");
        context["texts"][usize::try_from(index).unwrap()].as_str().expect("a text")
    };
    // `assert!`: a failure must not print the values.
    assert!(text_of("old") == old, "old does not have the stored text");
    assert!(text_of("record") == new, "record does not have the stored text");
}

/// The keys of a JSON object.
fn keys(value: &Json) -> BTreeSet<&str> {
    value.as_object().unwrap().keys().map(String::as_str).collect()
}

#[test]
fn the_payload_has_no_token_of_the_user() {
    let fx = open();
    fx.db.set_after_hooks(create_hooks(), 1);
    let key = ferrobase_data::WriteKey::parse("key-of-the-client-0001").unwrap();
    fx.db
        .write_keyed_with(&Authority::User(alice()), Origin::client("c1".into(), alice()), Some(&key), vec![insert_note("n1", "one")], None)
        .unwrap();
    let found = rows(&fx);
    assert_eq!(found.len(), 2);
    for row in &found {
        let payload = &row.payload;
        // A create has no `old`.
        let top: BTreeSet<&str> =
            ["record", "user", "authority", "origin", "seq", "chain", "depth", "request_id", "hook"].into_iter().collect();
        assert_eq!(keys(payload), top);
        assert_eq!(keys(&payload["user"]), ["id", "role", "session"].into_iter().collect());
        assert_eq!(keys(&payload["user"]["session"]), ["kind", "mfa", "package", "reason"].into_iter().collect());
        assert!(!payload.to_string().contains(key.as_str()), "the write key of the client is in the payload");
    }
}

/// The claimed context of the next due `after` row.
fn claimed(fx: &Fx) -> Json {
    let row = fx.db.claim_job(ferrobase_data::JobKind::After, "[]").unwrap().expect("a due after row");
    serde_json::from_str(&row.payload).unwrap()
}

/// A value whose JSON text is longer than one row: the claim joins its pieces to the value, also with characters of 2, 3
/// and 4 bytes and escapes of 6 bytes.
#[test]
fn a_claim_joins_each_piece_of_a_long_value() {
    let fx = open();
    fx.db.set_after_hooks(after_set(vec![("notes", Operation::Update, vec![hook(0, "fu")])]), 1);
    // 16 bytes of value and 45 of JSON text: 18 MiB of text for each value, so each has two pieces.
    let unit = "é€𝄞\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}";
    let (old, new) = (unit.repeat(400_000), format!("x{}", unit.repeat(400_000)));
    client_write(&fx, "c0", vec![insert_note("n1", &old)]);
    client_write(&fx, "c1", vec![update_note("n1", &new)]);
    let count = "SELECT count(*) FROM _jobs_after_values";
    let pieces: i64 = fx.db.with_writer(move |conn| conn.query_row(count, [], |r| r.get(0))).unwrap().unwrap();
    assert_eq!(pieces, 4, "two pieces for each value");
    let context = claimed(&fx);
    // `assert!`: a failure must not print the values.
    assert!(context["record"]["title"].as_str() == Some(new.as_str()), "the record is not the new value");
    assert!(context["old"]["title"].as_str() == Some(old.as_str()), "old is not the old value");
}

/// A value whose piece numbers are not 0, 1, 2, ... has lost a piece: the claim gives no value, so the run fails closed.
#[test]
fn a_claim_gives_no_value_when_a_piece_number_is_missing() {
    let fx = open();
    fx.db.set_after_hooks(after_set(vec![("notes", Operation::Update, vec![hook(0, "fu")])]), 1);
    client_write(&fx, "c0", vec![insert_note("n1", "one")]);
    client_write(&fx, "c1", vec![update_note("n1", "two")]);
    fx.db.with_writer(|conn| conn.execute("UPDATE _jobs_after_values SET piece = 1 WHERE part = 'record'", [])).unwrap().unwrap();
    let context = claimed(&fx);
    assert!(context.get("record").is_none() && context.get("old").is_none(), "{context}");
    assert_eq!(context["hook"]["fingerprint"], "fu", "the context stays");
}

#[test]
fn an_older_after_set_does_not_replace_a_newer_one() {
    let fx = open();
    fx.db.set_after_hooks(after_set(vec![("notes", Operation::Create, vec![hook(0, "new")])]), 2);
    fx.db.set_after_hooks(after_set(vec![("notes", Operation::Create, vec![hook(0, "old"), hook(1, "old")])]), 1);
    client_write(&fx, "c1", vec![insert_note("n1", "one")]);
    let found = rows(&fx);
    assert_eq!(found.iter().map(|row| row.payload["hook"]["fingerprint"].as_str().unwrap()).collect::<Vec<_>>(), vec!["new"]);
    // The twin: a newer set replaces it.
    fx.db.set_after_hooks(after_set(vec![("notes", Operation::Create, vec![hook(0, "newer")])]), 3);
    client_write(&fx, "c2", vec![insert_note("n2", "two")]);
    let fingerprints: Vec<String> = rows(&fx)
        .iter()
        .filter(|row| row.origin.as_deref() == Some("c2"))
        .map(|row| row.payload["hook"]["fingerprint"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(fingerprints, vec!["newer"]);
}
