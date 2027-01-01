//! The database: rules, writes, hooks, `with_writer`, and the change feed.
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};

use ferrobase_data::{
    AggregateFn, AggregateQuery, Authority, Collection, CollectionName, Commit, Database, Expr, Field, FieldType, HookError, Measure, Op,
    Options, PackageName, QueryError, Row, Rules, Scalar, Schema, Snapshot, TimeoutKind, User, Value, WriteError, test_id,
};

use crate::before;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        },
        "scores": {
            "fields": {
                "points": { "type": "int", "required": true },
                "ratio": { "type": "real", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn scores() -> CollectionName {
    CollectionName::parse("notes/scores").unwrap()
}

const MIGRATION: &str = "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, title TEXT NOT NULL, private INTEGER NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0); CREATE TABLE notes_scores (id TEXT PRIMARY KEY, points INTEGER NOT NULL, ratio REAL NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0);";

/// Runs `sql` on the writer connection, as the migration runner does (the runner is in
/// `ferrobase-migrate`, which depends on this crate).
fn create_tables(db: &Database, sql: &str) {
    let sql = sql.to_string();
    db.with_writer(move |conn| conn.execute_batch(&sql)).unwrap().unwrap();
}

/// A database in `dir` with the notes and scores tables.
pub fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    create_tables(&db, MIGRATION);
    db
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

#[test]
fn a_new_database_has_no_rows_and_sequence_zero() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let snapshot = db.query(&alice(), &notes(), None).unwrap();
    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.seq, 0);
    assert_eq!(db.seq().unwrap(), 0);
}

#[test]
fn a_query_on_an_unknown_collection_fails_with_its_name() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let nope = CollectionName::parse("notes/nope").unwrap();
    assert!(matches!(db.query(&alice(), &nope, None), Err(QueryError::UnknownCollection(name)) if name == nope));
}

#[test]
fn a_filter_cannot_use_a_user_value_or_an_unknown_field() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let with_user = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::User("id".into())));
    assert!(matches!(db.query(&alice(), &notes(), Some(&with_user)), Err(QueryError::InvalidExpression(_))));
    let unknown = Expr::Eq(Box::new(Expr::Field("nope".into())), Box::new(Expr::Value(Scalar::Int(1))));
    assert!(matches!(db.query(&alice(), &notes(), Some(&unknown)), Err(QueryError::InvalidExpression(_))));
}

#[test]
fn a_schema_with_a_bad_name_or_a_rule_on_an_unknown_field_is_refused() {
    let compiled = |name: &str, read: &str| {
        format!(
            r#"{{"formatVersion":7,"collections":{{"{name}":{{"fields":{{}},"indexes":[],"rules":{{"read":{read},"create":null,"update":null,"delete":null}}}}}}}}"#
        )
    };
    let package = PackageName::parse("notes").unwrap();
    assert!(Schema::from_compiled(&package, &compiled("Notes; DROP", "null")).is_err());
    assert!(Schema::from_compiled(&package, &compiled("notes", r#"{"nope":{"_eq":1}}"#)).is_err());
    assert!(Schema::from_compiled(&package, &compiled("notes", "null")).is_ok());
}

#[test]
fn the_read_rule_hides_rows_and_the_filter_narrows_them() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    // Seeded through a second connection: Task 4 adds the write path.
    let conn = ferrobase_data::connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    for (id, title, private, owner) in [("1", "mine", 1, "alice"), ("2", "hers", 1, "bob"), ("3", "open", 0, "bob")] {
        conn.execute(
            "INSERT INTO notes_notes (id, title, private, owner) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![test_id(id), title, private, test_id(owner)],
        )
        .unwrap();
    }
    let ids = |snapshot: &Snapshot| -> Vec<Value> { snapshot.rows.iter().map(|r| r["id"].clone()).collect() };
    let all = db.query(&alice(), &notes(), None).unwrap();
    assert_eq!(ids(&all), vec![Value::Text(test_id("1")), Value::Text(test_id("3"))]);
    let only_bob = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::Value(Scalar::Text(test_id("bob")))));
    let snapshot = db.query(&alice(), &notes(), Some(&only_bob)).unwrap();
    assert_eq!(ids(&snapshot), vec![Value::Text(test_id("3"))]);
    assert_eq!(snapshot.rows[0]["private"], Value::Bool(false));
    assert_eq!(snapshot.rows[0]["_version"], Value::Int(1));
}

fn hand_built(collection: &str, field: &str) -> Schema {
    let text =
        Field { field_type: FieldType::Text, required: true, default: None, read: None, write: None, derived: false, max_bytes: None };
    let fields = BTreeMap::from([("id".to_string(), text.clone()), (field.to_string(), text)]);
    let name = CollectionName::parse(collection).unwrap();
    let mut schema = Schema::default();
    schema.collections.insert(name, Collection { fields, indexes: Vec::new(), rules: Rules::default(), search: None });
    schema
}

#[test]
fn open_refuses_a_data_directory_whose_tombstone_table_has_the_old_shape() {
    // A data directory of an older binary: `_tombstones` has no `version` column. `CREATE TABLE IF NOT EXISTS`
    // keeps such a table, and every delete would then fail. The open refuses it and names the cure.
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let conn = ferrobase_data::connection::open(data.join("data.sqlite")).unwrap();
    conn.execute_batch(
        "CREATE TABLE _tombstones (
             collection TEXT NOT NULL, id TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL,
             PRIMARY KEY (collection, id)
         ) STRICT, WITHOUT ROWID;",
    )
    .unwrap();
    drop(conn);
    let files = |data: &std::path::Path| -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(data)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name().to_string_lossy().into_owned(), std::fs::read(entry.path()).unwrap())
            })
            .collect()
    };
    let before = files(&data);
    let error = Database::open(&data, schema(), Options::default()).err().expect("the open must fail");
    assert!(matches!(error, ferrobase_data::OpenError::OldDataDirectory { .. }), "{error:?}");
    // The refused directory is not changed: the check runs before any write.
    assert!(files(&data) == before, "the open changed the refused directory: {:?}", files(&data).keys().collect::<Vec<_>>());
    let message = error.to_string();
    assert!(message.contains("_tombstones"), "{message}");
    assert!(message.contains("version"), "{message}");
    assert!(message.contains("new data directory"), "{message}");
}

#[test]
fn open_refuses_a_hand_built_schema_with_a_bad_name() {
    let dir = ferrobase_testlog::private_tempdir();
    let bad_address = "notes\"; DROP TABLE x; --";
    let error = CollectionName::parse(bad_address).unwrap_err();
    assert!(error.to_string().contains(bad_address), "{error}");
    let keyword = "notes/select";
    let error = Database::open(&dir.path().join("a"), hand_built(keyword, "title"), Options::default()).err().unwrap();
    assert!(error.to_string().contains(keyword), "{error}");
    let bad_field = "ti\"tle";
    let error = Database::open(&dir.path().join("b"), hand_built("notes/notes", bad_field), Options::default()).err().unwrap();
    assert!(error.to_string().contains(bad_field), "{error}");
}

#[test]
fn merge_refuses_an_invalid_collection() {
    let mut schema = Schema::default();
    assert!(schema.merge(hand_built("notes/table", "title")).is_err());
    assert!(schema.collections.is_empty());
}

#[test]
fn a_collection_with_no_read_rule_gives_no_rows() {
    let dir = ferrobase_testlog::private_tempdir();
    let compiled = r#"{"formatVersion":7,"collections":{"secrets":{"fields":{"body":{"type":"text","required":true}},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
    let schema = Schema::from_compiled(&PackageName::parse("vault").unwrap(), compiled).unwrap();
    let secrets = CollectionName::parse("vault/secrets").unwrap();
    let db = Database::open(&dir.path().join("data"), schema, Options::default()).unwrap();
    create_tables(
        &db,
        "CREATE TABLE vault_secrets (id TEXT PRIMARY KEY, body TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0);",
    );
    let conn = ferrobase_data::connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    conn.execute("INSERT INTO vault_secrets (id, body) VALUES (?1, 'x')", [test_id("1")]).unwrap();
    assert!(db.query(&alice(), &secrets, None).unwrap().rows.is_empty());
    let filter = Expr::Eq(Box::new(Expr::Field("id".into())), Box::new(Expr::Value(Scalar::Text(test_id("1")))));
    assert!(db.query(&alice(), &secrets, Some(&filter)).unwrap().rows.is_empty());
}

fn note(id: &str, title: &str, private: bool, owner: &str) -> Row {
    [
        ("id", Value::Text(id.into())),
        ("title", Value::Text(title.into())),
        ("private", Value::Bool(private)),
        ("owner", Value::Text(owner.into())),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn insert(id: &str, title: &str, private: bool, owner: &str) -> Op {
    Op::Insert { collection: notes(), row: note(id, title, private, owner) }
}

fn bob() -> User {
    ferrobase_data::test_user(test_id("bob"), "member")
}

/// Opens a database that records each commit.
fn open_recording(dir: &Path) -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)), ..Options::default() };
    let db = Database::open(&dir.join("data"), schema(), options).unwrap();
    create_tables(&db, MIGRATION);
    (db, commits)
}

#[test]
fn an_insert_is_stored_and_gets_sequence_one_and_one_change() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    assert_eq!(db.write(&alice(), vec![insert(&test_id("n1"), "First", false, &test_id("alice"))]).unwrap(), 1);
    let snapshot = db.query(&alice(), &notes(), None).unwrap();
    assert_eq!(snapshot.seq, 1);
    assert_eq!(snapshot.rows.len(), 1);
    assert_eq!(snapshot.rows[0]["title"], Value::Text("First".into()));
    assert_eq!(snapshot.rows[0]["private"], Value::Bool(false));
    assert_eq!(snapshot.rows[0]["_version"], Value::Int(1));
    let commits = commits.lock().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].seq, 1);
    assert!(commits[0].changes[0].old == ferrobase_data::OldRow::Absent);
    assert_eq!(commits[0].changes[0].new.as_ref().unwrap()["id"], Value::Text(test_id("n1")));
}

#[test]
fn the_create_rule_denies_a_row_for_another_owner() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let error = db.write(&alice(), vec![insert(&test_id("n1"), "Not mine", false, &test_id("bob"))]).unwrap_err();
    assert_eq!(error.code(), "rule_denied");
}

#[test]
fn the_read_rule_hides_a_private_note_from_another_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.write(
        &alice(),
        vec![insert(&test_id("n1"), "Public", false, &test_id("alice")), insert(&test_id("n2"), "Secret", true, &test_id("alice"))],
    )
    .unwrap();
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows.len(), 2);
    let for_bob = db.query(&bob(), &notes(), None).unwrap().rows;
    assert_eq!(for_bob.len(), 1);
    assert_eq!(for_bob[0]["id"], Value::Text(test_id("n1")));
}

#[test]
fn an_update_changes_the_row_raises_the_version_and_reports_old_and_new() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    db.write(&alice(), vec![insert(&test_id("n1"), "First", false, &test_id("alice"))]).unwrap();
    let set: Row = [("private".to_string(), Value::Bool(true))].into();
    assert_eq!(db.write(&alice(), vec![Op::Update { collection: notes(), id: test_id("n1").into(), set }]).unwrap(), 2);
    let change = &commits.lock().unwrap()[1].changes[0];
    assert_eq!(change.old.row().unwrap()["private"], Value::Bool(false));
    assert_eq!(change.new.as_ref().unwrap()["private"], Value::Bool(true));
    assert_eq!(change.new.as_ref().unwrap()["_version"], Value::Int(2));
}

#[test]
fn another_user_cannot_update_or_delete_and_a_missing_row_is_not_found() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.write(&alice(), vec![insert(&test_id("n1"), "First", false, &test_id("alice"))]).unwrap();
    let delete = Op::Delete { collection: notes(), id: test_id("n1").into() };
    assert_eq!(db.write(&bob(), vec![delete]).unwrap_err().code(), "rule_denied");
    let missing = Op::Delete { collection: notes(), id: test_id("nope").into() };
    assert_eq!(db.write(&alice(), vec![missing]).unwrap_err().code(), "not_found");
}

/// Review Focus 1.
#[test]
fn a_batch_with_a_failing_second_operation_stores_nothing() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    let error = db
        .write(
            &alice(),
            vec![insert(&test_id("n1"), "Good", false, &test_id("alice")), insert(&test_id("n2"), "Bad", false, &test_id("bob"))],
        )
        .unwrap_err();
    assert_eq!(error.code(), "rule_denied");
    let snapshot = db.query(&alice(), &notes(), None).unwrap();
    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.seq, 0);
    assert!(commits.lock().unwrap().is_empty());
    assert_eq!(
        db.write(&alice(), vec![insert(&test_id("n1"), "Good", false, &test_id("alice"))]).unwrap(),
        1,
        "the sequence number did not move"
    );
}

#[test]
fn a_duplicate_id_is_a_conflict_and_a_wrong_type_or_unknown_field_is_an_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.write(&alice(), vec![insert(&test_id("n1"), "First", false, &test_id("alice"))]).unwrap();
    assert_eq!(db.write(&alice(), vec![insert(&test_id("n1"), "Again", false, &test_id("alice"))]).unwrap_err().code(), "conflict");
    let mut wrong_type = note(&test_id("n2"), "x", false, &test_id("alice"));
    wrong_type.insert("title".into(), Value::Int(5));
    let error = db.write(&alice(), vec![Op::Insert { collection: notes(), row: wrong_type }]).unwrap_err();
    assert_eq!(error.code(), "invalid_row");
    assert!(error.to_string().contains("title"), "{error}");
    let mut unknown = note(&test_id("n3"), "x", false, &test_id("alice"));
    unknown.insert("nope".into(), Value::Int(5));
    assert_eq!(db.write(&alice(), vec![Op::Insert { collection: notes(), row: unknown }]).unwrap_err().code(), "invalid_row");
}

/// Review Focus 4.
#[test]
fn a_title_with_quotes_sql_text_and_emoji_is_stored_as_written() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let title = "Robert'); DROP TABLE notes;-- \"quoted\" 🚀 é";
    db.write(&alice(), vec![insert(&test_id("n1"), title, false, &test_id("alice"))]).unwrap();
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows[0]["title"], Value::Text(title.into()));
}

/// The `before` hook of the tests: it trims the title and refuses an empty one.
fn trim_or_reject(mut row: Row) -> Result<Row, HookError> {
    let Some(Value::Text(title)) = row.get("title").cloned() else { return Ok(row) };
    if title.trim().is_empty() {
        return Err(before::rejected("A note needs a title"));
    }
    row.insert("title".into(), Value::Text(title.trim().to_string()));
    Ok(row)
}

/// A write of `alice` with `hook` as the `before` hook of notes and scores.
fn hooked(db: &Database, ops: Vec<Op>, hook: impl FnMut(Row) -> Result<Row, HookError> + Send + 'static) -> Result<u64, WriteError> {
    before::write(db, &alice(), None, &[notes(), scores()], ops, Box::new(hook))
}

#[test]
fn a_hook_can_change_the_row_or_reject_the_write() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_recording(dir.path());
    hooked(&db, vec![insert(&test_id("n1"), "  padded  ", false, &test_id("alice"))], trim_or_reject).unwrap();
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows[0]["title"], Value::Text("padded".into()));
    let error = hooked(&db, vec![insert(&test_id("n2"), "   ", false, &test_id("alice"))], trim_or_reject).unwrap_err();
    assert_eq!(error.code(), "rejected");
    assert!(matches!(error, WriteError::Rejected { message, .. } if message == "A note needs a title"));
}

#[test]
fn a_hooks_result_is_stored_with_no_second_rule_check() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_recording(dir.path());
    // A hook is full-trust server code (the overall design, "Packages: full trust"): the rule runs on the
    // client's row before the hook, and the hook's result is stored. The test fixes this behaviour.
    let steal = |mut row: Row| {
        row.insert("owner".into(), Value::Text(test_id("bob")));
        Ok(row)
    };
    hooked(&db, vec![insert(&test_id("n1"), "x", false, &test_id("alice"))], steal).unwrap();
    assert_eq!(db.query(&bob(), &notes(), None).unwrap().rows[0]["owner"], Value::Text(test_id("bob")));
}

/// A table rebuild that copies 10 rows, as a migration does it, through `with_writer`: capture is off
/// for the closure, so it makes no commit, does not move the sequence number, and leaves nothing for
/// the next commit.
#[test]
fn with_writer_makes_no_change_event_and_does_not_move_the_sequence_number() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    let rows: Vec<Op> = (0..10).map(|n| insert(&test_id(&format!("n{n}")), "x", false, &test_id("alice"))).collect();
    assert_eq!(db.write(&alice(), rows).unwrap(), 1);
    let copied = db
        .with_writer(|conn| {
            conn.execute_batch(
                "CREATE TABLE _new_notes (id TEXT PRIMARY KEY, title TEXT NOT NULL, private INTEGER NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0);
                 INSERT INTO _new_notes SELECT id, title, private, owner, _version, _seq FROM notes_notes;
                 DROP TABLE notes_notes;
                 ALTER TABLE _new_notes RENAME TO notes_notes;",
            )
            .unwrap();
            conn.query_row("SELECT count(*) FROM notes_notes", [], |r| r.get::<_, i64>(0)).unwrap()
        })
        .unwrap();
    assert_eq!(copied, 10);
    assert_eq!(db.seq().unwrap(), 1);
    assert_eq!(commits.lock().unwrap().len(), 1, "the copy made no commit");
    assert_eq!(db.write(&alice(), vec![insert(&test_id("n10"), "First", false, &test_id("alice"))]).unwrap(), 2);
    let commits = commits.lock().unwrap();
    assert_eq!(commits.len(), 2);
    assert_eq!(ids(&commits[1]), vec![Value::Text(test_id("n10"))], "the copy's inserts did not leak into the next commit");
}

#[test]
fn a_panic_in_with_writer_is_an_error_and_the_writer_keeps_running_with_capture_on() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    let error = db.with_writer(|_| -> () { panic!("boom in the closure") }).unwrap_err();
    assert!(error.to_string().contains("boom in the closure"), "{error}");
    assert_eq!(db.write(&alice(), vec![insert(&test_id("n1"), "x", false, &test_id("alice"))]).unwrap(), 1);
    assert_eq!(ids(&commits.lock().unwrap()[0]), vec![Value::Text(test_id("n1"))], "capture is on again");
}

#[test]
fn a_delete_reports_the_old_row_and_a_batch_keeps_the_order_of_its_changes() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    db.write(
        &alice(),
        vec![insert(&test_id("n2"), "Second", false, &test_id("alice")), insert(&test_id("n1"), "First", false, &test_id("alice"))],
    )
    .unwrap();
    db.write(&alice(), vec![Op::Delete { collection: notes(), id: test_id("n1").into() }]).unwrap();
    assert!(db.query(&alice(), &notes(), None).unwrap().rows.iter().all(|r| r["id"] != Value::Text(test_id("n1"))));
    let commits = commits.lock().unwrap();
    let ids: Vec<_> = commits[0].changes.iter().map(|c| c.new.as_ref().unwrap()["id"].clone()).collect();
    assert_eq!(ids, vec![Value::Text(test_id("n2")), Value::Text(test_id("n1"))]);
    let deleted = &commits[1].changes[0];
    assert!(deleted.new.is_none());
    assert_eq!(deleted.old.row().unwrap()["id"], Value::Text(test_id("n1")));
}

fn ids(commit: &Commit) -> Vec<Value> {
    commit.changes.iter().map(|c| c.new.as_ref().unwrap()["id"].clone()).collect()
}

#[test]
fn a_panicking_on_commit_does_not_change_the_reply_or_stop_the_writer() {
    let dir = ferrobase_testlog::private_tempdir();
    let calls = Arc::new(Mutex::new(0));
    let counter = calls.clone();
    let options = Options {
        on_commit: Box::new(move |_| {
            let mut n = counter.lock().unwrap();
            *n += 1;
            if *n == 1 {
                drop(n);
                panic!("listener failed");
            }
        }),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    create_tables(&db, MIGRATION);
    assert_eq!(db.write(&alice(), vec![insert(&test_id("n1"), "x", false, &test_id("alice"))]).unwrap(), 1);
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows.len(), 1);
    assert_eq!(db.write(&alice(), vec![insert(&test_id("n2"), "y", false, &test_id("alice"))]).unwrap(), 2);
}

#[test]
fn a_null_for_a_not_null_column_is_an_invalid_row_that_names_the_column() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let mut row = note(&test_id("n1"), "x", false, &test_id("alice"));
    row.insert("title".into(), Value::Null);
    let error = db.write(&alice(), vec![Op::Insert { collection: notes(), row }]).unwrap_err();
    assert_eq!(error.code(), "invalid_row");
    assert!(error.to_string().contains("title"), "{error}");
}

#[test]
fn the_create_rule_runs_before_the_type_check() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let mut row = note(&test_id("n1"), "x", false, &test_id("bob"));
    row.insert("title".into(), Value::Int(5));
    let error = db.write(&alice(), vec![Op::Insert { collection: notes(), row }]).unwrap_err();
    assert_eq!(error.code(), "rule_denied");
}

#[test]
fn an_update_cannot_give_a_row_to_another_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.write(&alice(), vec![insert(&test_id("n1"), "First", false, &test_id("alice"))]).unwrap();
    let set: Row = [("owner".to_string(), Value::Text(test_id("bob")))].into();
    let error = db.write(&alice(), vec![Op::Update { collection: notes(), id: test_id("n1").into(), set }]).unwrap_err();
    assert_eq!(error.code(), "rule_denied");
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows[0]["owner"], Value::Text(test_id("alice")));
}

#[test]
fn an_empty_batch_returns_the_current_sequence_number_and_makes_no_commit() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    assert_eq!(db.write(&alice(), vec![]).unwrap(), 0);
    db.write(&alice(), vec![insert(&test_id("n1"), "x", false, &test_id("alice"))]).unwrap();
    assert_eq!(db.write(&alice(), vec![]).unwrap(), 1);
    assert_eq!(db.seq().unwrap(), 1);
    assert_eq!(commits.lock().unwrap().len(), 1);
}

#[test]
fn a_hook_timeout_is_hook_timeout() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_recording(dir.path());
    let slow = |_| Err(HookError::Timeout(TimeoutKind::Cpu));
    assert_eq!(hooked(&db, vec![insert(&test_id("n1"), "x", false, &test_id("alice"))], slow).unwrap_err().code(), "hook_timeout");
}

#[test]
fn an_update_with_an_id_in_set_is_an_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.write(&alice(), vec![insert(&test_id("n1"), "First", false, &test_id("alice"))]).unwrap();
    let set: Row = [("id".to_string(), Value::Text(test_id("n9")))].into();
    let error = db.write(&alice(), vec![Op::Update { collection: notes(), id: test_id("n1").into(), set }]).unwrap_err();
    assert_eq!(error.code(), "invalid_row");
}

#[test]
fn a_hook_that_rejects_an_update_leaves_the_row_unchanged() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_recording(dir.path());
    db.write(&alice(), vec![insert(&test_id("n1"), "First", false, &test_id("alice"))]).unwrap();
    let set: Row = [("title".to_string(), Value::Text("Changed".into()))].into();
    let refuse = |_| Err(before::rejected("no"));
    let error = hooked(&db, vec![Op::Update { collection: notes(), id: test_id("n1").into(), set }], refuse).unwrap_err();
    assert_eq!(error.code(), "rejected");
    let rows = db.query(&alice(), &notes(), None).unwrap().rows;
    assert_eq!(rows[0]["title"], Value::Text("First".into()));
    assert_eq!(rows[0]["_version"], Value::Int(1));
}

#[test]
fn after_a_failed_batch_the_next_commit_has_only_its_own_changes() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    db.write(
        &alice(),
        vec![insert(&test_id("n1"), "Good", false, &test_id("alice")), insert(&test_id("n2"), "Bad", false, &test_id("bob"))],
    )
    .unwrap_err();
    db.write(&alice(), vec![insert(&test_id("n3"), "Own", false, &test_id("alice"))]).unwrap();
    let commits = commits.lock().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(ids(&commits[0]), vec![Value::Text(test_id("n3"))]);
}

fn score(id: &str, points: Value, ratio: Value) -> Op {
    let row: Row = [("id", Value::Text(id.into())), ("points", points), ("ratio", ratio), ("owner", Value::Text(test_id("alice")))]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    Op::Insert { collection: scores(), row }
}

#[test]
fn an_integer_for_a_real_field_is_stored_and_reported_as_real() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    db.write(&alice(), vec![score(&test_id("s1"), Value::Int(1), Value::Int(2))]).unwrap();
    assert_eq!(db.query(&alice(), &scores(), None).unwrap().rows[0]["ratio"], Value::Real(2.0));
    assert_eq!(commits.lock().unwrap()[0].changes[0].new.as_ref().unwrap()["ratio"], Value::Real(2.0));
}

#[test]
fn a_real_for_an_int_field_is_an_invalid_row_that_names_the_field() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    for value in [Value::Real(2.5), Value::Real(2.0)] {
        let error = db.write(&alice(), vec![score(&test_id("s1"), value, Value::Real(1.0))]).unwrap_err();
        assert_eq!(error.code(), "invalid_row");
        assert!(error.to_string().contains("points"), "{error}");
    }
}

#[test]
fn a_hook_result_with_an_integer_for_a_real_field_is_stored_as_real() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_recording(dir.path());
    let int_ratio = |mut row: Row| {
        row.insert("ratio".into(), Value::Int(3));
        Ok(row)
    };
    hooked(&db, vec![score(&test_id("s1"), Value::Int(1), Value::Real(1.0))], int_ratio).unwrap();
    assert_eq!(db.query(&alice(), &scores(), None).unwrap().rows[0]["ratio"], Value::Real(3.0));
}

#[test]
fn a_hook_sees_an_integer_for_a_real_field_as_real() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_recording(dir.path());
    let sees = move |row: Row| {
        sink.lock().unwrap().push(row["ratio"].clone());
        Ok(row)
    };
    hooked(&db, vec![score(&test_id("s1"), Value::Int(1), Value::Int(2))], sees).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![Value::Real(2.0)]);
}

/// Opens the notes schema on a table made by `migration` instead of the usual one.
fn open_notes_table(dir: &Path, migration: &str) -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)), ..Options::default() };
    let schema = schema();
    let db = Database::open(&dir.join("data"), schema, options).unwrap();
    create_tables(&db, migration);
    (db, commits)
}

const NOCASE_MIGRATION: &str = "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, title TEXT COLLATE NOCASE NOT NULL, private INTEGER NOT NULL, owner TEXT COLLATE NOCASE NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0); CREATE TABLE notes_scores (id TEXT PRIMARY KEY, points INTEGER NOT NULL, ratio REAL NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0);";

#[test]
fn a_nocase_column_still_compares_by_bytes_in_a_query() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_notes_table(dir.path(), NOCASE_MIGRATION);
    db.write(&alice(), vec![insert(&test_id("n1"), "B", true, &test_id("alice"))]).unwrap();
    // The read rule is `private = false OR owner = user.id`: the id in lower case is not the id.
    let lower = ferrobase_data::test_user(test_id("alice").to_lowercase(), "member");
    assert_eq!(db.query(&lower, &notes(), None).unwrap().rows.len(), 0);
    let title = |op: fn(Box<Expr>, Box<Expr>) -> Expr, value: &str| {
        op(Box::new(Expr::Field("title".into())), Box::new(Expr::Value(Scalar::Text(value.into()))))
    };
    // By bytes "B" < "a"; case-blind it would be the other way round.
    for (filter, expected) in [(title(Expr::Lt, "a"), 1), (title(Expr::Gt, "a"), 0), (title(Expr::Eq, "b"), 0), (title(Expr::Ne, "b"), 1)] {
        let rows = db.query(&alice(), &notes(), Some(&filter)).unwrap().rows;
        assert_eq!(rows.len(), expected, "{filter:?}");
        let row = note(&test_id("n1"), "B", true, &test_id("alice"));
        assert_eq!(filter.eval(&row, &alice()), expected == 1, "eval of {filter:?}");
    }
}

/// An aggregate groups a NOCASE text column by bytes, as a filter compares it: "A" and "a" are two groups, in byte
/// order (a group by the column's collation would join them into one group of 3 under either key).
#[test]
fn an_aggregate_on_a_nocase_column_groups_by_bytes() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_notes_table(dir.path(), NOCASE_MIGRATION);
    let owner = test_id("alice");
    let ops = vec![
        insert(&test_id("n1"), "a", false, &owner),
        insert(&test_id("n2"), "A", false, &owner),
        insert(&test_id("n3"), "a", false, &owner),
    ];
    db.write(&alice(), ops).unwrap();
    let count = Measure { function: AggregateFn::Count, field: None, name: "count".into() };
    let query = AggregateQuery { group_by: vec!["title".into()], measures: vec![count] };
    let groups: Vec<(Vec<Scalar>, Option<Scalar>)> = db
        .aggregate_records(&Authority::Full, &notes(), None, &query)
        .unwrap()
        .groups
        .into_iter()
        .map(|group| (group.key, group.values.get("count").cloned()))
        .collect();
    let text = |value: &str| Scalar::Text(value.into());
    // By bytes "A" < "a".
    assert_eq!(groups, [(vec![text("A")], Some(Scalar::Int(1))), (vec![text("a")], Some(Scalar::Int(2)))]);
}

#[test]
fn a_change_carries_the_same_keys_as_a_snapshot_row_when_the_table_has_more_columns() {
    let dir = ferrobase_testlog::private_tempdir();
    let extra = MIGRATION.replace("owner TEXT NOT NULL, _version", "owner TEXT NOT NULL, secret TEXT DEFAULT 'hidden', _version");
    let (db, commits) = open_notes_table(dir.path(), &extra);
    db.write(&alice(), vec![insert(&test_id("n1"), "First", false, &test_id("alice"))]).unwrap();
    db.write(
        &alice(),
        vec![Op::Update {
            collection: notes(),
            id: test_id("n1").into(),
            set: [("title".to_string(), Value::Text("Second".into()))].into(),
        }],
    )
    .unwrap();
    let snapshot_keys: Vec<String> = db.query(&alice(), &notes(), None).unwrap().rows[0].keys().cloned().collect();
    assert!(!snapshot_keys.contains(&"secret".to_string()));
    let commits = commits.lock().unwrap();
    let insert_change = &commits[0].changes[0];
    let update_change = &commits[1].changes[0];
    for row in [insert_change.new.as_ref(), update_change.old.row(), update_change.new.as_ref()] {
        let keys: Vec<String> = row.expect("the row is sent").keys().cloned().collect();
        assert_eq!(keys, snapshot_keys);
    }
}

#[test]
fn a_change_names_the_collection_of_its_table() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_recording(dir.path());
    let points = Value::Int(1);
    db.write(&alice(), vec![insert(&test_id("n1"), "First", false, &test_id("alice")), score(&test_id("s1"), points, Value::Real(0.5))])
        .unwrap();
    let commits = commits.lock().unwrap();
    let collections: Vec<&CollectionName> = commits[0].changes.iter().map(|change| &change.collection).collect();
    assert_eq!(collections, vec![&notes(), &scores()]);
}

// ---- Field types, defaults, nullable fields and relations (data core 1a, Task 4) ----

use crate::support;

/// Every rule is true: these tests are about values, not access.
const TYPES: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "people": {
            "fields": { "name": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "items": {
            "fields": {
                "title": { "type": "text", "required": true },
                "note": { "type": "text", "required": false },
                "count": { "type": "int", "required": false, "default": 3 },
                "ratio": { "type": "real", "required": false },
                "done": { "type": "bool", "required": false, "default": false },
                "due": { "type": "date", "required": false },
                "state": { "type": "enum", "values": ["draft", "done"], "required": false, "default": "draft" },
                "data": { "type": "json", "required": false },
                "meta": { "type": "json", "required": true },
                "person": { "type": "relation", "target": "people", "onDelete": "restrict", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn types_schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), TYPES).unwrap()
}

fn items() -> CollectionName {
    CollectionName::parse("demo/items").unwrap()
}

fn people() -> CollectionName {
    CollectionName::parse("demo/people").unwrap()
}

/// A database with the types schema, its tables made as the generator will make them, and the commits it records.
fn open_types(dir: &Path) -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)), ..Options::default() };
    let db = Database::open(&dir.join("data"), types_schema(), options).unwrap();
    create_tables(&db, &support::ddl(&types_schema()));
    (db, commits)
}

fn values(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// The smallest item: the fields that are required and have no default.
fn item(id: &str) -> Row {
    values(&[("id", Value::Text(id.into())), ("title", Value::Text("t".into())), ("meta", Value::Json(serde_json::json!({})))])
}

fn insert_item(row: Row) -> Op {
    Op::Insert { collection: items(), row }
}

fn update_item(id: &str, set: Row) -> Op {
    Op::Update { collection: items(), id: id.into(), set }
}

fn stored_item(db: &Database, id: &str) -> Row {
    let rows = db.query(&alice(), &items(), None).unwrap().rows;
    rows.into_iter().find(|row| row["id"] == Value::Text(id.into())).expect("the row is stored")
}

/// Asserts an `invalid_row` whose message names `field`.
fn assert_invalid(result: Result<u64, WriteError>, field: &str) {
    let error = result.expect_err("the write must fail");
    assert_eq!(error.code(), "invalid_row", "{error}");
    assert!(error.to_string().contains(&format!("\"{field}\"")), "the message must name {field}: {error}");
}

#[test]
fn a_missing_field_gets_its_default_or_null() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_types(dir.path());
    db.write(&alice(), vec![insert_item(item(&test_id("i1")))]).unwrap();
    let row = stored_item(&db, &test_id("i1"));
    assert_eq!(row["count"], Value::Int(3));
    assert_eq!(row["done"], Value::Bool(false));
    assert_eq!(row["state"], Value::Text("draft".into()));
    for field in ["note", "ratio", "due", "data", "person"] {
        assert_eq!(row[field], Value::Null, "{field}");
    }
    let change = commits.lock().unwrap()[0].changes[0].new.clone().unwrap();
    assert_eq!(change, row, "the change feed carries the same row as the snapshot");
}

#[test]
fn the_create_rule_and_the_hook_see_the_defaults() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    let sees = move |row: Row| {
        sink.lock().unwrap().push(row.clone());
        Ok(row)
    };
    before::write(&db, &alice(), None, &[items()], vec![insert_item(item(&test_id("i1")))], Box::new(sees)).unwrap();
    let row = &seen.lock().unwrap()[0];
    assert_eq!(
        (row["count"].clone(), row["state"].clone(), row["note"].clone()),
        (Value::Int(3), Value::Text("draft".into()), Value::Null)
    );

    // A create rule on a defaulted field passes on a row that leaves the field out.
    let (people_part, items_part) = TYPES.split_at(TYPES.find("\"items\"").unwrap());
    let rule = format!("{people_part}{}", items_part.replace(r#""create": {}"#, r#""create": { "state": { "_eq": "draft" } }"#));
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), &rule).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let ddl = support::ddl(&schema);
    let db = Database::open(&dir.path().join("data"), schema, Options::default()).unwrap();
    create_tables(&db, &ddl);
    db.write(&alice(), vec![insert_item(item(&test_id("i1")))]).unwrap();
    let mut done = item(&test_id("i2"));
    done.insert("state".into(), Value::Text("done".into()));
    assert_eq!(db.write(&alice(), vec![insert_item(done)]).unwrap_err().code(), "rule_denied");
}

#[test]
fn a_missing_required_field_or_a_null_for_a_field_that_cannot_hold_null_is_an_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    let mut missing = item(&test_id("i1"));
    missing.remove("title");
    assert_invalid(db.write(&alice(), vec![insert_item(missing)]), "title");
    // required, required json, and a field with a default: none can hold null
    for field in ["title", "meta", "count", "state"] {
        let mut row = item(&test_id("i1"));
        row.insert(field.into(), Value::Null);
        assert_invalid(db.write(&alice(), vec![insert_item(row)]), field);
        let mut json_null = item(&test_id("i1"));
        json_null.insert(field.into(), Value::Json(serde_json::Value::Null));
        assert_invalid(db.write(&alice(), vec![insert_item(json_null)]), field);
    }
    let mut nulls = item(&test_id("i1"));
    for field in ["note", "ratio", "due", "data", "person"] {
        nulls.insert(field.into(), Value::Null);
    }
    db.write(&alice(), vec![insert_item(nulls)]).unwrap();
}

#[test]
fn an_enum_value_outside_the_list_is_an_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    for bad in [Value::Text("Draft".into()), Value::Text(String::new()), Value::Int(1)] {
        let mut row = item(&test_id("i1"));
        row.insert("state".into(), bad);
        assert_invalid(db.write(&alice(), vec![insert_item(row)]), "state");
    }
    let mut row = item(&test_id("i1"));
    row.insert("state".into(), Value::Text("done".into()));
    db.write(&alice(), vec![insert_item(row)]).unwrap();
    assert_eq!(stored_item(&db, &test_id("i1"))["state"], Value::Text("done".into()));
}

const MAX_DATE: i64 = 8_640_000_000_000_000;

#[test]
fn a_date_must_be_an_integer_inside_the_javascript_date_range() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    for bad in
        [Value::Real(1.5), Value::Real(1000.0), Value::Text("2026-11-30".into()), Value::Int(MAX_DATE + 1), Value::Int(-MAX_DATE - 1)]
    {
        let mut row = item(&test_id("i1"));
        row.insert("due".into(), bad.clone());
        assert_invalid(db.write(&alice(), vec![insert_item(row)]), "due");
    }
    for (id, good) in [(test_id("i1"), MAX_DATE), (test_id("i2"), -MAX_DATE), (test_id("i3"), 1_764_460_800_000)] {
        let mut row = item(&id);
        row.insert("due".into(), Value::Int(good));
        db.write(&alice(), vec![insert_item(row)]).unwrap();
        assert_eq!(stored_item(&db, &id)["due"], Value::Int(good));
    }
}

const MAX_INT: i64 = 9_007_199_254_740_991;

#[test]
fn an_int_must_be_an_integer_inside_the_javascript_safe_range() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    for bad in [Value::Int(MAX_INT + 1), Value::Int(-MAX_INT - 1), Value::Int(i64::MAX), Value::Real(1.5)] {
        let mut row = item(&test_id("i1"));
        row.insert("count".into(), bad.clone());
        let result = db.write(&alice(), vec![insert_item(row)]);
        let message = result.as_ref().err().map_or_default(ToString::to_string);
        assert!(message.contains("9007199254740991"), "the message names the limit: {message}");
        assert_invalid(result, "count");
    }
    for (id, good) in [(test_id("i1"), MAX_INT), (test_id("i2"), -MAX_INT), (test_id("i3"), 0)] {
        let mut row = item(&id);
        row.insert("count".into(), Value::Int(good));
        db.write(&alice(), vec![insert_item(row)]).unwrap();
        assert_eq!(stored_item(&db, &id)["count"], Value::Int(good));
    }
}

#[test]
fn text_with_a_nul_character_is_an_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    for (field, value) in [("title", "a\0b"), ("note", "\0"), ("state", "draft\0")] {
        let mut row = item(&test_id("i1"));
        row.insert(field.into(), Value::Text(value.into()));
        assert_invalid(db.write(&alice(), vec![insert_item(row)]), field);
    }
}

#[test]
fn a_json_field_takes_any_json_value_and_reads_back_equal() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_types(dir.path());
    let cases = [
        (test_id("j1"), serde_json::json!({"b": [1, 2.5, "x", null, {"c": true}], "a": {}})),
        (test_id("j2"), serde_json::json!([1, [2, [3]], "four"])),
        (test_id("j3"), serde_json::json!("text")),
        (test_id("j4"), serde_json::json!(42)),
        (test_id("j5"), serde_json::json!(-0.25)),
        (test_id("j6"), serde_json::json!(false)),
    ];
    for (id, json) in &cases {
        let mut row = item(id);
        row.insert("data".into(), Value::Json(json.clone()));
        row.insert("meta".into(), Value::Json(json.clone()));
        db.write(&alice(), vec![insert_item(row)]).unwrap();
    }
    // A plain value from the wire or a hook (a string, a number, a boolean) is a json value too.
    let mut plain_values = item(&test_id("j7"));
    plain_values.insert("data".into(), Value::Text("text".into()));
    plain_values.insert("meta".into(), Value::Int(42));
    db.write(&alice(), vec![insert_item(plain_values)]).unwrap();
    let mut null_data = item(&test_id("j8"));
    null_data.insert("data".into(), Value::Json(serde_json::Value::Null));
    db.write(&alice(), vec![insert_item(null_data)]).unwrap();

    for (id, json) in &cases {
        let row = stored_item(&db, id);
        assert_eq!(row["data"], Value::Json(json.clone()), "{id}");
        assert_eq!(row["meta"], Value::Json(json.clone()), "{id}");
    }
    assert_eq!(stored_item(&db, &test_id("j7"))["data"], Value::Json(serde_json::json!("text")));
    assert_eq!(stored_item(&db, &test_id("j7"))["meta"], Value::Json(serde_json::json!(42)));
    assert_eq!(stored_item(&db, &test_id("j8"))["data"], Value::Null, "a json null in a nullable field is SQL NULL");
    let commits = commits.lock().unwrap();
    for (index, (id, json)) in cases.iter().enumerate() {
        let change = commits[index].changes[0].new.clone().unwrap();
        assert_eq!(change["data"], Value::Json(json.clone()), "the change of {id}");
    }
    // Stored as compact JSON text.
    let conn = ferrobase_data::connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    let text: String = conn.query_row("SELECT data FROM demo_items WHERE id = ?1", [test_id("j2")], |r| r.get(0)).unwrap();
    assert_eq!(text, r#"[1,[2,[3]],"four"]"#);
    let null: Option<String> = conn.query_row("SELECT data FROM demo_items WHERE id = ?1", [test_id("j8")], |r| r.get(0)).unwrap();
    assert_eq!(null, None);
}

#[test]
fn a_bool_reads_back_as_a_boolean_and_an_int_or_text_for_it_is_an_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_types(dir.path());
    let mut row = item(&test_id("i1"));
    row.insert("done".into(), Value::Bool(true));
    db.write(&alice(), vec![insert_item(row)]).unwrap();
    assert_eq!(stored_item(&db, &test_id("i1"))["done"], Value::Bool(true));
    assert_eq!(commits.lock().unwrap()[0].changes[0].new.as_ref().unwrap()["done"], Value::Bool(true));
    for bad in [Value::Int(1), Value::Text("true".into())] {
        let mut row = item(&test_id("i2"));
        row.insert("done".into(), bad);
        assert_invalid(db.write(&alice(), vec![insert_item(row)]), "done");
    }
}

#[test]
fn an_object_or_array_for_a_field_that_is_not_json_is_an_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    for field in ["title", "note", "count", "ratio", "done", "due", "state", "person"] {
        for bad in [serde_json::json!({"a": 1}), serde_json::json!([1])] {
            let mut row = item(&test_id("i1"));
            row.insert(field.into(), Value::Json(bad));
            assert_invalid(db.write(&alice(), vec![insert_item(row)]), field);
        }
    }
}

fn person(id: &str) -> Op {
    Op::Insert { collection: people(), row: values(&[("id", Value::Text(id.into())), ("name", Value::Text("P".into()))]) }
}

#[test]
fn a_relation_to_a_row_that_does_not_exist_is_an_invalid_row_that_names_the_field() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    let mut row = item(&test_id("i1"));
    row.insert("person".into(), Value::Text(test_id("nobody")));
    assert_invalid(db.write(&alice(), vec![insert_item(row.clone())]), "person");
    // In the same batch, after the target row: the check sees the batch's own writes.
    db.write(&alice(), vec![person(&test_id("p1")), insert_item(item(&test_id("i0")))]).unwrap();
    row.insert("person".into(), Value::Text(test_id("p1")));
    db.write(&alice(), vec![insert_item(row)]).unwrap();
    assert_eq!(stored_item(&db, &test_id("i1"))["person"], Value::Text(test_id("p1")));
    let set = values(&[("person", Value::Text(test_id("nobody")))]);
    assert_invalid(db.write(&alice(), vec![update_item(&test_id("i1"), set)]), "person");
    let mut later = item(&test_id("i2"));
    later.insert("person".into(), Value::Text(test_id("p2")));
    db.write(&alice(), vec![person(&test_id("p2")), insert_item(later)]).unwrap();
}

#[test]
fn a_delete_of_a_row_that_a_restrict_relation_references_is_a_conflict() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_types(dir.path());
    let mut row = item(&test_id("i1"));
    row.insert("person".into(), Value::Text(test_id("p1")));
    db.write(&alice(), vec![person(&test_id("p1")), insert_item(row)]).unwrap();
    let delete = || Op::Delete { collection: people(), id: test_id("p1").into() };
    let error = db.write(&alice(), vec![delete()]).unwrap_err();
    assert_eq!(error.code(), "conflict", "{error}");
    assert!(error.to_string().contains(&test_id("p1")), "{error}");
    assert_eq!(commits.lock().unwrap().len(), 1);
    db.write(&alice(), vec![Op::Delete { collection: items(), id: test_id("i1").into() }, delete()]).unwrap();
}

#[test]
fn an_update_follows_the_same_type_rules() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    db.write(&alice(), vec![insert_item(item(&test_id("i1")))]).unwrap();
    let update = |field: &str, value: Value| db.write(&alice(), vec![update_item(&test_id("i1"), values(&[(field, value)]))]);
    for field in ["nope", "id", "_version", "_seq"] {
        assert_invalid(update(field, Value::Text("x".into())), field);
    }
    assert_invalid(update("state", Value::Text("gone".into())), "state");
    assert_invalid(update("due", Value::Int(MAX_DATE + 1)), "due");
    assert_invalid(update("due", Value::Real(2.5)), "due");
    assert_invalid(update("title", Value::Null), "title");
    assert_invalid(update("count", Value::Null), "count");
    assert_invalid(update("meta", Value::Json(serde_json::Value::Null)), "meta");
    assert_invalid(update("title", Value::Json(serde_json::json!({"a": 1}))), "title");
    update("note", Value::Text("n".into())).unwrap();
    update("note", Value::Null).unwrap();
    update("data", Value::Json(serde_json::json!({"k": [1]}))).unwrap();
    update("ratio", Value::Int(2)).unwrap();
    let row = stored_item(&db, &test_id("i1"));
    assert_eq!(row["note"], Value::Null);
    assert_eq!(row["data"], Value::Json(serde_json::json!({"k": [1]})));
    assert_eq!(row["ratio"], Value::Real(2.0));
    update("data", Value::Json(serde_json::Value::Null)).unwrap();
    assert_eq!(stored_item(&db, &test_id("i1"))["data"], Value::Null);
}

/// A write of `alice` to the items whose `before` hook sets `field` of each row to `value`.
fn with_set_field(db: &Database, ops: Vec<Op>, field: &'static str, value: Value) -> Result<u64, WriteError> {
    let hook = move |mut row: Row| {
        row.insert(field.into(), value.clone());
        Ok(row)
    };
    before::write(db, &alice(), None, &[items()], ops, Box::new(hook))
}

#[test]
fn a_hooks_result_gets_the_same_type_check() {
    let cases = [
        ("state", Value::Text("gone".into())),
        ("title", Value::Json(serde_json::json!({"a": 1}))),
        ("due", Value::Int(MAX_DATE + 1)),
        ("meta", Value::Null),
        ("person", Value::Text(test_id("nobody"))),
        ("nope", Value::Int(1)),
    ];
    for (field, value) in cases {
        let dir = ferrobase_testlog::private_tempdir();
        let (db, _) = open_types(dir.path());
        assert_invalid(with_set_field(&db, vec![insert_item(item(&test_id("i1")))], field, value), field);
        assert!(db.query(&alice(), &items(), None).unwrap().rows.is_empty());
    }
}

#[test]
fn a_hook_can_change_a_json_field_and_its_plain_values_are_normalized() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_types(dir.path());
    let data = Value::Json(serde_json::json!({"set": ["by", "hook"]}));
    with_set_field(&db, vec![insert_item(item(&test_id("i1")))], "data", data.clone()).unwrap();
    assert_eq!(stored_item(&db, &test_id("i1"))["data"], Value::Json(serde_json::json!({"set": ["by", "hook"]})));
    with_set_field(&db, vec![update_item(&test_id("i1"), values(&[("note", Value::Text("n".into()))]))], "data", data).unwrap();
    assert_eq!(
        commits.lock().unwrap()[1].changes[0].new.as_ref().unwrap()["data"],
        Value::Json(serde_json::json!({"set": ["by", "hook"]}))
    );

    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    with_set_field(&db, vec![insert_item(item(&test_id("i1")))], "ratio", Value::Int(4)).unwrap();
    assert_eq!(stored_item(&db, &test_id("i1"))["ratio"], Value::Real(4.0));
}

/// A table without the CHECK constraints, and triggers that store values that the fields cannot hold.
const LOOSE: &str = "CREATE TABLE demo_people (id TEXT PRIMARY KEY, name TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0);
CREATE TABLE demo_items (id TEXT PRIMARY KEY, title TEXT NOT NULL, note TEXT, count INTEGER NOT NULL DEFAULT 3, ratio REAL,
    done INTEGER NOT NULL DEFAULT 0, due INTEGER, state TEXT NOT NULL DEFAULT 'draft', data TEXT, meta TEXT NOT NULL,
    person TEXT REFERENCES demo_people(id), _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0);
CREATE TRIGGER bad_done AFTER INSERT ON demo_items WHEN NEW.title = 'bad done' BEGIN UPDATE demo_items SET done = 2 WHERE id = NEW.id; END;
CREATE TRIGGER bad_data AFTER INSERT ON demo_items WHEN NEW.title = 'bad data' BEGIN UPDATE demo_items SET data = 'not json' WHERE id = NEW.id; END;";

#[test]
fn a_stored_value_that_does_not_convert_is_a_storage_error_in_a_snapshot_and_is_never_sent_in_a_change() {
    for (title, field) in [("bad done", "done"), ("bad data", "data")] {
        let dir = ferrobase_testlog::private_tempdir();
        let commits = Arc::new(Mutex::new(Vec::new()));
        let sink = commits.clone();
        let options = Options { on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)), ..Options::default() };
        let db = Database::open(&dir.path().join("data"), types_schema(), options).unwrap();
        create_tables(&db, LOOSE);
        let mut row = item(&test_id("i1"));
        row.insert("title".into(), Value::Text(title.into()));
        db.write(&alice(), vec![insert_item(row)]).unwrap();

        let error = db.query(&alice(), &items(), None).unwrap_err();
        assert_eq!(error.code(), "storage", "{title}");
        assert!(error.to_string().contains(&format!("\"{field}\"")), "{error}");

        let commits = commits.lock().unwrap();
        // The insert and the trigger's update merge into one insert of the row after the trigger,
        // which cannot be sent with a wrong-typed value: no client ever held the row, so nothing is sent.
        assert_eq!(commits[0].changes, vec![], "{title}");
    }
}

fn nested(depth: usize) -> serde_json::Value {
    (0..depth).fold(serde_json::json!(1), |inner, _| serde_json::json!([inner]))
}

#[test]
fn a_json_value_may_be_nested_64_deep_and_no_deeper() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    let mut row = item(&test_id("i1"));
    row.insert("data".into(), Value::Json(nested(64)));
    db.write(&alice(), vec![insert_item(row)]).unwrap();
    assert_eq!(stored_item(&db, &test_id("i1"))["data"], Value::Json(nested(64)));
    let mut deep = item(&test_id("i2"));
    deep.insert("data".into(), Value::Json(nested(65)));
    let error = db.write(&alice(), vec![insert_item(deep)]).unwrap_err();
    assert_eq!(error.code(), "invalid_row");
    assert!(error.to_string().contains("\"data\"") && error.to_string().contains("64"), "{error}");
    let object = (0..65).fold(serde_json::json!(null), |inner, _| serde_json::json!({ "k": inner }));
    assert_invalid(db.write(&alice(), vec![update_item(&test_id("i1"), values(&[("data", Value::Json(object))]))]), "data");
}

#[test]
fn a_json_object_keeps_its_key_order_and_its_number_text() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_types(dir.path());
    let json: serde_json::Value = serde_json::from_str(r#"{"b":1,"a":2,"10":0,"n":[1.50,1e3,9007199254740991,2.5E-5]}"#).unwrap();
    let mut row = item(&test_id("i1"));
    row.insert("data".into(), Value::Json(json));
    db.write(&alice(), vec![insert_item(row)]).unwrap();
    let text = |value: &Value| serde_json::to_string(value).unwrap();
    // serde_json keeps a number's text, except that its parser writes an exponent as `e` with its sign.
    let expected = r#"{"b":1,"a":2,"10":0,"n":[1.50,1e+3,9007199254740991,2.5e-5]}"#;
    assert_eq!(text(&stored_item(&db, &test_id("i1"))["data"]), expected);
    assert_eq!(text(&commits.lock().unwrap()[0].changes[0].new.as_ref().unwrap()["data"]), expected);
}

/// What a client sends is what a hook sees and what another client reads: a JavaScript number must
/// hold each number of a json value exactly.
#[test]
fn a_json_number_that_a_javascript_number_cannot_hold_exactly_is_an_invalid_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    for (index, bad) in [
        "9007199254740992",
        "[-9007199254740992]",
        r#"{"a":{"b":123456789012345678901234567890}}"#,
        "1e400",
        "[-1E+400]",
        "1.5e16",
        "-1e20",
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = item(&test_id(&format!("b{index}")));
        row.insert("data".into(), Value::Json(serde_json::from_str(bad).unwrap()));
        let result = db.write(&alice(), vec![insert_item(row)]);
        let message = result.as_ref().err().map_or_default(ToString::to_string);
        assert!(message.contains("numbers"), "{bad}: {message}");
        assert_invalid(result, "data");
    }
    let mut plain_int = item(&test_id("b9"));
    plain_int.insert("data".into(), Value::Int(9_007_199_254_740_992));
    assert_invalid(db.write(&alice(), vec![insert_item(plain_int)]), "data");
    for (index, good) in
        ["9007199254740991", "-9007199254740991", "[1.5,-0.25]", "1e21", "-1.5e300", "5e-324", "1e3"].into_iter().enumerate()
    {
        let mut row = item(&test_id(&format!("g{index}")));
        row.insert("data".into(), Value::Json(serde_json::from_str(good).unwrap()));
        db.write(&alice(), vec![insert_item(row)]).unwrap_or_else(|e| panic!("{good}: {e}"));
    }
}

#[test]
fn an_insert_hook_cannot_change_the_id() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_types(dir.path());
    let error = with_set_field(&db, vec![insert_item(item(&test_id("i1")))], "id", Value::Text(test_id("other"))).unwrap_err();
    assert_eq!(error.code(), "invalid_row");
    assert!(error.to_string().contains("a hook cannot change id"), "{error}");
    assert!(db.query(&alice(), &items(), None).unwrap().rows.is_empty());
}

// ---- Relations in the change feed: cascades, set-null updates and restrict (data core 1a, Task 10) ----

const TRUE: &str = r#"{}"#;

/// Every collection can be read and created. `kids`, `pets`, `grandkids` and `toys` have no update and no
/// delete rule, so that only a relation's action can change or delete their rows.
fn relations_json() -> String {
    let all = format!(r#"{{ "read": {TRUE}, "create": {TRUE}, "update": {TRUE}, "delete": {TRUE} }}"#);
    let locked = format!(r#"{{ "read": {TRUE}, "create": {TRUE}, "update": null, "delete": null }}"#);
    let relation = |target: &str, on_delete: &str| {
        format!(r#"{{ "type": "relation", "target": "{target}", "onDelete": "{on_delete}", "required": false }}"#)
    };
    let collection = |fields: Vec<(&str, String)>, rules: &str| {
        let fields: Vec<String> = fields.into_iter().map(|(name, spec)| format!(r#""{name}": {spec}"#)).collect();
        format!(r#"{{ "fields": {{ {} }}, "indexes": [], "rules": {rules} }}"#, fields.join(", "))
    };
    let flag = r#"{ "type": "bool", "required": false }"#.to_string();
    let collections = [
        ("parents", collection(vec![("name", r#"{ "type": "text", "required": false }"#.into())], &all)),
        ("kids", collection(vec![("parent", relation("parents", "cascade")), ("flag", flag.clone())], &locked)),
        ("pets", collection(vec![("parent", relation("parents", "cascade"))], &locked)),
        (
            "grandkids",
            collection(
                vec![("kid", relation("kids", "cascade")), ("pet", relation("pets", "cascade")), ("owner", relation("parents", "setNull"))],
                &locked,
            ),
        ),
        (
            "toys",
            collection(
                vec![
                    ("a", relation("parents", "setNull")),
                    ("b", relation("parents", "setNull")),
                    ("kid", relation("kids", "setNull")),
                    ("flag", flag),
                ],
                &locked,
            ),
        ),
        ("locks", collection(vec![("parent", relation("parents", "restrict"))], &all)),
        ("trees", collection(vec![("up", relation("trees", "setNull"))], &all)),
        ("nodes", collection(vec![("parent", relation("nodes", "cascade"))], &all)),
        ("xs", collection(vec![("y", relation("ys", "cascade"))], &all)),
        ("ys", collection(vec![("x", relation("xs", "cascade"))], &all)),
    ];
    let collections: Vec<String> = collections.iter().map(|(name, spec)| format!(r#""{name}": {spec}"#)).collect();
    format!(r#"{{ "formatVersion": 7, "collections": {{ {} }} }}"#, collections.join(", "))
}

fn relations_schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("rel").unwrap(), &relations_json()).unwrap()
}

fn rel(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("rel/{collection}")).unwrap()
}

fn open_relations(dir: &Path) -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)), ..Options::default() };
    let db = Database::open(&dir.join("data"), relations_schema(), options).unwrap();
    create_tables(&db, &support::ddl(&relations_schema()));
    (db, commits)
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

/// An insert of a row with this `id` and these fields.
fn add(collection: &str, id: &str, fields: &[(&str, &str)]) -> Op {
    let mut row = values(&[("id", text(id))]);
    row.extend(fields.iter().map(|(field, value)| (field.to_string(), text(value))));
    Op::Insert { collection: rel(collection), row }
}

fn remove(collection: &str, id: &str) -> Op {
    Op::Delete { collection: rel(collection), id: id.into() }
}

fn stored(db: &Database, collection: &str, id: &str) -> Option<Row> {
    db.query(&alice(), &rel(collection), None).unwrap().rows.into_iter().find(|row| row["id"] == text(id))
}

fn last_commit(commits: &Mutex<Vec<Arc<Commit>>>) -> Arc<Commit> {
    commits.lock().unwrap().last().cloned().expect("a commit")
}

fn kind(change: &ferrobase_data::Change) -> &'static str {
    match (&change.old, &change.new) {
        (ferrobase_data::OldRow::Absent, Some(_)) => "insert",
        (_, Some(_)) => "update",
        (_, None) => "delete",
    }
}

fn change_id(change: &ferrobase_data::Change) -> String {
    let row = change.new.as_ref().or(change.old.row()).expect("a row");
    let Value::Text(id) = &row["id"] else { panic!("an id") };
    id.clone()
}

/// The changes as (collection, id, kind), sorted.
fn summary(commit: &Commit) -> Vec<(String, String, &'static str)> {
    let mut out: Vec<_> = commit.changes.iter().map(|change| (change.collection.to_string(), change_id(change), kind(change))).collect();
    out.sort();
    out
}

fn entry(collection: &str, id: &str, kind: &'static str) -> (String, String, &'static str) {
    (format!("rel/{collection}"), id.to_string(), kind)
}

fn find<'a>(commit: &'a Commit, collection: &str, id: &str) -> &'a ferrobase_data::Change {
    let matching: Vec<_> = commit.changes.iter().filter(|c| c.collection == rel(collection) && change_id(c) == id).collect();
    assert_eq!(matching.len(), 1, "{collection} {id}: one change per row per commit: {:?}", commit.changes);
    matching[0]
}

#[test]
fn a_delete_cascades_to_two_children_and_nulls_a_third_in_the_same_commit() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![
            add("parents", &test_id("p1"), &[("name", "P")]),
            add("kids", &test_id("k1"), &[("parent", &test_id("p1"))]),
            add("pets", &test_id("t1"), &[("parent", &test_id("p1"))]),
            add("toys", &test_id("y1"), &[("a", &test_id("p1"))]),
        ],
    )
    .unwrap();
    db.write(&alice(), vec![remove("parents", &test_id("p1"))]).unwrap();

    let commit = last_commit(&commits);
    assert_eq!(
        summary(&commit),
        vec![
            entry("kids", &test_id("k1"), "delete"),
            entry("parents", &test_id("p1"), "delete"),
            entry("pets", &test_id("t1"), "delete"),
            entry("toys", &test_id("y1"), "update")
        ]
    );
    assert_eq!(find(&commit, "parents", &test_id("p1")).old.row().unwrap()["name"], text("P"));
    assert_eq!(find(&commit, "kids", &test_id("k1")).old.row().unwrap()["parent"], text(&test_id("p1")));
    assert_eq!(find(&commit, "pets", &test_id("t1")).old.row().unwrap()["parent"], text(&test_id("p1")));
    let toy = find(&commit, "toys", &test_id("y1"));
    let (old, new) = (toy.old.row().unwrap(), toy.new.as_ref().unwrap());
    assert_eq!((old["a"].clone(), old["_version"].clone()), (text(&test_id("p1")), Value::Int(1)));
    assert_eq!((new["a"].clone(), new["_version"].clone()), (Value::Null, Value::Int(2)), "a set-null update raises the version by one");
    let row = stored(&db, "toys", &test_id("y1")).unwrap();
    assert_eq!((row["a"].clone(), row["_version"].clone()), (Value::Null, Value::Int(2)));
    assert!(stored(&db, "kids", &test_id("k1")).is_none() && stored(&db, "pets", &test_id("t1")).is_none());
}

#[test]
fn a_row_with_two_set_null_relations_to_the_deleted_row_gets_one_change_and_one_version() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![add("parents", &test_id("p1"), &[]), add("toys", &test_id("y1"), &[("a", &test_id("p1")), ("b", &test_id("p1"))])],
    )
    .unwrap();
    db.write(&alice(), vec![remove("parents", &test_id("p1"))]).unwrap();
    let commit = last_commit(&commits);
    assert_eq!(summary(&commit), vec![entry("parents", &test_id("p1"), "delete"), entry("toys", &test_id("y1"), "update")]);
    let new = find(&commit, "toys", &test_id("y1")).new.clone().unwrap();
    assert_eq!((new["a"].clone(), new["b"].clone(), new["_version"].clone()), (Value::Null, Value::Null, Value::Int(2)));
    assert_eq!(stored(&db, "toys", &test_id("y1")).unwrap()["_version"], Value::Int(2));
}

#[test]
fn a_restrict_relation_blocks_the_delete_and_nothing_of_it_persists() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![
            add("parents", &test_id("p1"), &[]),
            add("locks", &test_id("l1"), &[("parent", &test_id("p1"))]),
            add("toys", &test_id("y1"), &[("a", &test_id("p1"))]),
            add("kids", &test_id("k1"), &[("parent", &test_id("p1"))]),
        ],
    )
    .unwrap();
    let error = db.write(&alice(), vec![remove("parents", &test_id("p1"))]).unwrap_err();
    assert_eq!(error.code(), "conflict", "{error}");
    assert_eq!(commits.lock().unwrap().len(), 1, "a blocked delete makes no commit");
    let toy = stored(&db, "toys", &test_id("y1")).unwrap();
    assert_eq!(
        (toy["a"].clone(), toy["_version"].clone()),
        (text(&test_id("p1")), Value::Int(1)),
        "the set-null child keeps its value and version"
    );
    assert!(stored(&db, "kids", &test_id("k1")).is_some() && stored(&db, "parents", &test_id("p1")).is_some());

    // The next commit has only its own changes.
    db.write(&alice(), vec![remove("locks", &test_id("l1"))]).unwrap();
    assert_eq!(summary(&last_commit(&commits)), vec![entry("locks", &test_id("l1"), "delete")]);
}

#[test]
fn the_delete_rule_is_checked_for_the_named_row_only() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![
            add("parents", &test_id("p1"), &[]),
            add("kids", &test_id("k1"), &[("parent", &test_id("p1"))]),
            add("toys", &test_id("y1"), &[("a", &test_id("p1"))]),
        ],
    )
    .unwrap();
    // Neither child can be changed directly.
    assert_eq!(db.write(&bob(), vec![remove("kids", &test_id("k1"))]).unwrap_err().code(), "rule_denied");
    let set_null = Op::Update { collection: rel("toys"), id: test_id("y1").into(), set: values(&[("a", Value::Null)]) };
    assert_eq!(db.write(&bob(), vec![set_null]).unwrap_err().code(), "rule_denied");
    db.write(&bob(), vec![remove("parents", &test_id("p1"))]).unwrap();
    assert_eq!(
        summary(&last_commit(&commits)),
        vec![entry("kids", &test_id("k1"), "delete"), entry("parents", &test_id("p1"), "delete"), entry("toys", &test_id("y1"), "update")]
    );
}

#[test]
fn no_hook_runs_for_a_set_null_update() {
    let dir = ferrobase_testlog::private_tempdir();
    let calls = Arc::new(Mutex::new(0));
    let (db, _) = open_relations(dir.path());
    let collections = [rel("parents"), rel("toys")];
    let ops = vec![add("parents", &test_id("p1"), &[]), add("toys", &test_id("y1"), &[("a", &test_id("p1"))])];
    before::write(&db, &alice(), None, &collections, ops, Box::new(Ok)).unwrap();
    let counter = calls.clone();
    let count = move |row: Row| {
        *counter.lock().unwrap() += 1;
        Ok(row)
    };
    before::write(&db, &alice(), None, &collections, vec![remove("parents", &test_id("p1"))], Box::new(count)).unwrap();
    assert_eq!(stored(&db, "toys", &test_id("y1")).unwrap()["a"], Value::Null);
    assert_eq!(*calls.lock().unwrap(), 0);
}

/// The debug event of the writer for the relation actions of a delete.
const ACTIONS_EVENT: &str = "a delete ran its relations' actions";

/// The rows that point to the deleted row with a set-null relation are nulled, versioned and stamped by one statement
/// of the delete for each collection (`direct`); no row is left for the pass that raises one row at a time
/// (`set_null`).
#[test]
fn a_delete_nulls_its_direct_rows_with_no_version_pass() {
    let capture = ferrobase_testlog::Capturing::start();
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    let mut ops = vec![add("parents", &test_id("p1"), &[]), add("parents", &test_id("p2"), &[])];
    ops.extend((0..3).map(|n| add("toys", &test_id(&format!("y{n}")), &[("a", &test_id("p1"))])));
    ops.push(add("toys", &test_id("other"), &[("a", &test_id("p2"))]));
    db.write(&alice(), ops).unwrap();
    db.write(&alice(), vec![remove("parents", &test_id("p1"))]).unwrap();

    let events = capture.named(ACTIONS_EVENT);
    let event = events.last().expect("the event of the delete");
    assert_eq!((event.field("direct"), event.field("set_null")), (Some("3"), Some("0")), "{event:?}");
    let commit = last_commit(&commits);
    assert_eq!(commit.changes.len(), 4, "the parent and its three toys: {:?}", summary(&commit));
    for n in 0..3 {
        let toy = find(&commit, "toys", &test_id(&format!("y{n}")));
        let (old, new) = (toy.old.row().unwrap(), toy.new.as_ref().unwrap());
        assert_eq!((old["a"].clone(), old["_version"].clone()), (text(&test_id("p1")), Value::Int(1)));
        assert_eq!((new["a"].clone(), new["_version"].clone()), (Value::Null, Value::Int(2)));
        assert!(toy.by_record, "the change of a relation action of a record write is a record change");
    }
    let other = stored(&db, "toys", &test_id("other")).unwrap();
    assert_eq!((other["a"].clone(), other["_version"].clone()), (text(&test_id("p2")), Value::Int(1)), "a row of another parent stays");
}

/// A row below the root of a cascade is nulled by SQLite's action: the pass raises its version (`set_null`).
#[test]
fn a_row_nulled_below_the_root_is_left_to_the_version_pass() {
    let capture = ferrobase_testlog::Capturing::start();
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![
            add("parents", &test_id("p1"), &[]),
            add("kids", &test_id("k1"), &[("parent", &test_id("p1"))]),
            add("toys", &test_id("y1"), &[("kid", &test_id("k1"))]),
        ],
    )
    .unwrap();
    db.write(&alice(), vec![remove("parents", &test_id("p1"))]).unwrap();
    let events = capture.named(ACTIONS_EVENT);
    let event = events.last().expect("the event of the delete");
    assert_eq!((event.field("direct"), event.field("set_null")), (Some("0"), Some("1")), "{event:?}");
    let toy = stored(&db, "toys", &test_id("y1")).unwrap();
    assert_eq!((toy["kid"].clone(), toy["_version"].clone()), (Value::Null, Value::Int(2)));
}

#[test]
fn a_self_relation_with_set_null_is_nulled() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(&alice(), vec![add("trees", &test_id("t1"), &[]), add("trees", &test_id("t2"), &[("up", &test_id("t1"))])]).unwrap();
    db.write(&alice(), vec![remove("trees", &test_id("t1"))]).unwrap();
    assert_eq!(summary(&last_commit(&commits)), vec![entry("trees", &test_id("t1"), "delete"), entry("trees", &test_id("t2"), "update")]);
    let child = stored(&db, "trees", &test_id("t2")).unwrap();
    assert_eq!((child["up"].clone(), child["_version"].clone()), (Value::Null, Value::Int(2)));
}

/// A row that points to itself is nulled by the statement of the delete and then deleted: one change, a delete.
#[test]
fn a_row_with_a_set_null_relation_to_itself_is_deleted() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(&alice(), vec![add("trees", &test_id("t1"), &[])]).unwrap();
    let own = Op::Update { collection: rel("trees"), id: test_id("t1").into(), set: values(&[("up", text(&test_id("t1")))]) };
    db.write(&alice(), vec![own]).unwrap();
    db.write(&alice(), vec![remove("trees", &test_id("t1"))]).unwrap();
    assert_eq!(summary(&last_commit(&commits)), vec![entry("trees", &test_id("t1"), "delete")]);
    assert!(stored(&db, "trees", &test_id("t1")).is_none());
}

#[test]
fn a_cascade_of_three_levels_deletes_each_level_and_raises_the_version_of_a_row_nulled_below_the_root() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![
            add("parents", &test_id("p1"), &[]),
            add("kids", &test_id("k1"), &[("parent", &test_id("p1"))]),
            add("grandkids", &test_id("g1"), &[("kid", &test_id("k1"))]),
            add("toys", &test_id("y1"), &[("kid", &test_id("k1"))]),
        ],
    )
    .unwrap();
    db.write(&alice(), vec![remove("parents", &test_id("p1"))]).unwrap();
    let commit = last_commit(&commits);
    assert_eq!(
        summary(&commit),
        vec![
            entry("grandkids", &test_id("g1"), "delete"),
            entry("kids", &test_id("k1"), "delete"),
            entry("parents", &test_id("p1"), "delete"),
            entry("toys", &test_id("y1"), "update")
        ]
    );
    let new = find(&commit, "toys", &test_id("y1")).new.clone().unwrap();
    assert_eq!((new["kid"].clone(), new["_version"].clone()), (Value::Null, Value::Int(2)));
    assert_eq!(stored(&db, "toys", &test_id("y1")).unwrap()["_version"], Value::Int(2));
}

#[test]
fn a_self_referencing_tree_of_depth_5_is_deleted_from_its_root() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    let mut ops = vec![add("nodes", &test_id("n1"), &[])];
    for depth in 2..=5 {
        let (id, parent) = (test_id(&format!("n{depth}")), test_id(&format!("n{}", depth - 1)));
        ops.push(add("nodes", &id, &[("parent", &parent)]));
    }
    // A second branch under n2.
    ops.push(add("nodes", &test_id("m3"), &[("parent", &test_id("n2"))]));
    db.write(&alice(), ops).unwrap();
    db.write(&alice(), vec![remove("nodes", &test_id("n1"))]).unwrap();
    let expected: Vec<_> = [test_id("m3"), test_id("n1"), test_id("n2"), test_id("n3"), test_id("n4"), test_id("n5")]
        .iter()
        .map(|id| entry("nodes", id, "delete"))
        .collect();
    assert_eq!(summary(&last_commit(&commits)), expected);
    assert!(db.query(&alice(), &rel("nodes"), None).unwrap().rows.is_empty());
}

#[test]
fn a_cycle_of_two_collections_ends_and_deletes_each_row_once() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![
            add("xs", &test_id("x1"), &[]),
            add("ys", &test_id("y1"), &[("x", &test_id("x1"))]),
            Op::Update { collection: rel("xs"), id: test_id("x1").into(), set: values(&[("y", text(&test_id("y1")))]) },
        ],
    )
    .unwrap();
    db.write(&alice(), vec![remove("xs", &test_id("x1"))]).unwrap();
    assert_eq!(summary(&last_commit(&commits)), vec![entry("xs", &test_id("x1"), "delete"), entry("ys", &test_id("y1"), "delete")]);
}

#[test]
fn a_row_on_two_cascade_paths_is_deleted_once() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![
            add("parents", &test_id("p1"), &[]),
            add("kids", &test_id("k1"), &[("parent", &test_id("p1"))]),
            add("pets", &test_id("t1"), &[("parent", &test_id("p1"))]),
            add("grandkids", &test_id("g1"), &[("kid", &test_id("k1")), ("pet", &test_id("t1"))]),
        ],
    )
    .unwrap();
    db.write(&alice(), vec![remove("parents", &test_id("p1"))]).unwrap();
    assert_eq!(
        summary(&last_commit(&commits)),
        vec![
            entry("grandkids", &test_id("g1"), "delete"),
            entry("kids", &test_id("k1"), "delete"),
            entry("parents", &test_id("p1"), "delete"),
            entry("pets", &test_id("t1"), "delete")
        ]
    );
}

#[test]
fn a_row_nulled_and_deleted_by_the_same_delete_is_one_delete_with_the_first_old_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![
            add("parents", &test_id("p1"), &[]),
            add("kids", &test_id("k1"), &[("parent", &test_id("p1"))]),
            add("grandkids", &test_id("g1"), &[("kid", &test_id("k1")), ("owner", &test_id("p1"))]),
        ],
    )
    .unwrap();
    db.write(&alice(), vec![remove("parents", &test_id("p1"))]).unwrap();
    let commit = last_commit(&commits);
    let grandkid = find(&commit, "grandkids", &test_id("g1"));
    assert_eq!(kind(grandkid), "delete");
    let old = grandkid.old.row().unwrap();
    assert_eq!((old["owner"].clone(), old["_version"].clone()), (text(&test_id("p1")), Value::Int(1)));
}

/// Point 4 of the task: one change per row per commit, through batches.
#[test]
fn a_row_with_several_changes_in_one_commit_has_one_change() {
    fn named(name: &str) -> Row {
        values(&[("id", text(&test_id("p1"))), ("name", text(name))])
    }
    fn rename(name: &str) -> Op {
        Op::Update { collection: rel("parents"), id: test_id("p1").into(), set: values(&[("name", text(name))]) }
    }
    let put = |name: &str| Op::Insert { collection: rel("parents"), row: named(name) };
    // (the row before the batch, the batch, the expected (old name, new name, new version))
    type Expected = Option<(Option<&'static str>, Option<(&'static str, i64)>)>;
    let cases: Vec<(&str, Option<&str>, Vec<Op>, Expected)> = vec![
        ("insert then update", None, vec![put("a"), rename("b")], Some((None, Some(("b", 2))))),
        ("update then update", Some("a"), vec![rename("b"), rename("c")], Some((Some("a"), Some(("c", 3))))),
        ("update then delete", Some("a"), vec![rename("b"), remove("parents", &test_id("p1"))], Some((Some("a"), None))),
        ("insert then delete", None, vec![put("a"), remove("parents", &test_id("p1"))], None),
        ("delete then insert", Some("a"), vec![remove("parents", &test_id("p1")), put("b")], Some((Some("a"), Some(("b", 2))))),
    ];
    for (case, before, batch, expected) in cases {
        let dir = ferrobase_testlog::private_tempdir();
        let (db, commits) = open_relations(dir.path());
        if let Some(name) = before {
            db.write(&alice(), vec![put(name)]).unwrap();
        }
        let published = commits.lock().unwrap().len();
        db.write(&alice(), batch).unwrap();
        let Some((old, new)) = expected else {
            // No net change: no commit (as an empty batch).
            assert_eq!(commits.lock().unwrap().len(), published, "{case}: no commit");
            continue;
        };
        let commit = last_commit(&commits);
        assert_eq!(commit.changes.len(), 1, "{case}: {:?}", commit.changes);
        let change = &commit.changes[0];
        let old_name = change.old.row().map(|row| row["name"].clone());
        assert_eq!(old_name, old.map(text), "{case}");
        if old.is_some() {
            assert_eq!(change.old.row().unwrap()["_version"], Value::Int(1), "{case}: the first old row");
        }
        let new_row = change.new.as_ref().map(|row| (row["name"].clone(), row["_version"].clone()));
        assert_eq!(new_row, new.map(|(name, version)| (text(name), Value::Int(version))), "{case}");
    }
}

/// Runs `sql` with `id` as `?1`: it writes a value that the field cannot hold, past the CHECK, with capture off.
fn corrupt(db: &Database, sql: &'static str, id: String) {
    db.with_writer(move |conn| {
        conn.execute_batch("PRAGMA ignore_check_constraints = ON;")?;
        conn.execute(sql, [id])?;
        conn.execute_batch("PRAGMA ignore_check_constraints = OFF;")
    })
    .unwrap()
    .unwrap();
}

#[test]
fn a_cascaded_row_that_does_not_convert_is_a_delete_with_its_id() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.write(
        &alice(),
        vec![
            add("parents", &test_id("p1"), &[]),
            add("kids", &test_id("k1"), &[("parent", &test_id("p1"))]),
            add("toys", &test_id("y1"), &[("a", &test_id("p1"))]),
        ],
    )
    .unwrap();
    corrupt(&db, "UPDATE rel_kids SET flag = 2 WHERE id = ?1", test_id("k1"));
    corrupt(&db, "UPDATE rel_toys SET flag = 2 WHERE id = ?1", test_id("y1"));
    db.write(&alice(), vec![remove("parents", &test_id("p1"))]).unwrap();
    let commit = last_commit(&commits);
    let unreadable = |id: &str| ferrobase_data::OldRow::Unreadable { id: id.into() };
    let kid = commit.changes.iter().find(|c| c.collection == rel("kids")).expect("the kid's delete is not dropped");
    assert_eq!((&kid.old, &kid.new), (&unreadable(&test_id("k1")), &None));
    // The toy's rows before and after the set-null hold the bad value: it leaves the clients' view.
    let toy = commit.changes.iter().find(|c| c.collection == rel("toys")).expect("the toy's change is not dropped");
    assert_eq!((&toy.old, &toy.new), (&unreadable(&test_id("y1")), &None));
}

/// Text that is not UTF-8, written by another connection (no capture there) into a row that a
/// cascade then deletes: the preupdate hook copies it as bytes, the delete reaches the subscribers
/// with the row's id, and the writer keeps working.
#[test]
fn a_cascaded_row_with_text_that_is_not_utf8_is_a_delete_with_its_id() {
    const SCHEMA: &str = r#"{"formatVersion":7,"collections":{
        "owners":{"fields":{},"indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}},
        "notes":{"fields":{"owner":{"type":"relation","target":"owners","onDelete":"cascade","required":true},"body":{"type":"text","required":false}},
            "indexes":[],"rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema.clone(), options).unwrap();
    create_tables(&db, &support::ddl(&schema));
    let (owners, notes) = (CollectionName::parse("demo/owners").unwrap(), CollectionName::parse("demo/notes").unwrap());
    db.write(&alice(), vec![Op::Insert { collection: owners.clone(), row: values(&[("id", Value::Text(test_id("o1")))]) }]).unwrap();
    let note = values(&[("id", Value::Text(test_id("n1"))), ("owner", Value::Text(test_id("o1"))), ("body", Value::Text("x".into()))]);
    db.write(&alice(), vec![Op::Insert { collection: notes.clone(), row: note }]).unwrap();
    let raw = ferrobase_data::connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    raw.execute("UPDATE demo_notes SET body = CAST(x'ff' AS TEXT) WHERE id = ?1", [test_id("n1")]).unwrap();
    drop(raw);

    db.write(&alice(), vec![Op::Delete { collection: owners.clone(), id: test_id("o1").into() }]).unwrap();
    let commit = last_commit(&commits);
    let note = commit.changes.iter().find(|c| c.collection == notes).expect("the note's delete is not lost");
    assert_eq!((&note.old, &note.new), (&ferrobase_data::OldRow::Unreadable { id: test_id("n1").into() }, &None));
    assert!(commit.changes.iter().any(|c| c.collection == owners && c.new.is_none()), "{:?}", commit.changes);
    db.write(&alice(), vec![Op::Insert { collection: owners.clone(), row: values(&[("id", Value::Text(test_id("o2")))]) }]).unwrap();
    assert_eq!(db.query(&alice(), &owners, None).unwrap().rows.len(), 1, "the writer keeps working");
}

// ---- The writer connection after a `with_writer` closure (review of Task 9) ----

/// `name` names the parent; its kid is named `<name>-kid`.
fn cascades(db: &Database, commits: &Mutex<Vec<Arc<Commit>>>, name: &str) {
    let (parent, kid) = (&test_id(name), test_id(&format!("{name}-kid")));
    db.write(&alice(), vec![add("parents", parent, &[]), add("kids", &kid, &[("parent", parent)])]).unwrap();
    db.write(&alice(), vec![remove("parents", parent)]).unwrap();
    assert!(stored(db, "kids", &kid).is_none(), "the kid of {parent} is deleted by the cascade");
    assert_eq!(summary(&last_commit(commits)), vec![entry("kids", &kid, "delete"), entry("parents", parent, "delete")]);
}

#[test]
fn a_closure_that_turns_foreign_keys_off_does_not_stop_the_cascades() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.with_writer(|conn| conn.execute_batch("PRAGMA foreign_keys = OFF")).unwrap().unwrap();
    cascades(&db, &commits, "p1");
}

#[test]
fn a_transaction_that_a_closure_leaves_open_is_rolled_back() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    db.with_writer(|conn| {
        conn.execute_batch("BEGIN;")?;
        conn.execute("INSERT INTO rel_parents (id) VALUES (?1)", [test_id("left")])
    })
    .unwrap()
    .unwrap();
    assert!(stored(&db, "parents", &test_id("left")).is_none());
    cascades(&db, &commits, "p1");
}

#[test]
fn a_closure_that_panics_in_a_transaction_is_rolled_back() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_relations(dir.path());
    let error = db
        .with_writer(|conn| {
            conn.execute_batch("PRAGMA foreign_keys = OFF; BEGIN;").unwrap();
            conn.execute("INSERT INTO rel_parents (id) VALUES (?1)", [test_id("left")]).unwrap();
            panic!("in the transaction");
        })
        .unwrap_err();
    assert!(matches!(error, ferrobase_data::WriterError::Panicked(_)), "{error}");
    assert!(stored(&db, "parents", &test_id("left")).is_none());
    cascades(&db, &commits, "p1");
}

/// A schema whose `parents` have a field `extra` that the first tables do not have.
fn with_extra() -> Schema {
    let json = relations_json().replacen(
        r#""name": { "type": "text", "required": false }"#,
        r#""name": { "type": "text", "required": false }, "extra": { "type": "text", "required": false }"#,
        1,
    );
    Schema::from_compiled(&PackageName::parse("rel").unwrap(), &json).unwrap()
}

/// The writer reads the columns again after each closure, also after one that panics.
#[test]
fn a_column_that_a_closure_adds_is_a_key_of_the_next_change() {
    for panics in [false, true] {
        let dir = ferrobase_testlog::private_tempdir();
        let commits = Arc::new(Mutex::new(Vec::new()));
        let sink = commits.clone();
        let options = Options { on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)), ..Options::default() };
        let db = Database::open(&dir.path().join("data"), with_extra(), options).unwrap();
        create_tables(&db, &support::ddl(&relations_schema()));
        let _ = db.with_writer(move |conn| {
            conn.execute_batch("ALTER TABLE rel_parents ADD COLUMN extra TEXT").unwrap();
            assert!(!panics, "after the change");
        });
        db.write(&alice(), vec![add("parents", &test_id("p1"), &[("extra", "x")])]).unwrap();
        let commit = last_commit(&commits);
        assert_eq!(commit.changes[0].new.as_ref().unwrap().get("extra"), Some(&text("x")), "panics: {panics}");
    }
}

// ---- Data core 1b, Task 2: a read rule with exists is not evaluated yet, and is never taken as allow ----

/// `members` has pure rules; each rule of `notes` is pure or has an exists on `members`, as `exists_in` says.
fn with_exists(exists_in: [bool; 4]) -> Schema {
    let exists = r#"{"_exists":{"_collection":"members","_on":{"user":{"_user":"id"}}}}"#;
    let all = r#"{}"#;
    let [read, create, update, delete] = exists_in.map(|with| if with { exists } else { all });
    let json = format!(
        r#"{{"formatVersion":7,"collections":{{
            "members":{{"fields":{{"user":{{"type":"text","required":true}}}},"indexes":[],"rules":{{"read":{all},"create":{all},"update":null,"delete":null}}}},
            "notes":{{"fields":{{"title":{{"type":"text","required":true}}}},"indexes":[],"rules":{{"read":{read},"create":{create},"update":{update},"delete":{delete}}}}}}}}}"#
    );
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), &json).unwrap()
}

fn open_with_exists(dir: &Path, exists_in: [bool; 4]) -> Database {
    let db = Database::open(&dir.join("data"), with_exists(exists_in), Options::default()).unwrap();
    create_tables(
        &db,
        "CREATE TABLE notes_members (id TEXT PRIMARY KEY, user TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE notes_notes (id TEXT PRIMARY KEY, title TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0);",
    );
    db
}

fn note_op(id: &str) -> Op {
    Op::Insert {
        collection: notes(),
        row: [("id".to_string(), Value::Text(id.into())), ("title".to_string(), Value::Text("a".into()))].into(),
    }
}

#[test]
fn a_query_of_a_collection_whose_read_rule_has_exists_evaluates_the_exists() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_with_exists(dir.path(), [true, false, false, false]);
    db.write(&alice(), vec![note_op(&test_id("n1"))]).unwrap();
    // no member row for alice yet: the exists is false
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows, vec![]);
    let members = CollectionName::parse("notes/members").unwrap();
    let member: Row = [("id".to_string(), Value::Text(test_id("m1"))), ("user".to_string(), Value::Text(test_id("alice")))].into();
    let seq = db.write(&alice(), vec![Op::Insert { collection: members, row: member }]).unwrap();
    let snapshot = db.query(&alice(), &notes(), None).unwrap();
    assert_eq!((snapshot.rows.len(), snapshot.seq), (1, seq));
    assert_eq!(db.query(&bob(), &notes(), None).unwrap().rows, vec![], "bob has no member row");
}

#[test]
fn a_collection_with_exists_in_its_read_rule_is_dependent_after_open() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_with_exists(dir.path(), [true, true, false, false]);
    let members = CollectionName::parse("notes/members").unwrap();
    assert_eq!(db.schema().dependents_of(&members), [notes()]);
    assert!(db.schema().is_dependent(&notes()) && !db.schema().is_dependent(&members));
}

// ---- Data core 1b, Task 5: create, update and delete rules with exists, checked in the write transaction ----

/// `members` can be created and deleted by an admin (a pure rule). A note can be created, updated and
/// deleted by a member of its project (a rule with exists on `members`).
fn team_schema() -> Schema {
    let all = r#"{}"#;
    let admin = r#"{"_user":{"role":{"_eq":"admin"}}}"#;
    let member = r#"{"_exists":{"_collection":"members","_on":{"project":{"_field":"project"},"user":{"_user":"id"}}}}"#;
    let project = r#"{"type":"relation","target":"projects","onDelete":"cascade","required":true}"#;
    let json = format!(
        r#"{{"formatVersion":7,"collections":{{
            "projects":{{"fields":{{"name":{{"type":"text","required":false}}}},"indexes":[],"rules":{{"read":{all},"create":{all},"delete":{all}}}}},
            "members":{{"fields":{{"project":{project},"user":{{"type":"text","required":true}}}},"indexes":[],"rules":{{"read":{all},"create":{admin},"delete":{admin}}}}},
            "notes":{{"fields":{{"project":{project},"title":{{"type":"text","required":true}}}},"indexes":[],
                "rules":{{"read":{all},"create":{member},"update":{member},"delete":{member}}}}}}}}}"#
    );
    Schema::from_compiled(&PackageName::parse("team").unwrap(), &json).unwrap()
}

fn team(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("team/{collection}")).unwrap()
}

fn root() -> User {
    ferrobase_data::test_user(test_id("root"), "admin")
}

/// A database with projects p1 and p2, and alice a member of p1 (m_alice).
fn open_team(dir: &Path) -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)), ..Options::default() };
    let db = Database::open(&dir.join("data"), team_schema(), options).unwrap();
    create_tables(&db, &support::ddl(&team_schema()));
    let seed = vec![
        team_add("projects", &test_id("p1"), &[]),
        team_add("projects", &test_id("p2"), &[]),
        member_add(&test_id("m_alice"), &test_id("p1"), &test_id("alice")),
    ];
    db.write(&root(), seed).unwrap();
    (db, commits)
}

fn team_add(collection: &str, id: &str, fields: &[(&str, &str)]) -> Op {
    let mut row = values(&[("id", text(id))]);
    row.extend(fields.iter().map(|(field, value)| (field.to_string(), text(value))));
    Op::Insert { collection: team(collection), row }
}

fn member_add(id: &str, project: &str, user: &str) -> Op {
    team_add("members", id, &[("project", project), ("user", user)])
}

fn note_add(id: &str, project: &str) -> Op {
    team_add("notes", id, &[("project", project), ("title", "a")])
}

fn note_set(id: &str, fields: &[(&str, &str)]) -> Op {
    Op::Update {
        collection: team("notes"),
        id: id.into(),
        set: fields.iter().map(|(field, value)| (field.to_string(), text(value))).collect(),
    }
}

fn team_remove(collection: &str, id: &str) -> Op {
    Op::Delete { collection: team(collection), id: id.into() }
}

fn team_row(db: &Database, collection: &str, id: &str) -> Option<Row> {
    db.query(&root(), &team(collection), None).unwrap().rows.into_iter().find(|row| row["id"] == text(id))
}

fn assert_denied(result: Result<u64, WriteError>, collection: &str, op: &'static str) {
    let error = result.unwrap_err();
    assert_eq!(error, WriteError::RuleDenied { collection: team(collection), op }, "{error}");
    assert_eq!(error.code(), "rule_denied");
    assert!(error.to_string().contains(&format!("the {op} rule")), "{error}");
}

#[test]
fn a_create_rule_with_exists_allows_a_member_and_denies_another_user_or_another_project() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_team(dir.path());
    db.write(&alice(), vec![note_add(&test_id("n1"), &test_id("p1"))]).unwrap();
    assert!(team_row(&db, "notes", &test_id("n1")).is_some());
    assert_denied(db.write(&bob(), vec![note_add(&test_id("n2"), &test_id("p1"))]), "notes", "create");
    assert_denied(db.write(&alice(), vec![note_add(&test_id("n3"), &test_id("p2"))]), "notes", "create");
    assert!(team_row(&db, "notes", &test_id("n2")).is_none() && team_row(&db, "notes", &test_id("n3")).is_none());
}

/// A create rule with `_exists` whose other part is unknown for the new row (its SQL is NULL) denies the write
/// with the normal rule error, not a storage error (spec 3.2, decision D9).
#[test]
fn a_create_rule_with_exists_that_is_unknown_for_the_row_is_denied_with_the_rule_error() {
    let member = r#"{"_exists":{"_collection":"members","_on":{"user":{"_user":"id"}}}}"#;
    let json = format!(
        r#"{{"formatVersion":7,"collections":{{
            "members":{{"fields":{{"user":{{"type":"text","required":true}}}},"indexes":[],"rules":{{"read":{{}},"create":{{}}}}}},
            "notes":{{"fields":{{"state":{{"type":"text","required":false}}}},"indexes":[],
                "rules":{{"read":{{}},"create":{{"_and":[{member},{{"state":{{"_neq":"done"}}}}]}}}}}}}}}}"#
    );
    let schema = Schema::from_compiled(&PackageName::parse("team").unwrap(), &json).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let db = Database::open(&dir.path().join("data"), schema.clone(), Options::default()).unwrap();
    create_tables(&db, &support::ddl(&schema));
    db.write(&alice(), vec![team_add("members", &test_id("m1"), &[("user", &test_id("alice"))])]).unwrap();
    assert_denied(db.write(&alice(), vec![team_add("notes", &test_id("n1"), &[])]), "notes", "create");
    db.write(&alice(), vec![team_add("notes", &test_id("n2"), &[("state", "open")])]).unwrap();
}

#[test]
fn a_member_inserted_earlier_in_the_batch_lets_the_note_in() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_team(dir.path());
    assert_denied(db.write(&root(), vec![note_add(&test_id("r1"), &test_id("p2"))]), "notes", "create");
    // no member row for root existed before the batch: the create rule sees the batch's first op
    db.write(&root(), vec![member_add(&test_id("m_root"), &test_id("p2"), &test_id("root")), note_add(&test_id("r1"), &test_id("p2"))])
        .unwrap();
    assert!(team_row(&db, "members", &test_id("m_root")).is_some() && team_row(&db, "notes", &test_id("r1")).is_some());
}

#[test]
fn a_member_deleted_earlier_in_the_batch_denies_the_note_and_nothing_of_the_batch_is_stored() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, commits) = open_team(dir.path());
    db.write(&root(), vec![member_add(&test_id("m_root"), &test_id("p1"), &test_id("root"))]).unwrap();
    let before = commits.lock().unwrap().len();
    assert_denied(
        db.write(&root(), vec![team_remove("members", &test_id("m_root")), note_add(&test_id("r1"), &test_id("p1"))]),
        "notes",
        "create",
    );
    assert!(team_row(&db, "members", &test_id("m_root")).is_some(), "the delete of the failed batch is rolled back");
    assert!(team_row(&db, "notes", &test_id("r1")).is_none());
    assert_eq!(commits.lock().unwrap().len(), before, "a failed batch makes no commit");
}

#[test]
fn an_update_rule_with_exists_allows_a_member_and_checks_the_merged_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_team(dir.path());
    db.write(&alice(), vec![note_add(&test_id("n1"), &test_id("p1"))]).unwrap();
    db.write(&alice(), vec![note_set(&test_id("n1"), &[("title", "b")])]).unwrap();
    assert_denied(db.write(&bob(), vec![note_set(&test_id("n1"), &[("title", "c")])]), "notes", "update");
    // the stored row passes (alice is a member of p1); the merged row is in p2, where she is not
    assert_denied(db.write(&alice(), vec![note_set(&test_id("n1"), &[("project", &test_id("p2"))])]), "notes", "update");
    let stored = team_row(&db, "notes", &test_id("n1")).unwrap();
    assert_eq!((&stored["project"], &stored["title"]), (&text(&test_id("p1")), &text("b")), "the row is unchanged");
}

#[test]
fn an_update_of_a_note_in_a_project_that_the_user_left_is_denied_by_the_stored_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_team(dir.path());
    db.write(&alice(), vec![note_add(&test_id("n1"), &test_id("p1"))]).unwrap();
    db.write(
        &root(),
        vec![member_add(&test_id("m_alice2"), &test_id("p2"), &test_id("alice")), team_remove("members", &test_id("m_alice"))],
    )
    .unwrap();
    // the merged row (in p2) would pass; the stored row (in p1) does not
    assert_denied(db.write(&alice(), vec![note_set(&test_id("n1"), &[("project", &test_id("p2"))])]), "notes", "update");
    assert_eq!(team_row(&db, "notes", &test_id("n1")).unwrap()["project"], text(&test_id("p1")));
}

#[test]
fn a_delete_rule_with_exists_is_checked_on_the_stored_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_team(dir.path());
    db.write(&alice(), vec![note_add(&test_id("n1"), &test_id("p1"))]).unwrap();
    assert_denied(db.write(&bob(), vec![team_remove("notes", &test_id("n1"))]), "notes", "delete");
    db.write(&root(), vec![team_remove("members", &test_id("m_alice"))]).unwrap();
    assert_denied(db.write(&alice(), vec![team_remove("notes", &test_id("n1"))]), "notes", "delete");
    assert!(team_row(&db, "notes", &test_id("n1")).is_some());
    db.write(&root(), vec![member_add(&test_id("m_alice3"), &test_id("p1"), &test_id("alice"))]).unwrap();
    db.write(&alice(), vec![team_remove("notes", &test_id("n1"))]).unwrap();
    assert!(team_row(&db, "notes", &test_id("n1")).is_none());
}

#[test]
fn a_hook_can_move_a_note_after_the_create_rule_with_exists_ran() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_team(dir.path());
    let move_to_p2 = |mut row: Row| {
        row.insert("project".into(), Value::Text(test_id("p2")));
        Ok(row)
    };
    // as for a pure rule: the rule runs on the client's row before the hook, and is not run again
    before::write(&db, &alice(), None, &[team("notes")], vec![note_add(&test_id("n1"), &test_id("p1"))], Box::new(move_to_p2)).unwrap();
    assert_eq!(team_row(&db, "notes", &test_id("n1")).unwrap()["project"], text(&test_id("p2")));
}

/// The statements that the writer connection runs, recorded by the trace callback of one test.
static STATEMENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn record(event: rusqlite::trace::TraceEvent<'_>) {
    if let rusqlite::trace::TraceEvent::Stmt(_, sql) = event {
        STATEMENTS.lock().unwrap().push(sql.to_string());
    }
}

#[test]
fn a_rule_with_exists_runs_one_select_for_each_check_and_a_pure_rule_none() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _) = open_team(dir.path());
    db.with_writer(|conn| conn.trace_v2(rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT, Some(record))).unwrap();
    let run = |user: User, op: Op| {
        STATEMENTS.lock().unwrap().clear();
        db.write(&user, vec![op]).unwrap();
        std::mem::take(&mut *STATEMENTS.lock().unwrap())
    };
    let rule_queries = |statements: &[String]| statements.iter().filter(|sql| sql.contains(" AS o0 ")).count();
    // both inserts have one relation to check and one row to insert; only the note's rule has exists
    let pure = run(root(), member_add(&test_id("m_bob"), &test_id("p1"), &test_id("bob")));
    let with_exists = run(alice(), note_add(&test_id("n1"), &test_id("p1")));
    assert_eq!(rule_queries(&pure), 0, "{pure:#?}");
    assert_eq!(rule_queries(&with_exists), 1, "{with_exists:#?}");
    assert_eq!(with_exists.len(), pure.len() + 1, "{pure:#?} {with_exists:#?}");
    assert!(
        with_exists.iter().any(|sql| sql.starts_with("SELECT (EXISTS (SELECT 1 FROM \"team_members\" AS o0 WHERE")),
        "{with_exists:#?}"
    );
    // an update checks the stored row and the merged row; a delete the stored row
    assert_eq!(rule_queries(&run(alice(), note_set(&test_id("n1"), &[("title", "b")]))), 2);
    assert_eq!(rule_queries(&run(alice(), team_remove("notes", &test_id("n1")))), 1);
}

// ---- A rule whose exists reads its own collection: "no double booking" ----

fn slots_schema() -> Schema {
    let free = r#"{"_not":{"_exists":{"_collection":"slots","_on":{"hour":{"_field":"hour"},"room":{"_field":"room"}}}}}"#;
    let json = format!(
        r#"{{"formatVersion":7,"collections":{{
            "slots":{{"fields":{{"room":{{"type":"text","required":true}},"hour":{{"type":"int","required":true}},"label":{{"type":"text","required":false}}}},
                "indexes":[],"rules":{{"read":{{}},"create":{free},"update":{free},"delete":{free}}}}}}}}}"#
    );
    Schema::from_compiled(&PackageName::parse("book").unwrap(), &json).unwrap()
}

fn slots() -> CollectionName {
    CollectionName::parse("book/slots").unwrap()
}

fn slot(id: &str, room: &str, hour: i64) -> Op {
    Op::Insert { collection: slots(), row: values(&[("id", text(id)), ("room", text(room)), ("hour", Value::Int(hour))]) }
}

fn slot_ids(db: &Database) -> Vec<Value> {
    db.query(&alice(), &slots(), None).unwrap().rows.into_iter().map(|row| row["id"].clone()).collect()
}

fn open_slots(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), slots_schema(), Options::default()).unwrap();
    create_tables(&db, &support::ddl(&slots_schema()));
    db
}

#[test]
fn a_create_rule_that_reads_its_own_collection_sees_the_stored_rows_and_not_the_new_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_slots(dir.path());
    // a free slot: the new row does not see itself, although after the insert it exists
    db.write(&alice(), vec![slot(&test_id("s1"), "a", 9)]).unwrap();
    // the same room and hour again is denied; another hour passes
    let error = db.write(&alice(), vec![slot(&test_id("s2"), "a", 9)]).unwrap_err();
    assert_eq!(error, WriteError::RuleDenied { collection: slots(), op: "create" });
    db.write(&alice(), vec![slot(&test_id("s3"), "a", 10)]).unwrap();
    // in one batch the second insert sees the first one's row: the batch fails and stores nothing
    let error = db.write(&alice(), vec![slot(&test_id("s4"), "b", 9), slot(&test_id("s5"), "b", 9)]).unwrap_err();
    assert_eq!(error, WriteError::RuleDenied { collection: slots(), op: "create" });
    assert_eq!(slot_ids(&db), vec![text(&test_id("s1")), text(&test_id("s3"))]);
}

/// In both update checks (stored row and merged row) an `exists` on the rule's own collection leaves out
/// the row being updated: "no other slot has my room and hour" asks about the OTHER slots.
#[test]
fn an_update_rule_that_reads_its_own_collection_leaves_out_the_row_being_updated() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_slots(dir.path());
    db.write(&alice(), vec![slot(&test_id("s1"), "a", 9), slot(&test_id("s2"), "a", 10)]).unwrap();
    let update = |set: Row| db.write(&alice(), vec![Op::Update { collection: slots(), id: test_id("s1").into(), set }]);
    // another field, same room and hour: only the row itself has them
    update(values(&[("label", text("standup"))])).unwrap();
    // onto a taken room and hour: s2 has them
    assert_eq!(update(values(&[("hour", Value::Int(10))])).unwrap_err(), WriteError::RuleDenied { collection: slots(), op: "update" });
    // to a free hour
    update(values(&[("hour", Value::Int(11))])).unwrap();
    let stored = db.query(&alice(), &slots(), None).unwrap().rows;
    assert_eq!(
        (stored[0]["label"].clone(), stored[0]["hour"].clone(), stored[0]["_version"].clone()),
        (text("standup"), Value::Int(11), Value::Int(3))
    );
}

/// The delete check keeps the plain form: an `exists` on the rule's own collection counts the row
/// itself. So "no slot has my room and hour" is false for every stored slot, and the delete is denied.
#[test]
fn a_delete_rule_that_reads_its_own_collection_counts_the_row_itself() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_slots(dir.path());
    db.write(&alice(), vec![slot(&test_id("s1"), "a", 9)]).unwrap();
    let error = db.write(&alice(), vec![Op::Delete { collection: slots(), id: test_id("s1").into() }]).unwrap_err();
    assert_eq!(error, WriteError::RuleDenied { collection: slots(), op: "delete" });
    assert_eq!(slot_ids(&db), vec![text(&test_id("s1"))]);
}

#[test]
fn an_insert_with_an_id_that_is_no_ulid_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    for bad in [
        "n1",
        "01aryz6s41tsv4rrffq69g5fav",
        "01ARYZ6S41TSV4RRFFQ69G5FA",
        "01ARYZ6S41TSV4RRFFQ69G5FAVX",
        "8ZZZZZZZZZZZZZZZZZZZZZZZZZ",
        "01ARYZ6S41TSV4RRFFQ69G5FAI",
        "01ARYZ6S41TSV4RRFFQ69G5FAL",
        "01ARYZ6S41TSV4RRFFQ69G5FAO",
        "01ARYZ6S41TSV4RRFFQ69G5FAU",
    ] {
        let error = db.write(&alice(), vec![insert(bad, "x", false, &test_id("alice"))]).unwrap_err();
        let WriteError::InvalidRow { message, .. } = &error else { panic!("{error:?}") };
        assert_eq!(message, "the id must be a ULID (26 characters, upper case)");
        assert_eq!(error.code(), "invalid_row");
        assert!(!error.to_string().contains(bad), "the message holds the value: {error}");
    }
    assert!(db.query(&alice(), &notes(), None).unwrap().rows.is_empty());
}

/// A row that an older build stored with another id can still be updated and deleted: the id is
/// checked on an insert only.
#[test]
fn an_update_of_a_row_is_not_checked_again() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let conn = ferrobase_data::connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    conn.execute("INSERT INTO notes_notes (id, title, private, owner) VALUES ('legacy', 'Old', 0, ?1)", [test_id("alice")]).unwrap();
    let set: Row = [("title".to_string(), Value::Text("New".into()))].into();
    db.write(&alice(), vec![Op::Update { collection: notes(), id: "legacy".into(), set }]).unwrap();
    let rows = db.query(&alice(), &notes(), None).unwrap().rows;
    assert_eq!((rows.len(), &rows[0]["title"]), (1, &Value::Text("New".into())));
    db.write(&alice(), vec![Op::Delete { collection: notes(), id: "legacy".into() }]).unwrap();
    assert!(db.query(&alice(), &notes(), None).unwrap().rows.is_empty());
}

/// The backup owner id (ruling 1 of the final review of 1e-6): made once, kept by a new database id, replaced only by
/// its own call (a restore).
#[test]
fn the_backup_owner_id_outlives_a_new_database_id() {
    let dir = ferrobase_testlog::private_tempdir();
    let db_dir = dir.path().join("db");
    let db = Database::open(&db_dir, schema(), Options::default()).unwrap();
    assert_eq!(db.backup_owner_id().unwrap(), None, "a new database has no backup owner id");
    let made = db.with_writer(|conn| ferrobase_data::ensure_backup_owner_id(conn).unwrap()).unwrap();
    assert_eq!(made.len(), 32);
    assert!(made.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()), "{made}");
    assert_eq!(db.backup_owner_id().unwrap().as_deref(), Some(made.as_str()));
    let again = db.with_writer(|conn| ferrobase_data::ensure_backup_owner_id(conn).unwrap()).unwrap();
    assert_eq!(again, made, "a second call keeps the id");
    let database_id = db.database_id().unwrap();
    db.with_writer(|conn| ferrobase_data::replace_database_id(conn).unwrap()).unwrap();
    assert_ne!(db.database_id().unwrap(), database_id);
    assert_eq!(db.backup_owner_id().unwrap().as_deref(), Some(made.as_str()), "a new database id keeps the backup owner id");
    let replaced = db.with_writer(|conn| ferrobase_data::replace_backup_owner_id(conn).unwrap()).unwrap();
    assert_ne!(replaced, made);
    assert_eq!(db.backup_owner_id().unwrap(), Some(replaced));
}

#[test]
fn open_refuses_a_data_directory_with_a_cut_restore_and_makes_no_file() {
    use ferrobase_data::restore_marker::{CutRestore, RESTORE_MARKER};
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("restore")).unwrap();
    std::fs::write(data.join(RESTORE_MARKER), CutRestore::render("20251214T030000Z-manual-00000000", true, true)).unwrap();
    let db_dir = data.join("db");
    let error = Database::open(&db_dir, schema(), Options::default()).err().expect("the open must fail");
    assert!(
        matches!(&error, ferrobase_data::OpenError::RestoreCut { set, replace: true, pre_migration: true } if set == "20251214T030000Z-manual-00000000"),
        "{error:?}"
    );
    assert!(error.to_string().contains("--replace"), "{error}");
    assert!(!db_dir.exists(), "the refused open made the database directory");
    // Without the marker it opens.
    std::fs::remove_file(data.join(RESTORE_MARKER)).unwrap();
    Database::open(&db_dir, schema(), Options::default()).unwrap();
}
