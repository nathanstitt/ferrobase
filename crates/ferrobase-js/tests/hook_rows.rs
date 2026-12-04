//! A row through a hook and through no hook, on a real database: a row crosses to QuickJS as JSON
//! text and comes back as JavaScript values. An int and a date are safe integers, so they are exact.
//! Inside a json value, the hook normalizes the number text (`1.50` becomes `1.5`) and moves the
//! object keys that look like array indexes first; with no hook, the text and the order are kept.
#[path = "../../ferrobase-data/tests/support/mod.rs"]
mod data_support;

use std::time::Duration;

use ferrobase_data::{CollectionName, Database, MAX_INT, Op, Options, PackageName, Row, Schema, User, Value, test_id};
use ferrobase_js::HookRuntime;

const SCHEMA: &str = r#"{
    "formatVersion": 2,
    "collections": {
        "hooked": {
            "fields": { "n": { "type": "int", "required": false }, "data": { "type": "json", "required": false } },
            "indexes": [],
            "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
        },
        "plain": {
            "fields": { "n": { "type": "int", "required": false }, "data": { "type": "json", "required": false } },
            "indexes": [],
            "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
        }
    }
}"#;

/// Identity hooks for `app/hooked`; none for `app/plain`.
const BUNDLE: &str = "globalThis.__ferrobaseHooks = { 'app/hooked': { beforeCreate: (row) => row, beforeUpdate: (row) => row } }";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("app").unwrap(), SCHEMA).unwrap()
}

fn open(dir: &std::path::Path) -> Database {
    let hooks = Box::new(|| Box::new(HookRuntime::new(BUNDLE, Duration::from_millis(500)).unwrap()) as Box<dyn ferrobase_data::Hooks>);
    let db = Database::open(&dir.join("data"), schema(), Options { hooks, on_commit: Box::new(|_| {}), ..Options::default() }).unwrap();
    let sql = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&sql)).unwrap().unwrap();
    db
}

fn alice() -> User {
    User { id: test_id("alice").into(), role: "member".into() }
}

fn collection(short: &str) -> CollectionName {
    CollectionName::parse(&format!("app/{short}")).unwrap()
}

/// A row with the test id of the name `id`.
fn row(id: &str, field: &str, value: Value) -> Row {
    [("id".to_string(), Value::Text(test_id(id))), (field.to_string(), value)].into()
}

/// Inserts `value` into `field` of a row with an empty `field` and then updates it to `value`, in
/// each collection, and returns the stored value of `hooked` and of `plain`.
fn through_both(db: &Database, field: &str, value: &Value) -> (Value, Value) {
    let mut stored = Vec::new();
    for short in ["hooked", "plain"] {
        let name = collection(short);
        db.write(&alice(), vec![Op::Insert { collection: name.clone(), row: row("r1", field, value.clone()) }]).unwrap();
        db.write(
            &alice(),
            vec![Op::Update { collection: name.clone(), id: test_id("r1").into(), set: [(field.to_string(), value.clone())].into() }],
        )
        .unwrap();
        let rows = db.query(&alice(), &name, None).unwrap().rows;
        stored.push(rows[0][field].clone());
        db.write(&alice(), vec![Op::Delete { collection: name, id: test_id("r1").into() }]).unwrap();
    }
    (stored.remove(0), stored.remove(0))
}

fn text(value: &Value) -> String {
    serde_json::to_string(value).unwrap()
}

#[test]
fn an_int_at_the_edge_of_its_range_is_exact_through_a_hook() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    for edge in [MAX_INT, -MAX_INT] {
        assert_eq!(through_both(&db, "n", &Value::Int(edge)), (Value::Int(edge), Value::Int(edge)));
    }
}

#[test]
fn the_numbers_of_a_json_value_keep_their_value_through_a_hook_and_their_text_without_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let json: serde_json::Value = serde_json::from_str(r#"{"n":[1.50,1e3,9007199254740991,-0.25,{"deep":[2.5E-5]}]}"#).unwrap();
    let (hooked, plain) = through_both(&db, "data", &Value::Json(json));
    assert_eq!(text(&plain), r#"{"n":[1.50,1e+3,9007199254740991,-0.25,{"deep":[2.5e-5]}]}"#);
    assert_eq!(text(&hooked), r#"{"n":[1.5,1000,9007199254740991,-0.25,{"deep":[0.000025]}]}"#);
}

#[test]
fn a_hook_keeps_the_order_of_object_keys_but_moves_the_integer_like_keys_first() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let json: serde_json::Value = serde_json::from_str(r#"{"b":1,"a":2,"10":3,"2":4,"z":{"y":5,"1":6}}"#).unwrap();
    let (hooked, plain) = through_both(&db, "data", &Value::Json(json));
    assert_eq!(text(&plain), r#"{"b":1,"a":2,"10":3,"2":4,"z":{"y":5,"1":6}}"#);
    // JavaScript orders the keys that are array indexes first, in number order; the others keep their order.
    assert_eq!(text(&hooked), r#"{"2":4,"10":3,"b":1,"a":2,"z":{"1":6,"y":5}}"#);
}

#[test]
fn a_json_number_that_javascript_cannot_hold_is_refused_before_a_hook_sees_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    for short in ["hooked", "plain"] {
        for bad in ["9007199254740993", "[1e400]"] {
            let value = Value::Json(serde_json::from_str(bad).unwrap());
            let error = db.write(&alice(), vec![Op::Insert { collection: collection(short), row: row("r1", "data", value) }]).unwrap_err();
            assert_eq!(error.code(), "invalid_row", "{short} {bad}: {error}");
            assert!(error.to_string().contains("\"data\""), "{error}");
        }
    }
}
