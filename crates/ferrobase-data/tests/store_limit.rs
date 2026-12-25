//! The store limit of one value: a write of a larger value is refused and names the field.
use std::path::Path;

use ferrobase_data::{
    CollectionName, Database, MAX_STORED_VALUE_BYTES, Op, Options, PackageName, Row, Schema, User, Value, WriteError, test_id,
};

use crate::support;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "body": { "type": "text", "required": false },
                "meta": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn user() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn open(dir: &Path) -> Database {
    let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
    let db = Database::open(&dir.join("data"), schema.clone(), Options::default()).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn long(bytes: usize) -> Value {
    Value::Text("x".repeat(bytes))
}

/// A JSON string whose stored text (with its two quotes) has `bytes` bytes.
fn long_json(bytes: usize) -> Value {
    Value::Json(serde_json::Value::String("x".repeat(bytes - 2)))
}

fn insert(id: &str, pairs: &[(&str, Value)]) -> Op {
    let mut row = row(pairs);
    row.insert("id".into(), Value::Text(test_id(id)));
    Op::Insert { collection: notes(), row }
}

/// The field and the message of the refusal of a row.
fn refusal(result: Result<impl std::fmt::Debug, WriteError>) -> (Option<String>, String) {
    let error = result.unwrap_err();
    let message = error.to_string();
    let WriteError::InvalidRow { field, .. } = error else { panic!("not the refusal of a row: {message}") };
    assert!(message.contains(&MAX_STORED_VALUE_BYTES.to_string()), "the message names no bound: {message}");
    (field, message)
}

#[test]
fn a_value_above_the_store_limit_is_refused_and_names_its_field() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let over = MAX_STORED_VALUE_BYTES + 1;
    db.write(&user(), vec![insert("n1", &[("title", long(1))])]).unwrap();
    for (field, value) in [("body", long(over)), ("meta", long_json(over))] {
        let inserted = db.write(&user(), vec![insert("n2", &[(field, value.clone())])]);
        assert_eq!(refusal(inserted).0.as_deref(), Some(field), "insert of {field}");
        let update = Op::Update { collection: notes(), id: test_id("n1").into(), set: row(&[(field, value)]) };
        assert_eq!(refusal(db.write(&user(), vec![update])).0.as_deref(), Some(field), "update of {field}");
    }
}

/// A value near the limit is stored; SQLite bounds the whole row by the same limit, so two such values are not.
#[test]
fn the_store_limit_bounds_the_whole_row_too() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let near = MAX_STORED_VALUE_BYTES - 1024;
    db.write(&user(), vec![insert("n1", &[("body", long(near))])]).unwrap();
    db.write(&user(), vec![insert("n2", &[("meta", long_json(near))])]).unwrap();
    let half = MAX_STORED_VALUE_BYTES / 2 + 1;
    let both = db.write(&user(), vec![insert("n3", &[("title", long(half)), ("body", long(half))])]);
    assert_eq!(refusal(both).0, None);
}
