//! The record audit log in the data layer (design `docs/specs/2026-12-22-audit-core-design.md`, section 4): the rows of
//! the core collection `audit` that a commit writes for a registered collection, how they go out with the commit, and
//! the refusal of a commit whose changed row cannot be recorded.
//!
//! Test rules: no sleep, no time bound, no random input. Each data directory is a private (0700) tempdir.
use crate::audit_fixture;
use crate::events;
use crate::scripted;
use crate::support;

use std::sync::{Arc, Mutex};

use ferrobase_data::{
    ActorKind, AuditEntry, AuditSet, Authority, CollectionName, Commit, Database, HookError, HookTable, Op, Options, Origin, PackageName,
    Row, RowId, Schema, SqlValue, TxReply, TxRequest, User, UserId, Value, WriteError, test_id,
};
use scripted::{Script, Scripted};
use serde_json::json;

/// `demo/items`, registered with its fields `title`, `body` and `project` (the parent), not `note`. An item goes with its
/// project (`cascade`). `demo/projects` is not registered.
const DEMO: &str = r#"{"formatVersion":7,"collections":{
    "projects":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
    "items":{"fields":{
        "title":{"type":"text","required":false},
        "body":{"type":"text","required":false},
        "note":{"type":"text","required":false},
        "project":{"type":"relation","target":"projects","required":false,"onDelete":"cascade"}
    },"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

fn items() -> CollectionName {
    CollectionName::parse("demo/items").unwrap()
}

fn projects() -> CollectionName {
    CollectionName::parse("demo/projects").unwrap()
}

fn audit() -> CollectionName {
    CollectionName::parse("audit").unwrap()
}

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &audit_fixture::core_audit()).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), DEMO).unwrap()).unwrap();
    let entry = AuditEntry {
        fields: vec!["title".into(), "body".into(), "project".into()],
        redact: Vec::new(),
        parent: Some("project".into()),
        readers: ferrobase_data::AuditReaders::Rule,
    };
    schema.set_audit(AuditSet::new([(items(), entry)]));
    schema.validate().unwrap();
    schema
}

struct Fx {
    db: Database,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options {
        on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)),
        durability: ferrobase_data::Durability::Off,
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db, commits, _dir: dir }
}

fn insert(short: &str, title: &str) -> Op {
    let row: Row = [("id".to_string(), Value::Text(test_id(short))), ("title".to_string(), Value::Text(title.into()))].into();
    Op::Insert { collection: items(), row }
}

fn origin() -> Origin {
    Origin::new("audit".into(), None)
}

/// The `(op, record, _seq)` of each stored audit row, read on the writer.
fn stored(db: &Database) -> Vec<(String, String, i64)> {
    db.with_writer(|conn| {
        let mut statement = conn.prepare("SELECT op, record, _seq FROM audit ORDER BY _seq").unwrap();
        statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    })
    .unwrap()
}

/// D1: the audit row of a commit gets the commit's `_seq` from the stamping pass, and the commit's published changes
/// hold it, as a change that no hook sees (not `by_record`).
#[test]
fn the_audit_row_goes_out_with_its_commit() {
    let fx = open();
    let seq = fx.db.write_as(&Authority::Full, vec![insert("i1", "first")]).unwrap();

    assert_eq!(stored(&fx.db), [("create".to_string(), test_id("i1"), i64::try_from(seq).unwrap())]);
    let commits = fx.commits.lock().unwrap();
    let commit = commits.iter().find(|commit| commit.seq == seq).expect("the commit is published");
    let rows: Vec<(String, bool)> = commit
        .changes
        .iter()
        .filter(|change| change.collection == audit())
        .map(|change| {
            let new = change.new.as_ref().expect("a new audit row");
            (format!("{:?}|{:?}", new.get("op"), new.get("record")), change.by_record)
        })
        .collect();
    assert_eq!(rows, [(format!("{:?}|{:?}", Some(Value::Text("create".into())), Some(Value::Text(test_id("i1")))), false)]);
}

/// A database with the seed `env`, whose ids repeat at each open: the audit row of its first write has the same id each
/// time.
fn open_seeded(env: &str) -> Fx {
    events::start();
    let dir = ferrobase_testlog::private_tempdir();
    let seed = Arc::new(ferrobase_data::seed::SeedSource::new(ferrobase_data::seed::SEED_EPOCH_MS, env));
    let options = Options { clock: seed.clock(), seed: Some(seed), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db, commits: Arc::new(Mutex::new(Vec::new())), _dir: dir }
}

/// The `(id, _seq, _version)` of each stored audit row.
fn versions(db: &Database) -> Vec<(String, i64, i64)> {
    db.with_writer(|conn| {
        let mut statement = conn.prepare("SELECT id, _seq, _version FROM audit ORDER BY _seq").unwrap();
        statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    })
    .unwrap()
}

/// The audit writer gives its row the `_seq` of the commit and the `_version` that the stamping pass gives a row that a
/// raw insert made: 1, or one above a tombstone of the same id, so a client that holds the tombstone takes the row.
#[test]
fn an_audit_row_gets_the_number_of_its_commit_and_a_version_above_a_tombstone_of_its_id() {
    let first = open_seeded("audit-version");
    let seq = first.db.write_as(&Authority::Full, vec![insert("i1", "first")]).unwrap();
    let [(id, stored_seq, version)] = versions(&first.db).try_into().expect("one audit row");
    assert_eq!((stored_seq, version), (i64::try_from(seq).unwrap(), 1));

    let second = open_seeded("audit-version");
    let tombstone = id.clone();
    // The time of the tombstone is the time of the seed clock, so the retention of tombstones keeps it.
    let at = second.db.clock().now_ms();
    second
        .db
        .with_writer(move |conn| {
            conn.execute(
                "INSERT INTO _tombstones (collection, id, seq, at, version) VALUES ('audit', ?1, 0, ?2, 7)",
                rusqlite::params![tombstone, at],
            )
        })
        .unwrap()
        .unwrap();
    let seq = second.db.write_as(&Authority::Full, vec![insert("i1", "first")]).unwrap();

    assert_eq!(versions(&second.db), [(id, i64::try_from(seq).unwrap(), 8)]);
}

/// D2 (fail closed): a raw statement that changes a row of a registered collection whose stored value its field cannot
/// hold (text that is not UTF-8, written outside server code) is refused with `storage`, the log names
/// `audit_unrecordable` with the record, and nothing of the statement stays.
#[test]
fn a_change_that_the_audit_log_cannot_record_fails_the_commit() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![insert("bad-item", "first")]).unwrap();
    let id = test_id("bad-item");
    let bad = id.clone();
    // Outside server code: the capture is off, so this change is no commit.
    fx.db
        .with_writer(move |conn| conn.execute("UPDATE demo_items SET title = CAST(x'ff' AS TEXT) WHERE id = ?1", [&bad]))
        .unwrap()
        .unwrap();
    let before = stored(&fx.db);

    let refused = fx.db.sql(origin(), "UPDATE demo_items SET title = 'fixed' WHERE id = ?", &[SqlValue::Text(id.clone())]);

    assert_eq!(refused.err().map(|error| error.code), Some("storage"));
    assert_eq!(stored(&fx.db), before, "no audit row");
    let title = fx
        .db
        .with_writer(move |conn| conn.query_row("SELECT hex(title) FROM demo_items WHERE id = ?1", [&id], |r| r.get::<_, String>(0)))
        .unwrap()
        .unwrap();
    assert_eq!(title, "FF", "the statement rolled back");
    let logged = events::with_field("record", &test_id("bad-item"));
    assert!(logged.iter().any(|event| event.fields.get("code").map(String::as_str) == Some("audit_unrecordable")), "{logged:?}");
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

/// An origin with alice as the caller.
fn alice_origin(request_id: &str) -> Origin {
    Origin::new(request_id.into(), Some(alice()))
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

/// An item with all its fields; `project` is the short id of its project.
fn full_item(short: &str, title: &str, body: &str, note: &str, project: &str) -> Op {
    let row: Row = [
        ("id".to_string(), text(&test_id(short))),
        ("title".to_string(), text(title)),
        ("body".to_string(), text(body)),
        ("note".to_string(), text(note)),
        ("project".to_string(), text(&test_id(project))),
    ]
    .into();
    Op::Insert { collection: items(), row }
}

fn project(short: &str) -> Op {
    let row: Row = [("id".to_string(), text(&test_id(short))), ("name".to_string(), text(short))].into();
    Op::Insert { collection: projects(), row }
}

fn set(short: &str, field: &str, value: &str) -> Op {
    Op::Update { collection: items(), id: RowId::from(test_id(short)), set: [(field.to_string(), text(value))].into() }
}

fn remove(collection: CollectionName, short: &str) -> Op {
    Op::Delete { collection, id: RowId::from(test_id(short)) }
}

/// An audit entry holds no long value, so it never makes a row above the store limit: a write of a long audited field
/// succeeds, and its entry holds the markers with the sizes.
#[test]
fn a_large_update_of_an_audited_field_succeeds_and_its_entry_holds_markers() {
    let fx = open();
    let ten = 10 * 1_048_576;
    let (old, new) = ("o".repeat(ten), "n".repeat(ten));
    fx.db.write(&alice(), vec![insert("big", &old)]).unwrap();

    let seq = fx.db.write(&alice(), vec![set("big", "title", &new)]).expect("the update of an audited field");

    let rows = audited_at(&fx.db, seq);
    assert_eq!(rows.len(), 1, "one entry");
    let marker = serde_json::json!({ "_truncated": ten + 2 });
    assert_eq!(rows[0].changes, serde_json::json!({ "title": [marker, marker] }));
}

/// One stored audit row, with no `id` and no `at`.
#[derive(Debug, PartialEq)]
struct Audited {
    seq: i64,
    op: String,
    collection: String,
    record: String,
    parent: Option<String>,
    actor_kind: String,
    actor: Option<String>,
    changes: serde_json::Value,
}

/// Each stored audit row, in commit order, then by record.
fn audited(db: &Database) -> Vec<Audited> {
    db.with_writer(|conn| {
        let mut statement = conn
            .prepare("SELECT _seq, op, collection, record, parent, actor_kind, actor, changes FROM audit ORDER BY _seq, collection, record")
            .unwrap();
        statement
            .query_map([], |r| {
                let changes: String = r.get(7)?;
                Ok(Audited {
                    seq: r.get(0)?,
                    op: r.get(1)?,
                    collection: r.get(2)?,
                    record: r.get(3)?,
                    parent: r.get(4)?,
                    actor_kind: r.get(5)?,
                    actor: r.get(6)?,
                    changes: serde_json::from_str(&changes).unwrap(),
                })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    })
    .unwrap()
}

/// The audit rows of the commit `seq`.
fn audited_at(db: &Database, seq: u64) -> Vec<Audited> {
    let seq = i64::try_from(seq).unwrap();
    audited(db).into_iter().filter(|row| row.seq == seq).collect()
}

/// The expected audit row of the item `short` at the commit `seq`, written by the system.
fn system_row(seq: u64, op: &str, short: &str, parent: Option<&str>, changes: serde_json::Value) -> Audited {
    Audited {
        seq: i64::try_from(seq).unwrap(),
        op: op.into(),
        collection: items().to_string(),
        record: test_id(short),
        parent: parent.map(test_id),
        actor_kind: "system".into(),
        actor: None,
        changes,
    }
}

/// D3: a delete records the last value of each registered field (not `note`), and its `parent` is the old value of
/// the parent field.
#[test]
fn a_delete_records_the_last_values_and_the_old_parent() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![project("p1"), full_item("d1", "title", "body", "note", "p1")]).unwrap();

    let seq = fx.db.write_as(&Authority::Full, vec![remove(items(), "d1")]).unwrap();

    let changes = json!({ "title": ["title", null], "body": ["body", null], "project": [test_id("p1"), null] });
    assert_eq!(audited_at(&fx.db, seq), [system_row(seq, "delete", "d1", Some("p1"), changes)]);
}

/// D4: a raw SQL update of a registered field writes a row.
#[test]
fn a_raw_sql_update_writes_a_row() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![insert("r1", "old")]).unwrap();

    fx.db.sql(origin(), "UPDATE demo_items SET title = 'new' WHERE id = ?", &[SqlValue::Text(test_id("r1"))]).unwrap();

    let seq = fx.db.seq().unwrap();
    assert_eq!(audited_at(&fx.db, seq), [system_row(seq, "update", "r1", None, json!({ "title": ["old", "new"] }))]);
}

/// D5: the transaction of server code (`db.transaction` of JS) writes one row for each record at its commit, with its
/// caller as the actor: the writes of its requests merge.
#[test]
fn a_transaction_of_server_code_writes_its_rows_at_its_commit() {
    let fx = open();
    let tx =
        crate::scripted::full_transaction(&fx.db, alice_origin("audit-tx"), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap();
    for ops in [vec![insert("t1", "one")], vec![set("t1", "title", "two")]] {
        assert!(matches!(tx.request(TxRequest::Write { records: true, authority: Authority::Full, ops }), TxReply::Written(_)));
    }
    let reply = tx.request(TxRequest::Commit { key: None });
    let TxReply::Committed(seq) = reply else { panic!("the transaction commits: {reply:?}") };

    let row = Audited {
        actor_kind: "user".into(),
        actor: Some(test_id("alice")),
        ..system_row(seq, "create", "t1", None, json!({ "title": [null, "two"] }))
    };
    assert_eq!(audited(&fx.db), [row]);
}

/// D6: a system batch (`Database::system_write`) writes a row, with the system as the actor.
#[test]
fn a_system_batch_writes_a_row() {
    let fx = open();

    let (seq, ()) = fx.db.system_write(vec![insert("s1", "made")], |_| Ok(())).unwrap();

    assert_eq!(audited(&fx.db), [system_row(seq, "create", "s1", None, json!({ "title": [null, "made"] }))]);
}

/// D7: the delete of a project deletes its items by the foreign key (`cascade`): each item gets a delete row with the
/// project as its parent. The project is not registered: it gets no row.
#[test]
fn a_cascaded_delete_writes_a_row_for_each_record() {
    let fx = open();
    fx.db
        .write_as(&Authority::Full, vec![project("p1"), full_item("c1", "one", "a", "x", "p1"), full_item("c2", "two", "b", "y", "p1")])
        .unwrap();

    let seq = fx.db.write_as(&Authority::Full, vec![remove(projects(), "p1")]).unwrap();

    let parent = test_id("p1");
    let mut expected = vec![
        system_row(seq, "delete", "c1", Some("p1"), json!({ "title": ["one", null], "body": ["a", null], "project": [parent, null] })),
        system_row(seq, "delete", "c2", Some("p1"), json!({ "title": ["two", null], "body": ["b", null], "project": [parent, null] })),
    ];
    expected.sort_by(|a, b| a.record.cmp(&b.record));
    assert_eq!(audited_at(&fx.db, seq), expected);
}

/// D8: two updates of one record in one batch write one row: the old value of the first, the new value of the last.
#[test]
fn two_updates_of_one_record_in_one_batch_write_one_row() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![insert("u1", "a")]).unwrap();

    let seq = fx.db.write_as(&Authority::Full, vec![set("u1", "title", "b"), set("u1", "title", "c")]).unwrap();

    assert_eq!(audited_at(&fx.db, seq), [system_row(seq, "update", "u1", None, json!({ "title": ["a", "c"] }))]);
}

/// D9: an item that one batch creates and deletes gets no row. The batch also creates a project, so that it commits.
#[test]
fn a_create_and_a_delete_in_one_batch_write_no_row() {
    let fx = open();
    let before = fx.db.seq().unwrap();

    let seq = fx.db.write_as(&Authority::Full, vec![insert("x1", "gone"), remove(items(), "x1"), project("p9")]).unwrap();

    assert_eq!(seq, before + 1, "the batch commits");
    assert_eq!(audited(&fx.db), []);
}

/// D10: an update of a field that is not registered (`note`) writes no row; the update commits.
#[test]
fn an_update_of_an_unregistered_field_only_writes_no_row() {
    let fx = open();
    let made = fx.db.write_as(&Authority::Full, vec![insert("n1", "kept")]).unwrap();

    let seq = fx.db.write_as(&Authority::Full, vec![set("n1", "note", "changed")]).unwrap();

    assert_eq!(seq, made + 1, "the update commits");
    assert_eq!(audited(&fx.db), [system_row(made, "create", "n1", None, json!({ "title": [null, "kept"] }))], "the create only");
}

/// D11: a batch whose `beforeCommit` hook writes and then rejects rolls back: no row of the batch or of the hook.
#[test]
fn a_batch_that_a_hook_rejects_writes_no_row() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![insert("k1", "kept")]).unwrap();
    let before = audited(&fx.db);
    // The hook runs on the writer thread: it keeps the reply of its write, and the test asserts it after the write.
    let replies = Arc::new(Mutex::new(Vec::new()));
    let kept = replies.clone();
    let hook: Script = Arc::new(move |_, tx, session, _| {
        let reply =
            tx.serve(TxRequest::Write { records: true, authority: Authority::Full, ops: vec![set("k1", "title", "hook")] }, session);
        kept.lock().unwrap().push(matches!(reply, TxReply::Written(_)));
        Err(HookError::Rejected { reason: "no".into(), message: "no".into(), field: None })
    });
    let table = HookTable { before_commit: vec![(0, items())], ..HookTable::default() };
    let (session, seen) = Scripted::boxed(table, vec![hook]);

    let error = fx
        .db
        .write_keyed_with(&Authority::User(alice()), alice_origin("rejected"), None, vec![insert("h1", "new")], Some(session))
        .unwrap_err();

    assert_eq!((error.code(), seen.count()), ("rejected", 1), "{error}");
    assert_eq!(*replies.lock().unwrap(), [true], "the hook's write was written");
    assert_eq!(audited(&fx.db), before, "no row");
    assert!(fx.db.get_record(&Authority::Full, &items(), &RowId::from(test_id("h1"))).unwrap().is_none(), "the batch rolled back");
    let k1 = fx.db.get_record(&Authority::Full, &items(), &RowId::from(test_id("k1"))).unwrap().expect("k1 stays");
    assert_eq!(k1.get("title"), Some(&text("kept")), "the hook's update rolled back");
}

/// D14: a batch whose commit fails after its audit rows are written (a deferred foreign key, checked at `COMMIT`)
/// leaves no audit row and no record: the rows are in the transaction of the change.
#[test]
fn a_commit_that_fails_after_the_audit_rows_leaves_no_row() {
    let fx = open();
    fx.db.write_as(&Authority::Full, vec![insert("g1", "guarded")]).unwrap();
    // A private table (not a collection: not captured) whose deferred foreign key points to `g1`. The schema has no
    // option for a deferred foreign key, so the test writes this one static table.
    const GUARD: &str = r#"CREATE TABLE "_guard" (
        "item" TEXT NOT NULL REFERENCES "demo_items"("id") ON DELETE NO ACTION DEFERRABLE INITIALLY DEFERRED
    ) STRICT;"#;
    let guarded = test_id("g1");
    fx.db
        .with_writer(move |conn| {
            conn.execute_batch(GUARD)?;
            conn.execute("INSERT INTO _guard (item) VALUES (?1)", [&guarded])
        })
        .unwrap()
        .unwrap();
    let before = audited(&fx.db);
    let seq = fx.db.seq().unwrap();

    // Both changes write audit rows; the delete of `g1` fails the deferred foreign key at the commit.
    let error = fx.db.write_as(&Authority::Full, vec![insert("g2", "new"), remove(items(), "g1")]).unwrap_err();

    assert_eq!(error.code(), "storage", "{error}");
    assert!(error.to_string().contains("FOREIGN KEY"), "the commit fails on the foreign key: {error}");
    assert_eq!(fx.db.seq().unwrap(), seq, "no commit");
    assert_eq!(audited(&fx.db), before, "no audit row");
    assert!(fx.db.get_record(&Authority::Full, &items(), &RowId::from(test_id("g2"))).unwrap().is_none(), "no new record");
    assert!(fx.db.get_record(&Authority::Full, &items(), &RowId::from(test_id("g1"))).unwrap().is_some(), "g1 stays");
}

/// D12: a value whose JSON text is longer than 1 KiB is stored as its size in bytes; a value of exactly 1 KiB is kept.
#[test]
fn a_value_over_one_kib_is_stored_as_its_size() {
    let fx = open();
    // The JSON text of a string is the string and its two quotes.
    let kept = "k".repeat(1024 - 2);
    let long = "l".repeat(1025 - 2);
    assert_eq!((serde_json::to_string(&kept).unwrap().len(), serde_json::to_string(&long).unwrap().len()), (1024, 1025));
    let row: Row = [("id".to_string(), text(&test_id("v1"))), ("title".to_string(), text(&kept)), ("body".to_string(), text(&long))].into();

    let seq = fx.db.write_as(&Authority::Full, vec![Op::Insert { collection: items(), row }]).unwrap();

    let changes = json!({ "title": [null, kept], "body": [null, { "_truncated": 1025 }] });
    assert_eq!(audited(&fx.db), [system_row(seq, "create", "v1", None, changes)]);
}

/// D13: a write of a collection that is not registered writes no row; it commits.
#[test]
fn a_write_of_an_unregistered_collection_writes_no_row() {
    let fx = open();
    let before = fx.db.seq().unwrap();

    let seq = fx.db.write_as(&Authority::Full, vec![project("p1")]).unwrap();

    assert_eq!(seq, before + 1, "the write commits");
    assert_eq!(audited(&fx.db), []);
}

/// The `users` table of the actor check, as the core has its three columns that the check reads: each `(short id,
/// disabled, deleted)` of `users` is one row. The fixture has no auth crate, so the test makes this one static table.
fn with_users(db: &Database, users: &[(&str, bool, bool)]) {
    let rows: Vec<(String, bool, bool)> = users.iter().map(|(short, disabled, deleted)| (test_id(short), *disabled, *deleted)).collect();
    db.with_writer(move |conn| {
        conn.execute_batch(
            "CREATE TABLE users (id TEXT PRIMARY KEY, disabled INTEGER NOT NULL DEFAULT 0, deleted INTEGER NOT NULL DEFAULT 0) STRICT;",
        )?;
        for (id, disabled, deleted) in &rows {
            conn.execute("INSERT INTO users (id, disabled, deleted) VALUES (?1, ?2, ?3)", rusqlite::params![id, disabled, deleted])?;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .unwrap()
    .unwrap();
}

/// An origin with no caller, of the actor kind `kind`, that names `actor`.
fn origin_of(kind: ActorKind, caller: Option<User>, actor: Option<&str>) -> Origin {
    Origin { kind, actor: actor.map(|short| UserId::from(test_id(short))), ..Origin::new("audit-actor".into(), caller) }
}

/// D15 (Task 3): a write of a job run (the origin of kind `job`, no caller) records `job` and no actor; a raw statement
/// of a job run too.
#[test]
fn a_write_of_a_job_records_the_kind_job() {
    let fx = open();

    let written =
        fx.db.write_keyed_with(&Authority::Full, origin_of(ActorKind::Job, None, None), None, vec![insert("j1", "a")], None).unwrap();
    fx.db
        .sql(origin_of(ActorKind::Job, None, None), "UPDATE demo_items SET title = 'b' WHERE id = ?", &[SqlValue::Text(test_id("j1"))])
        .unwrap();
    let raw = fx.db.seq().unwrap();

    let job = |row: Audited| Audited { actor_kind: "job".into(), ..row };
    assert_eq!(
        audited(&fx.db),
        [
            job(system_row(written.seq, "create", "j1", None, json!({ "title": [null, "a"] }))),
            job(system_row(raw, "update", "j1", None, json!({ "title": ["a", "b"] }))),
        ]
    );
}

/// D16 (Task 3): a system write of the control socket (`system_write_as` with `cli`, as each auth op of `Actor::Cli`)
/// records `cli` and no actor; `system_write_checked_as` too.
#[test]
fn a_system_write_of_the_control_socket_records_the_kind_cli() {
    let fx = open();

    let (made, ()) = fx.db.system_write_as(ActorKind::Cli, vec![insert("c1", "a")], |_| Ok(())).unwrap();
    let (changed, ()) = fx.db.system_write_checked_as(ActorKind::Cli, |_| Ok(()), vec![set("c1", "title", "b")], |_| Ok(())).unwrap();

    let cli = |row: Audited| Audited { actor_kind: "cli".into(), ..row };
    assert_eq!(
        audited(&fx.db),
        [
            cli(system_row(made, "create", "c1", None, json!({ "title": [null, "a"] }))),
            cli(system_row(changed, "update", "c1", None, json!({ "title": ["a", "b"] }))),
        ]
    );
}

/// D16b (plan small-fixes-6, Task 3): a system write that a signed-in user caused (`system_write_checked_by` with
/// `Some(alice)`, as an admin route) has alice as the caller of its commit, and its audit rows record the kind `user`
/// with her id, in place of the kind that it is given. The twin with `None` keeps no caller and the kind `system`.
#[test]
fn a_system_write_that_a_user_caused_records_that_user() {
    let fx = open();

    let (by, ()) =
        fx.db.system_write_checked_by(ActorKind::System, Some(alice()), |_| Ok(()), vec![insert("u1", "a")], |_| Ok(())).unwrap();
    let (plain, ()) =
        fx.db.system_write_checked_by(ActorKind::System, None, |_| Ok(()), vec![set("u1", "title", "b")], |_| Ok(())).unwrap();

    let by_alice = |row: Audited| Audited { actor_kind: "user".into(), actor: Some(test_id("alice")), ..row };
    assert_eq!(
        audited(&fx.db),
        [
            by_alice(system_row(by, "create", "u1", None, json!({ "title": [null, "a"] }))),
            system_row(plain, "update", "u1", None, json!({ "title": ["a", "b"] })),
        ]
    );
    let callers: Vec<(u64, Option<User>)> =
        fx.commits.lock().unwrap().iter().filter(|c| [by, plain].contains(&c.seq)).map(|c| (c.seq, c.origin.caller.clone())).collect();
    assert_eq!(callers, [(by, Some(alice())), (plain, None)]);
}

/// D17 (Task 3): a write that names an enabled user as its actor (`Origin::actor`) records that user, also when it has
/// another caller (the named actor wins) and on a raw statement. Its authority stays full.
#[test]
fn a_named_actor_is_recorded_in_place_of_the_caller() {
    let fx = open();
    with_users(&fx.db, &[("alice", false, false), ("bob", false, false)]);
    let bob = ferrobase_data::test_user(test_id("bob"), "member");

    let written = fx
        .db
        .write_keyed_with(&Authority::Full, origin_of(ActorKind::System, Some(bob), Some("alice")), None, vec![insert("n1", "a")], None)
        .unwrap();
    let named = origin_of(ActorKind::Job, None, Some("alice"));
    fx.db.sql(named, "UPDATE demo_items SET title = 'b' WHERE id = ?", &[SqlValue::Text(test_id("n1"))]).unwrap();
    let raw = fx.db.seq().unwrap();

    let by_alice = |row: Audited| Audited { actor_kind: "user".into(), actor: Some(test_id("alice")), ..row };
    assert_eq!(
        audited(&fx.db),
        [
            by_alice(system_row(written.seq, "create", "n1", None, json!({ "title": [null, "a"] }))),
            by_alice(system_row(raw, "update", "n1", None, json!({ "title": ["a", "b"] }))),
        ]
    );
}

/// D18 (Task 3): a write that names an actor with no `users` row, or a disabled one, is refused with `unknown_actor`:
/// no audit row, no record, no commit.
#[test]
fn a_write_that_names_an_unknown_or_disabled_actor_is_refused() {
    let fx = open();
    with_users(&fx.db, &[("carol", true, false)]);
    let seq = fx.db.seq().unwrap();

    for (actor, short) in [("nobody", "u1"), ("carol", "u2")] {
        let origin = origin_of(ActorKind::System, None, Some(actor));
        let error = fx.db.write_keyed_with(&Authority::Full, origin, None, vec![insert(short, "a")], None).unwrap_err();

        assert_eq!(error.code(), "unknown_actor", "{actor}: {error}");
        assert!(fx.db.get_record(&Authority::Full, &items(), &RowId::from(test_id(short))).unwrap().is_none(), "{actor}: no record");
    }
    assert_eq!(fx.db.seq().unwrap(), seq, "no commit");
    assert_eq!(audited(&fx.db), [], "no audit row");
}

/// A deleted user cannot be the actor (design 4.3, lane user-deleted-state): a write that names a `users` row with
/// `deleted = true` is refused with `unknown_actor`, also when the row is not disabled. The whole write rolls back: no
/// record of its two ops, no audit row, no commit. The same write that names an enabled user commits.
#[test]
fn a_write_that_names_a_deleted_actor_is_refused() {
    let fx = open();
    with_users(&fx.db, &[("dave", false, true), ("alice", false, false)]);
    let seq = fx.db.seq().unwrap();

    let origin = origin_of(ActorKind::System, None, Some("dave"));
    let refused = fx.db.write_keyed_with(&Authority::Full, origin, None, vec![insert("d1", "a"), insert("d2", "b")], None);

    assert_eq!(refused.as_ref().err().map(WriteError::code), Some("unknown_actor"), "{refused:?}");
    for short in ["d1", "d2"] {
        assert!(fx.db.get_record(&Authority::Full, &items(), &RowId::from(test_id(short))).unwrap().is_none(), "{short}: no record");
    }
    assert_eq!(fx.db.seq().unwrap(), seq, "no commit");
    assert_eq!(audited(&fx.db), [], "no audit row");
    let origin = origin_of(ActorKind::System, None, Some("alice"));
    fx.db.write_keyed_with(&Authority::Full, origin, None, vec![insert("a1", "a")], None).expect("an enabled user is an actor");
}
