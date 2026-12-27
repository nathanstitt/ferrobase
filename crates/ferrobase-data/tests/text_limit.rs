//! `maxBytes` of a `text` field (lane g123, part B): a text of more UTF-8 bytes is `invalid_row` with the field, for
//! every record write, and the value of a write that is refused is not stored.
use std::path::Path;

use ferrobase_data::{Authority, CollectionName, Database, Op, Options, PackageName, Row, Schema, User, Value, WriteError, test_id};

use crate::support;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "body": { "type": "text", "required": false, "maxBytes": 10 }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn open(dir: &Path) -> Database {
    let db =
        Database::open(&dir.join("data"), schema(), Options { durability: ferrobase_data::Durability::Off, ..Options::default() }).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn insert(id: &str, body: &str) -> Op {
    let row: Row =
        [("id", test_id(id)), ("title", "t".into()), ("body", body.into())].map(|(key, value)| (key.into(), Value::Text(value))).into();
    Op::Insert { collection: notes(), row }
}

fn update(id: &str, body: &str) -> Op {
    let set: Row = [("body".to_string(), Value::Text(body.into()))].into();
    Op::Update { collection: notes(), id: test_id(id).into(), set }
}

fn assert_too_long(error: WriteError, bytes: usize) {
    assert_eq!(error.code(), "invalid_row");
    let expected = format!("field \"body\" is {bytes} bytes of text; the most is 10");
    assert!(error.to_string().ends_with(&expected), "{error}");
    match error {
        WriteError::InvalidRow { field, .. } => assert_eq!(field.as_deref(), Some("body")),
        other => panic!("not invalid_row: {other:?}"),
    }
}

/// The stored body of the note `id`; `None`: no note.
fn body(db: &Database, id: &str) -> Option<Value> {
    db.get_record(&Authority::Full, &notes(), &test_id(id).into()).unwrap().map(|row| row["body"].clone())
}

#[test]
fn a_write_of_a_text_above_max_bytes_is_invalid_row_with_the_field() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.write_as(&Authority::Full, vec![insert("n1", "0123456789")]).unwrap();

    assert_too_long(db.write_as(&Authority::Full, vec![insert("n2", "0123456789x")]).unwrap_err(), 11);
    assert_too_long(db.write(&alice(), vec![insert("n2", "0123456789x")]).unwrap_err(), 11);
    assert_too_long(db.write_as(&Authority::Full, vec![update("n1", "abcdefghijk")]).unwrap_err(), 11);
    assert_too_long(db.write(&alice(), vec![update("n1", "abcdefghijk")]).unwrap_err(), 11);

    assert_eq!(body(&db, "n1"), Some(Value::Text("0123456789".into())));
    assert_eq!(body(&db, "n2"), None);
}

#[test]
fn the_limit_counts_utf8_bytes() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    // Five characters of two bytes each: at the limit.
    db.write_as(&Authority::Full, vec![insert("n1", &"é".repeat(5))]).unwrap();
    // Three characters of four bytes each: below the limit as characters, above it as bytes.
    assert_too_long(db.write_as(&Authority::Full, vec![insert("n2", &"😀".repeat(3))]).unwrap_err(), 12);
    assert_eq!(body(&db, "n2"), None);
}
