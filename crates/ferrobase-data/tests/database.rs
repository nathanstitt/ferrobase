use std::path::Path;

use ferrobase_data::{Database, Expr, Options, QueryError, Scalar, Schema, Snapshot, User};

const SCHEMA: &str = r#"{
    "collections": {
        "notes": {
            "fields": { "id": "text", "title": "text", "private": "bool", "owner": "text" },
            "rules": {
                "read": { "or": [{ "eq": [{ "field": "private" }, { "value": false }] }, { "eq": [{ "field": "owner" }, { "user": "id" }] }] },
                "create": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "update": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "delete": { "eq": [{ "field": "owner" }, { "user": "id" }] }
            }
        }
    }
}"#;

const MIGRATION: &str = "CREATE TABLE notes (id TEXT PRIMARY KEY, title TEXT NOT NULL, private INTEGER NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1);";

pub fn open(dir: &Path) -> Database {
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(migrations.join("0001_notes.sql"), MIGRATION).unwrap();
    let db = Database::open(&dir.join("data"), Schema::from_json(SCHEMA).unwrap(), Options::default()).unwrap();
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
    let snapshot = db.query(&alice(), "notes", None).unwrap();
    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.seq, 0);
    assert_eq!(db.seq(), 0);
}

#[test]
fn a_query_on_an_unknown_collection_fails_with_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    assert!(matches!(db.query(&alice(), "nope", None), Err(QueryError::UnknownCollection(name)) if name == "nope"));
}

#[test]
fn a_filter_cannot_use_a_user_value_or_an_unknown_field() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let with_user = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::User("id".into())));
    assert!(matches!(db.query(&alice(), "notes", Some(&with_user)), Err(QueryError::InvalidExpression(_))));
    let unknown = Expr::Eq(Box::new(Expr::Field("nope".into())), Box::new(Expr::Value(Scalar::Int(1))));
    assert!(matches!(db.query(&alice(), "notes", Some(&unknown)), Err(QueryError::InvalidExpression(_))));
}

#[test]
fn a_schema_with_a_bad_name_or_a_rule_on_an_unknown_field_is_refused() {
    assert!(Schema::from_json(r#"{"collections":{"Notes; DROP":{"fields":{"id":"text"},"rules":{}}}}"#).is_err());
    assert!(Schema::from_json(r#"{"collections":{"notes":{"fields":{"id":"text"},"rules":{"read":{"eq":[{"field":"nope"},{"value":1}]}}}}}"#).is_err());
    assert!(Schema::from_json(r#"{"collections":{"notes":{"fields":{"title":"text"},"rules":{}}}}"#).is_err(), "a collection needs an id field");
}

#[test]
fn the_read_rule_hides_rows_and_the_filter_narrows_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    // Seeded through a second connection: Task 4 adds the write path.
    let conn = rusqlite::Connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    conn.execute_batch("INSERT INTO notes (id, title, private, owner) VALUES ('1','mine',1,'alice'),('2','hers',1,'bob'),('3','open',0,'bob');")
        .unwrap();
    let ids = |snapshot: &Snapshot| -> Vec<Scalar> { snapshot.rows.iter().map(|r| r["id"].clone()).collect() };
    let all = db.query(&alice(), "notes", None).unwrap();
    assert_eq!(ids(&all), vec![Scalar::Text("1".into()), Scalar::Text("3".into())]);
    let only_bob = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::Value(Scalar::Text("bob".into()))));
    let snapshot = db.query(&alice(), "notes", Some(&only_bob)).unwrap();
    assert_eq!(ids(&snapshot), vec![Scalar::Text("3".into())]);
    assert_eq!(snapshot.rows[0]["private"], Scalar::Bool(false));
    assert_eq!(snapshot.rows[0]["_version"], Scalar::Int(1));
}
