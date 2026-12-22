//! `Database::write_checked`: the versions that the caller read, beside the ops. A row whose `_version` is another one
//! is `stale`; a row that the user cannot see stays `not_found` with any version (no existence oracle).
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use ferrobase_data::{Authority, CollectionName, Database, Op, Options, Origin, PackageName, Row, RowId, Schema, User, Value, test_id};

use crate::support;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": true }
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

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn bob() -> User {
    ferrobase_data::test_user(test_id("bob"), "member")
}

fn open(dir: &Path) -> Database {
    let db =
        Database::open(&dir.join("data"), schema(), Options { durability: ferrobase_data::Durability::Off, ..Options::default() }).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn id(name: &str) -> RowId {
    RowId::from(test_id(name).as_str())
}

fn origin() -> Origin {
    Origin { request_id: String::new(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

fn insert(name: &str, owner: &User, title: &str) -> Op {
    Op::Insert {
        collection: notes(),
        row: row(&[("id", text(&test_id(name))), ("owner", text(owner.id.as_str())), ("title", text(title))]),
    }
}

fn update(name: &str, title: &str) -> Op {
    Op::Update { collection: notes(), id: id(name), set: row(&[("title", text(title))]) }
}

fn delete(name: &str) -> Op {
    Op::Delete { collection: notes(), id: id(name) }
}

fn checked(db: &Database, authority: &Authority, ops: Vec<Op>, expect: Vec<Option<i64>>) -> Result<u64, ferrobase_data::WriteError> {
    db.write_checked(authority, origin(), ops, expect, None, None).map(|written| written.seq)
}

/// The stored row of `name`, as alice sees it.
fn stored(db: &Database, name: &str) -> Option<Row> {
    db.get_record(&Authority::User(alice()), &notes(), &id(name)).unwrap()
}

fn version(db: &Database, name: &str) -> Value {
    stored(db, name).unwrap()["_version"].clone()
}

fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// A database with alice's row `n1` at `_version` 1.
fn seeded(dir: &Path) -> Database {
    let db = open(dir);
    db.write_as(&Authority::Full, vec![insert("n1", &alice(), "first")]).unwrap();
    assert_eq!(version(&db, "n1"), Value::Int(1));
    db
}

#[test]
fn a_matching_version_writes() {
    let dir = private_tempdir();
    let db = seeded(dir.path());
    let before = db.seq().unwrap();
    let seq = checked(&db, &Authority::User(alice()), vec![update("n1", "second")], vec![Some(1)]).unwrap();
    assert!(seq > before);
    assert_eq!(version(&db, "n1"), Value::Int(2));
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("second"));
}

#[test]
fn a_changed_row_is_stale_and_nothing_is_written() {
    let dir = private_tempdir();
    let db = seeded(dir.path());
    db.write(&alice(), vec![update("n1", "second")]).unwrap();
    assert_eq!(version(&db, "n1"), Value::Int(2));
    let seq = db.seq().unwrap();
    let before = stored(&db, "n1").unwrap();
    let error = checked(&db, &Authority::User(alice()), vec![update("n1", "third")], vec![Some(1)]).unwrap_err();
    assert_eq!(error.code(), "stale", "{error}");
    assert_eq!(error.to_string(), "the row changed after it was read");
    assert_eq!(stored(&db, "n1").unwrap(), before);
    assert_eq!(db.seq().unwrap(), seq);
    let error = checked(&db, &Authority::User(alice()), vec![delete("n1")], vec![Some(1)]).unwrap_err();
    assert_eq!(error.code(), "stale", "{error}");
    assert_eq!(stored(&db, "n1").unwrap(), before);
    assert_eq!(db.seq().unwrap(), seq);
    // Twin: the current version passes, for a delete too.
    checked(&db, &Authority::User(alice()), vec![delete("n1")], vec![Some(2)]).unwrap();
    assert!(stored(&db, "n1").is_none());
}

#[test]
fn a_batch_is_all_or_nothing() {
    let dir = private_tempdir();
    let db = seeded(dir.path());
    db.write(&alice(), vec![update("n1", "second")]).unwrap();
    let error = checked(&db, &Authority::User(alice()), vec![insert("x1", &alice(), "new"), update("n1", "third")], vec![None, Some(1)])
        .unwrap_err();
    assert_eq!(error.code(), "stale", "{error}");
    assert!(stored(&db, "x1").is_none(), "the insert of the batch must not exist");
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("second"));
}

#[test]
fn a_hidden_row_is_not_found_with_any_version() {
    let dir = private_tempdir();
    let db = seeded(dir.path());
    for want in [99, 1] {
        let error = checked(&db, &Authority::User(bob()), vec![update("n1", "mine")], vec![Some(want)]).unwrap_err();
        assert_eq!(error.code(), "not_found", "{want}: {error}");
    }
    // Twin: full authority sees the row, so a wrong version is stale.
    let error = checked(&db, &Authority::Full, vec![update("n1", "mine")], vec![Some(99)]).unwrap_err();
    assert_eq!(error.code(), "stale", "{error}");
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("first"));
}

#[test]
fn a_wrong_length_is_invalid_row() {
    let dir = private_tempdir();
    let db = seeded(dir.path());
    let seq = db.seq().unwrap();
    let error = checked(&db, &Authority::User(alice()), vec![update("n1", "a"), update("n1", "b")], vec![Some(1)]).unwrap_err();
    assert_eq!(error.code(), "invalid_row", "{error}");
    assert_eq!(db.seq().unwrap(), seq);
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("first"));
}

#[test]
fn an_insert_with_a_version_is_invalid_row() {
    let dir = private_tempdir();
    let db = seeded(dir.path());
    let seq = db.seq().unwrap();
    let error = checked(&db, &Authority::User(alice()), vec![insert("x1", &alice(), "new")], vec![Some(1)]).unwrap_err();
    assert_eq!(error.code(), "invalid_row", "{error}");
    assert_eq!(db.seq().unwrap(), seq);
    assert!(stored(&db, "x1").is_none(), "the insert must not exist");
    // Twin: an insert with `None` writes.
    checked(&db, &Authority::User(alice()), vec![insert("x1", &alice(), "new")], vec![None]).unwrap();
    assert_eq!(stored(&db, "x1").unwrap()["title"], text("new"));
}

#[test]
fn no_list_is_no_check() {
    let dir = private_tempdir();
    let db = seeded(dir.path());
    db.write(&alice(), vec![update("n1", "second")]).unwrap();
    checked(&db, &Authority::User(alice()), vec![update("n1", "third")], Vec::new()).unwrap();
    assert_eq!(stored(&db, "n1").unwrap()["title"], text("third"));
}
