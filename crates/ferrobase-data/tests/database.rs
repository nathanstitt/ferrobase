//! The database: rules, writes, hooks, migrations, the change feed and the table check.
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};

use ferrobase_data::{
    Collection, CollectionName, Commit, Database, Expr, Field, FieldType, HookError, Hooks, Op, Options, PackageName, QueryError, Row,
    Rules, Scalar, Schema, Snapshot, User, Value, WriteError,
};

const SCHEMA: &str = r#"{
    "formatVersion": 1,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "or": [{ "eq": [{ "field": "private" }, { "value": false }] }, { "eq": [{ "field": "owner" }, { "user": "id" }] }] },
                "create": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "update": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "delete": { "eq": [{ "field": "owner" }, { "user": "id" }] }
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
                "read": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "create": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "update": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "delete": { "eq": [{ "field": "owner" }, { "user": "id" }] }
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

const MIGRATION: &str = "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, title TEXT NOT NULL, private INTEGER NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1); CREATE TABLE notes_scores (id TEXT PRIMARY KEY, points INTEGER NOT NULL, ratio REAL NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1);";

/// A database in `dir` with the notes and scores tables migrated.
pub fn open(dir: &Path) -> Database {
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(migrations.join("0001_notes.sql"), MIGRATION).unwrap();
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    db.migrate("notes", &migrations).unwrap();
    db
}

fn alice() -> User {
    User { id: "alice".into() }
}

#[test]
fn a_migration_runs_one_time() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    assert_eq!(db.migrate("notes", &dir.path().join("migrations")).unwrap(), Vec::<String>::new());
}

#[test]
fn a_new_database_has_no_rows_and_sequence_zero() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let snapshot = db.query(&alice(), &notes(), None).unwrap();
    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.seq, 0);
    assert_eq!(db.seq().unwrap(), 0);
}

#[test]
fn a_query_on_an_unknown_collection_fails_with_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let nope = CollectionName::parse("notes/nope").unwrap();
    assert!(matches!(db.query(&alice(), &nope, None), Err(QueryError::UnknownCollection(name)) if name == nope));
}

#[test]
fn a_filter_cannot_use_a_user_value_or_an_unknown_field() {
    let dir = tempfile::tempdir().unwrap();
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
            r#"{{"formatVersion":1,"collections":{{"{name}":{{"fields":{{}},"indexes":[],"rules":{{"read":{read},"create":null,"update":null,"delete":null}}}}}}}}"#
        )
    };
    let package = PackageName::parse("notes").unwrap();
    assert!(Schema::from_compiled(&package, &compiled("Notes; DROP", "null")).is_err());
    assert!(Schema::from_compiled(&package, &compiled("notes", r#"{"eq":[{"field":"nope"},{"value":1}]}"#)).is_err());
    assert!(Schema::from_compiled(&package, &compiled("notes", "null")).is_ok());
}

#[test]
fn the_read_rule_hides_rows_and_the_filter_narrows_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    // Seeded through a second connection: Task 4 adds the write path.
    let conn = rusqlite::Connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    conn.execute_batch(
        "INSERT INTO notes_notes (id, title, private, owner) VALUES ('1','mine',1,'alice'),('2','hers',1,'bob'),('3','open',0,'bob');",
    )
    .unwrap();
    let ids = |snapshot: &Snapshot| -> Vec<Value> { snapshot.rows.iter().map(|r| r["id"].clone()).collect() };
    let all = db.query(&alice(), &notes(), None).unwrap();
    assert_eq!(ids(&all), vec![Value::Text("1".into()), Value::Text("3".into())]);
    let only_bob = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::Value(Scalar::Text("bob".into()))));
    let snapshot = db.query(&alice(), &notes(), Some(&only_bob)).unwrap();
    assert_eq!(ids(&snapshot), vec![Value::Text("3".into())]);
    assert_eq!(snapshot.rows[0]["private"], Value::Bool(false));
    assert_eq!(snapshot.rows[0]["_version"], Value::Int(1));
}

fn hand_built(collection: &str, field: &str) -> Schema {
    let text = Field { field_type: FieldType::Text, required: true, default: None };
    let fields = BTreeMap::from([("id".to_string(), text.clone()), (field.to_string(), text)]);
    let name = CollectionName::parse(collection).unwrap();
    Schema { collections: BTreeMap::from([(name, Collection { fields, indexes: Vec::new(), rules: Rules::default() })]) }
}

#[test]
fn open_refuses_a_hand_built_schema_with_a_bad_name() {
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
    let migrations = dir.path().join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(
        migrations.join("0001_secrets.sql"),
        "CREATE TABLE secrets_secrets (id TEXT PRIMARY KEY, body TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1);",
    )
    .unwrap();
    let compiled = r#"{"formatVersion":1,"collections":{"secrets":{"fields":{"body":{"type":"text","required":true}},"indexes":[],"rules":{"read":null,"create":null,"update":null,"delete":null}}}}"#;
    let schema = Schema::from_compiled(&PackageName::parse("secrets").unwrap(), compiled).unwrap();
    let secrets = CollectionName::parse("secrets/secrets").unwrap();
    let db = Database::open(&dir.path().join("data"), schema, Options::default()).unwrap();
    db.migrate("secrets", &migrations).unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    conn.execute_batch("INSERT INTO secrets_secrets (id, body) VALUES ('1','x');").unwrap();
    assert!(db.query(&alice(), &secrets, None).unwrap().rows.is_empty());
    let filter = Expr::Eq(Box::new(Expr::Field("id".into())), Box::new(Expr::Value(Scalar::Text("1".into()))));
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
    User { id: "bob".into() }
}

/// Opens a database that records each commit.
fn open_recording(dir: &Path, hooks: ferrobase_data::HooksFactory) -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(migrations.join("0001_notes.sql"), MIGRATION).unwrap();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { hooks, on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)) };
    let db = Database::open(&dir.join("data"), schema(), options).unwrap();
    db.migrate("notes", &migrations).unwrap();
    (db, commits)
}

#[test]
fn an_insert_is_stored_and_gets_sequence_one_and_one_change() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), Box::new(|| Box::new(ferrobase_data::NoHooks)));
    assert_eq!(db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap(), 1);
    let snapshot = db.query(&alice(), &notes(), None).unwrap();
    assert_eq!(snapshot.seq, 1);
    assert_eq!(snapshot.rows.len(), 1);
    assert_eq!(snapshot.rows[0]["title"], Value::Text("First".into()));
    assert_eq!(snapshot.rows[0]["private"], Value::Bool(false));
    assert_eq!(snapshot.rows[0]["_version"], Value::Int(1));
    let commits = commits.lock().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].seq, 1);
    assert!(commits[0].changes[0].old.is_none());
    assert_eq!(commits[0].changes[0].new.as_ref().unwrap()["id"], Value::Text("n1".into()));
}

#[test]
fn the_create_rule_denies_a_row_for_another_owner() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let error = db.write(&alice(), vec![insert("n1", "Not mine", false, "bob")]).unwrap_err();
    assert_eq!(error.code(), "rule_denied");
}

#[test]
fn the_read_rule_hides_a_private_note_from_another_user() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.write(&alice(), vec![insert("n1", "Public", false, "alice"), insert("n2", "Secret", true, "alice")]).unwrap();
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows.len(), 2);
    let for_bob = db.query(&bob(), &notes(), None).unwrap().rows;
    assert_eq!(for_bob.len(), 1);
    assert_eq!(for_bob[0]["id"], Value::Text("n1".into()));
}

#[test]
fn an_update_changes_the_row_raises_the_version_and_reports_old_and_new() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), Box::new(|| Box::new(ferrobase_data::NoHooks)));
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    let set: Row = [("private".to_string(), Value::Bool(true))].into();
    assert_eq!(db.write(&alice(), vec![Op::Update { collection: notes(), id: "n1".into(), set }]).unwrap(), 2);
    let change = &commits.lock().unwrap()[1].changes[0];
    assert_eq!(change.old.as_ref().unwrap()["private"], Value::Bool(false));
    assert_eq!(change.new.as_ref().unwrap()["private"], Value::Bool(true));
    assert_eq!(change.new.as_ref().unwrap()["_version"], Value::Int(2));
}

#[test]
fn another_user_cannot_update_or_delete_and_a_missing_row_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    let delete = Op::Delete { collection: notes(), id: "n1".into() };
    assert_eq!(db.write(&bob(), vec![delete]).unwrap_err().code(), "rule_denied");
    let missing = Op::Delete { collection: notes(), id: "nope".into() };
    assert_eq!(db.write(&alice(), vec![missing]).unwrap_err().code(), "not_found");
}

/// Review Focus 1.
#[test]
fn a_batch_with_a_failing_second_operation_stores_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), Box::new(|| Box::new(ferrobase_data::NoHooks)));
    let error = db.write(&alice(), vec![insert("n1", "Good", false, "alice"), insert("n2", "Bad", false, "bob")]).unwrap_err();
    assert_eq!(error.code(), "rule_denied");
    let snapshot = db.query(&alice(), &notes(), None).unwrap();
    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.seq, 0);
    assert!(commits.lock().unwrap().is_empty());
    assert_eq!(db.write(&alice(), vec![insert("n1", "Good", false, "alice")]).unwrap(), 1, "the sequence number did not move");
}

#[test]
fn a_duplicate_id_is_a_conflict_and_a_wrong_type_or_unknown_field_is_an_invalid_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    assert_eq!(db.write(&alice(), vec![insert("n1", "Again", false, "alice")]).unwrap_err().code(), "conflict");
    let mut wrong_type = note("n2", "x", false, "alice");
    wrong_type.insert("title".into(), Value::Int(5));
    let error = db.write(&alice(), vec![Op::Insert { collection: notes(), row: wrong_type }]).unwrap_err();
    assert_eq!(error.code(), "invalid_row");
    assert!(error.to_string().contains("title"), "{error}");
    let mut unknown = note("n3", "x", false, "alice");
    unknown.insert("nope".into(), Value::Int(5));
    assert_eq!(db.write(&alice(), vec![Op::Insert { collection: notes(), row: unknown }]).unwrap_err().code(), "invalid_row");
}

/// Review Focus 4.
#[test]
fn a_title_with_quotes_sql_text_and_emoji_is_stored_as_written() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let title = "Robert'); DROP TABLE notes;-- \"quoted\" 🚀 é";
    db.write(&alice(), vec![insert("n1", title, false, "alice")]).unwrap();
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows[0]["title"], Value::Text(title.into()));
}

struct TrimOrReject;

impl Hooks for TrimOrReject {
    fn before_create(&mut self, _collection: &CollectionName, mut row: Row) -> Result<Row, HookError> {
        let Some(Value::Text(title)) = row.get("title").cloned() else { return Ok(row) };
        if title.trim().is_empty() {
            return Err(HookError::Rejected("A note needs a title".into()));
        }
        row.insert("title".into(), Value::Text(title.trim().to_string()));
        Ok(row)
    }
    fn before_update(&mut self, _collection: &CollectionName, new: Row, _old: &Row) -> Result<Row, HookError> {
        Ok(new)
    }
}

#[test]
fn a_hook_can_change_the_row_or_reject_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_recording(dir.path(), Box::new(|| Box::new(TrimOrReject)));
    db.write(&alice(), vec![insert("n1", "  padded  ", false, "alice")]).unwrap();
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows[0]["title"], Value::Text("padded".into()));
    let error = db.write(&alice(), vec![insert("n2", "   ", false, "alice")]).unwrap_err();
    assert_eq!(error.code(), "hook_rejected");
    assert!(matches!(error, WriteError::HookRejected(message) if message == "A note needs a title"));
}

#[test]
fn a_hooks_result_is_stored_with_no_second_rule_check() {
    struct StealOwner;
    impl Hooks for StealOwner {
        fn before_create(&mut self, _c: &CollectionName, mut row: Row) -> Result<Row, HookError> {
            row.insert("owner".into(), Value::Text("bob".into()));
            Ok(row)
        }
        fn before_update(&mut self, _c: &CollectionName, new: Row, _old: &Row) -> Result<Row, HookError> {
            Ok(new)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_recording(dir.path(), Box::new(|| Box::new(StealOwner)));
    // A hook is full-trust server code (the overall design, "Packages: full trust"): the rule runs on the
    // client's row before the hook, and the hook's result is stored. The test fixes this behaviour.
    db.write(&alice(), vec![insert("n1", "x", false, "alice")]).unwrap();
    assert_eq!(db.query(&bob(), &notes(), None).unwrap().rows[0]["owner"], Value::Text("bob".into()));
}

#[test]
fn a_migration_makes_no_change_event_and_does_not_move_the_sequence_number() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), Box::new(|| Box::new(ferrobase_data::NoHooks)));
    let migrations = dir.path().join("migrations");
    std::fs::write(
        migrations.join("0002_seed.sql"),
        "INSERT INTO notes_notes (id, title, private, owner) VALUES ('seed', 'Seed', 0, 'alice');",
    )
    .unwrap();
    db.migrate("notes", &migrations).unwrap();
    assert_eq!(db.seq().unwrap(), 0);
    assert!(commits.lock().unwrap().is_empty());
    assert_eq!(db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap(), 1);
    let commits = commits.lock().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].changes.len(), 1, "the migration's row change did not leak into the next commit");
}

#[test]
fn a_delete_reports_the_old_row_and_a_batch_keeps_the_order_of_its_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), Box::new(|| Box::new(ferrobase_data::NoHooks)));
    db.write(&alice(), vec![insert("n2", "Second", false, "alice"), insert("n1", "First", false, "alice")]).unwrap();
    db.write(&alice(), vec![Op::Delete { collection: notes(), id: "n1".into() }]).unwrap();
    assert!(db.query(&alice(), &notes(), None).unwrap().rows.iter().all(|r| r["id"] != Value::Text("n1".into())));
    let commits = commits.lock().unwrap();
    let ids: Vec<_> = commits[0].changes.iter().map(|c| c.new.as_ref().unwrap()["id"].clone()).collect();
    assert_eq!(ids, vec![Value::Text("n2".into()), Value::Text("n1".into())]);
    let deleted = &commits[1].changes[0];
    assert!(deleted.new.is_none());
    assert_eq!(deleted.old.as_ref().unwrap()["id"], Value::Text("n1".into()));
}

fn plain() -> ferrobase_data::HooksFactory {
    Box::new(|| Box::new(ferrobase_data::NoHooks))
}

fn ids(commit: &Commit) -> Vec<Value> {
    commit.changes.iter().map(|c| c.new.as_ref().unwrap()["id"].clone()).collect()
}

#[test]
fn a_panicking_hook_fails_that_batch_and_the_writer_keeps_running() {
    struct PanicOnce(bool);
    impl Hooks for PanicOnce {
        fn before_create(&mut self, _c: &CollectionName, row: Row) -> Result<Row, HookError> {
            if !self.0 {
                self.0 = true;
                panic!("boom");
            }
            Ok(row)
        }
        fn before_update(&mut self, _c: &CollectionName, new: Row, _old: &Row) -> Result<Row, HookError> {
            Ok(new)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), Box::new(|| Box::new(PanicOnce(false))));
    let error = db.write(&alice(), vec![insert("n1", "x", false, "alice")]).unwrap_err();
    assert_eq!(error.code(), "hook_rejected");
    assert!(error.to_string().contains("the hook panicked: boom"), "{error}");
    assert!(db.query(&alice(), &notes(), None).unwrap().rows.is_empty());
    assert_eq!(db.write(&alice(), vec![insert("n1", "x", false, "alice")]).unwrap(), 1);
    db.migrate("notes", &dir.path().join("migrations")).unwrap();
    assert_eq!(commits.lock().unwrap().len(), 1);
}

#[test]
fn a_panicking_on_commit_does_not_change_the_reply_or_stop_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let migrations = dir.path().join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(migrations.join("0001_notes.sql"), MIGRATION).unwrap();
    let calls = Arc::new(Mutex::new(0));
    let counter = calls.clone();
    let options = Options {
        hooks: plain(),
        on_commit: Box::new(move |_| {
            let mut n = counter.lock().unwrap();
            *n += 1;
            if *n == 1 {
                drop(n);
                panic!("listener failed");
            }
        }),
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    db.migrate("notes", &migrations).unwrap();
    assert_eq!(db.write(&alice(), vec![insert("n1", "x", false, "alice")]).unwrap(), 1);
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows.len(), 1);
    assert_eq!(db.write(&alice(), vec![insert("n2", "y", false, "alice")]).unwrap(), 2);
}

#[test]
fn a_null_for_a_not_null_column_is_an_invalid_row_that_names_the_column() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let mut row = note("n1", "x", false, "alice");
    row.insert("title".into(), Value::Null);
    let error = db.write(&alice(), vec![Op::Insert { collection: notes(), row }]).unwrap_err();
    assert_eq!(error.code(), "invalid_row");
    assert!(error.to_string().contains("title"), "{error}");
}

#[test]
fn the_create_rule_runs_before_the_type_check() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let mut row = note("n1", "x", false, "bob");
    row.insert("title".into(), Value::Int(5));
    let error = db.write(&alice(), vec![Op::Insert { collection: notes(), row }]).unwrap_err();
    assert_eq!(error.code(), "rule_denied");
}

#[test]
fn an_update_cannot_give_a_row_to_another_user() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    let set: Row = [("owner".to_string(), Value::Text("bob".into()))].into();
    let error = db.write(&alice(), vec![Op::Update { collection: notes(), id: "n1".into(), set }]).unwrap_err();
    assert_eq!(error.code(), "rule_denied");
    assert_eq!(db.query(&alice(), &notes(), None).unwrap().rows[0]["owner"], Value::Text("alice".into()));
}

#[test]
fn an_empty_batch_returns_the_current_sequence_number_and_makes_no_commit() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), plain());
    assert_eq!(db.write(&alice(), vec![]).unwrap(), 0);
    db.write(&alice(), vec![insert("n1", "x", false, "alice")]).unwrap();
    assert_eq!(db.write(&alice(), vec![]).unwrap(), 1);
    assert_eq!(db.seq().unwrap(), 1);
    assert_eq!(commits.lock().unwrap().len(), 1);
}

#[test]
fn a_hook_timeout_is_hook_timeout() {
    struct Slow;
    impl Hooks for Slow {
        fn before_create(&mut self, _c: &CollectionName, _row: Row) -> Result<Row, HookError> {
            Err(HookError::Timeout)
        }
        fn before_update(&mut self, _c: &CollectionName, new: Row, _old: &Row) -> Result<Row, HookError> {
            Ok(new)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_recording(dir.path(), Box::new(|| Box::new(Slow)));
    assert_eq!(db.write(&alice(), vec![insert("n1", "x", false, "alice")]).unwrap_err().code(), "hook_timeout");
}

#[test]
fn an_update_with_an_id_in_set_is_an_invalid_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    let set: Row = [("id".to_string(), Value::Text("n9".into()))].into();
    let error = db.write(&alice(), vec![Op::Update { collection: notes(), id: "n1".into(), set }]).unwrap_err();
    assert_eq!(error.code(), "invalid_row");
}

#[test]
fn a_hook_that_rejects_an_update_leaves_the_row_unchanged() {
    struct RejectUpdate;
    impl Hooks for RejectUpdate {
        fn before_create(&mut self, _c: &CollectionName, row: Row) -> Result<Row, HookError> {
            Ok(row)
        }
        fn before_update(&mut self, _c: &CollectionName, _new: Row, _old: &Row) -> Result<Row, HookError> {
            Err(HookError::Rejected("no".into()))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_recording(dir.path(), Box::new(|| Box::new(RejectUpdate)));
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    let set: Row = [("title".to_string(), Value::Text("Changed".into()))].into();
    let error = db.write(&alice(), vec![Op::Update { collection: notes(), id: "n1".into(), set }]).unwrap_err();
    assert_eq!(error.code(), "hook_rejected");
    let rows = db.query(&alice(), &notes(), None).unwrap().rows;
    assert_eq!(rows[0]["title"], Value::Text("First".into()));
    assert_eq!(rows[0]["_version"], Value::Int(1));
}

#[test]
fn after_a_failed_batch_the_next_commit_has_only_its_own_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), plain());
    db.write(&alice(), vec![insert("n1", "Good", false, "alice"), insert("n2", "Bad", false, "bob")]).unwrap_err();
    db.write(&alice(), vec![insert("n3", "Own", false, "alice")]).unwrap();
    let commits = commits.lock().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(ids(&commits[0]), vec![Value::Text("n3".into())]);
}

fn score(id: &str, points: Value, ratio: Value) -> Op {
    let row: Row = [("id", Value::Text(id.into())), ("points", points), ("ratio", ratio), ("owner", Value::Text("alice".into()))]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    Op::Insert { collection: scores(), row }
}

#[test]
fn an_integer_for_a_real_field_is_stored_and_reported_as_real() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), plain());
    db.write(&alice(), vec![score("s1", Value::Int(1), Value::Int(2))]).unwrap();
    assert_eq!(db.query(&alice(), &scores(), None).unwrap().rows[0]["ratio"], Value::Real(2.0));
    assert_eq!(commits.lock().unwrap()[0].changes[0].new.as_ref().unwrap()["ratio"], Value::Real(2.0));
}

#[test]
fn a_real_for_an_int_field_is_an_invalid_row_that_names_the_field() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    for value in [Value::Real(2.5), Value::Real(2.0)] {
        let error = db.write(&alice(), vec![score("s1", value, Value::Real(1.0))]).unwrap_err();
        assert_eq!(error.code(), "invalid_row");
        assert!(error.to_string().contains("points"), "{error}");
    }
}

#[test]
fn a_hook_result_with_an_integer_for_a_real_field_is_stored_as_real() {
    struct IntRatio;
    impl Hooks for IntRatio {
        fn before_create(&mut self, _c: &CollectionName, mut row: Row) -> Result<Row, HookError> {
            row.insert("ratio".into(), Value::Int(3));
            Ok(row)
        }
        fn before_update(&mut self, _c: &CollectionName, new: Row, _old: &Row) -> Result<Row, HookError> {
            Ok(new)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_recording(dir.path(), Box::new(|| Box::new(IntRatio)));
    db.write(&alice(), vec![score("s1", Value::Int(1), Value::Real(1.0))]).unwrap();
    assert_eq!(db.query(&alice(), &scores(), None).unwrap().rows[0]["ratio"], Value::Real(3.0));
}

#[test]
fn a_hook_sees_an_integer_for_a_real_field_as_real() {
    struct Sees(Arc<Mutex<Vec<Value>>>);
    impl Hooks for Sees {
        fn before_create(&mut self, _c: &CollectionName, row: Row) -> Result<Row, HookError> {
            self.0.lock().unwrap().push(row["ratio"].clone());
            Ok(row)
        }
        fn before_update(&mut self, _c: &CollectionName, new: Row, _old: &Row) -> Result<Row, HookError> {
            Ok(new)
        }
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_recording(dir.path(), Box::new(move || Box::new(Sees(sink))));
    db.write(&alice(), vec![score("s1", Value::Int(1), Value::Int(2))]).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![Value::Real(2.0)]);
}

/// Opens the notes schema on a table made by `migration` instead of the usual one.
fn open_notes_table(dir: &Path, migration: &str) -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(migrations.join("0001_notes.sql"), migration).unwrap();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { hooks: plain(), on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)) };
    let schema = schema();
    let db = Database::open(&dir.join("data"), schema, options).unwrap();
    db.migrate("notes", &migrations).unwrap();
    (db, commits)
}

const NOCASE_MIGRATION: &str = "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, title TEXT COLLATE NOCASE NOT NULL, private INTEGER NOT NULL, owner TEXT COLLATE NOCASE NOT NULL, _version INTEGER NOT NULL DEFAULT 1); CREATE TABLE notes_scores (id TEXT PRIMARY KEY, points INTEGER NOT NULL, ratio REAL NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1);";

#[test]
fn a_nocase_column_still_compares_by_bytes_in_a_query() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_notes_table(dir.path(), NOCASE_MIGRATION);
    db.write(&alice(), vec![insert("n1", "B", true, "alice")]).unwrap();
    // The read rule is `private = false OR owner = user.id`: "ALICE" is not "alice".
    assert_eq!(db.query(&User { id: "ALICE".into() }, &notes(), None).unwrap().rows.len(), 0);
    let title = |op: fn(Box<Expr>, Box<Expr>) -> Expr, value: &str| {
        op(Box::new(Expr::Field("title".into())), Box::new(Expr::Value(Scalar::Text(value.into()))))
    };
    // By bytes "B" < "a"; case-blind it would be the other way round.
    for (filter, expected) in [(title(Expr::Lt, "a"), 1), (title(Expr::Gt, "a"), 0), (title(Expr::Eq, "b"), 0), (title(Expr::Ne, "b"), 1)] {
        let rows = db.query(&alice(), &notes(), Some(&filter)).unwrap().rows;
        assert_eq!(rows.len(), expected, "{filter:?}");
        let row = note("n1", "B", true, "alice");
        assert_eq!(filter.eval(&row, &alice()), expected == 1, "eval of {filter:?}");
    }
}

#[test]
fn a_change_carries_the_same_keys_as_a_snapshot_row_when_the_table_has_more_columns() {
    let dir = tempfile::tempdir().unwrap();
    let extra = MIGRATION.replace("owner TEXT NOT NULL, _version", "owner TEXT NOT NULL, secret TEXT DEFAULT 'hidden', _version");
    let (db, commits) = open_notes_table(dir.path(), &extra);
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    db.write(
        &alice(),
        vec![Op::Update { collection: notes(), id: "n1".into(), set: [("title".to_string(), Value::Text("Second".into()))].into() }],
    )
    .unwrap();
    let snapshot_keys: Vec<String> = db.query(&alice(), &notes(), None).unwrap().rows[0].keys().cloned().collect();
    assert!(!snapshot_keys.contains(&"secret".to_string()));
    let commits = commits.lock().unwrap();
    let insert_change = &commits[0].changes[0];
    let update_change = &commits[1].changes[0];
    for row in [insert_change.new.as_ref(), update_change.old.as_ref(), update_change.new.as_ref()] {
        let keys: Vec<String> = row.expect("the row is sent").keys().cloned().collect();
        assert_eq!(keys, snapshot_keys);
    }
}

fn check_message(migration: &str) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_notes_table(dir.path(), migration);
    db.check_tables().err().map(|error| format!("{error:#}"))
}

#[test]
fn the_table_check_names_the_collection_and_the_missing_column() {
    assert_eq!(check_message(MIGRATION), None);
    let scores = "CREATE TABLE notes_scores (id TEXT PRIMARY KEY, points INTEGER NOT NULL, ratio REAL NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1);";
    let cases = [
        (scores.to_string(), "\"notes/notes\"", "no table"),
        (MIGRATION.replace("title TEXT NOT NULL, ", ""), "\"notes/notes\"", "\"title\""),
        (
            MIGRATION.replace("CREATE TABLE notes_notes (id TEXT PRIMARY KEY, ", "CREATE TABLE notes_notes (key TEXT PRIMARY KEY, "),
            "\"notes/notes\"",
            "\"id\"",
        ),
        (
            MIGRATION.replace(", _version INTEGER NOT NULL DEFAULT 1); CREATE TABLE notes_scores", "); CREATE TABLE notes_scores"),
            "\"notes/notes\"",
            "\"_version\"",
        ),
    ];
    for (migration, collection, column) in cases {
        let message = check_message(&migration).unwrap_or_else(|| panic!("no error for {migration}"));
        assert!(message.contains(collection) && message.contains(column), "{message}");
    }
}

#[test]
fn a_change_names_the_collection_of_its_table() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), plain());
    let points = Value::Int(1);
    db.write(&alice(), vec![insert("n1", "First", false, "alice"), score("s1", points, Value::Real(0.5))]).unwrap();
    let commits = commits.lock().unwrap();
    let collections: Vec<&CollectionName> = commits[0].changes.iter().map(|change| &change.collection).collect();
    assert_eq!(collections, vec![&notes(), &scores()]);
}
