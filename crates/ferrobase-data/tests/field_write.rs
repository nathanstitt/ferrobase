//! Field write rules on the write path: a rule is checked when a write changes its field, on the stored
//! row for an update and on the new row for an insert, after the row rule and before the type check.
use std::path::Path;

use ferrobase_data::{CollectionName, Database, HookError, Hooks, Op, Options, PackageName, Row, Schema, User, Value, WriteError};
use serde_json::json;

mod support;

/// `pay`: `salary` is readable by the row's owner and an admin, and writable by an admin; `locked` is
/// writable by the row's owner (a rule that reads the row); `rate` (real) and `meta` (json) are
/// writable by an admin; `title` has no rules. The create and update rules deny a row whose title is
/// `frozen`, so that a test can fail the row rule and a field rule at once.
const SCHEMA: &str = r#"{
    "formatVersion": 2,
    "collections": {
        "pay": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": true },
                "salary": {
                    "type": "int", "required": false,
                    "read": { "or": [{ "eq": [{ "field": "owner" }, { "user": "id" }] }, { "eq": [{ "user": "role" }, { "value": "admin" }] }] },
                    "write": { "eq": [{ "user": "role" }, { "value": "admin" }] }
                },
                "locked": { "type": "bool", "required": true, "default": false, "write": { "eq": [{ "field": "owner" }, { "user": "id" }] } },
                "rate": { "type": "real", "required": false, "write": { "eq": [{ "user": "role" }, { "value": "admin" }] } },
                "meta": { "type": "json", "required": false, "write": { "eq": [{ "user": "role" }, { "value": "admin" }] } }
            },
            "indexes": [],
            "rules": {
                "read": { "and": [] },
                "create": { "ne": [{ "field": "title" }, { "value": "frozen" }] },
                "update": { "ne": [{ "field": "title" }, { "value": "frozen" }] },
                "delete": { "and": [] }
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("app").unwrap(), SCHEMA).unwrap()
}

fn pay() -> CollectionName {
    CollectionName::parse("app/pay").unwrap()
}

fn alice() -> User {
    User { id: "alice".into(), role: "member".into() }
}

fn bob() -> User {
    User { id: "bob".into(), role: "member".into() }
}

fn carol() -> User {
    User { id: "carol".into(), role: "admin".into() }
}

fn open_with(dir: &Path, hooks: ferrobase_data::HooksFactory) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options { hooks, ..Options::default() }).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn open(dir: &Path) -> Database {
    open_with(dir, Box::new(|| Box::new(ferrobase_data::NoHooks)))
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn insert(pairs: &[(&str, Value)]) -> Op {
    Op::Insert { collection: pay(), row: row(pairs) }
}

fn update(id: &str, pairs: &[(&str, Value)]) -> Op {
    Op::Update { collection: pay(), id: id.into(), set: row(pairs) }
}

fn denied(field: &str) -> WriteError {
    WriteError::FieldDenied { collection: pay(), field: field.into() }
}

fn row_denied(op: &'static str) -> WriteError {
    WriteError::RuleDenied { collection: pay(), op }
}

/// The stored row, as an admin reads it (every field).
fn stored(db: &Database, id: &str) -> Option<Row> {
    db.query(&carol(), &pay(), None).unwrap().rows.into_iter().find(|row| row["id"] == text(id))
}

/// `p1`: alice's row, salary 100, rate 2.0, meta {"a": 1, "b": [1, 2]}, written by an admin.
fn sample(db: &Database) {
    let p1 = insert(&[
        ("id", text("p1")),
        ("owner", text("alice")),
        ("title", text("a")),
        ("salary", Value::Int(100)),
        ("rate", Value::Real(2.0)),
        ("meta", Value::Json(json!({"a": 1, "b": [1, 2]}))),
    ]);
    db.write(&carol(), vec![p1]).unwrap();
}

#[test]
fn an_update_with_a_new_value_of_a_write_protected_field_is_denied_and_names_the_field_and_no_value() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let error = db.write(&alice(), vec![update("p1", &[("salary", Value::Int(200))])]).unwrap_err();
    assert_eq!(error, denied("salary"));
    assert_eq!(error.code(), "rule_denied");
    let message = error.to_string();
    assert!(message.contains("\"salary\"") && message.contains("app/pay"), "{message}");
    assert!(!message.contains("100") && !message.contains("200"), "{message}");
    assert_eq!(stored(&db, "p1").unwrap()["salary"], Value::Int(100));
}

#[test]
fn an_update_with_the_stored_value_or_without_the_field_passes() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    db.write(&alice(), vec![update("p1", &[("salary", Value::Int(100))])]).unwrap();
    db.write(&alice(), vec![update("p1", &[("title", text("b"))])]).unwrap();
    let row = stored(&db, "p1").unwrap();
    assert_eq!((row["title"].clone(), row["salary"].clone(), row["_version"].clone()), (text("b"), Value::Int(100), Value::Int(3)));
}

#[test]
fn a_client_can_send_back_the_row_that_it_read_with_one_changed_title() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // alice sees salary (her row); bob does not. Each sends back all that he or she read.
    for (user, title) in [(alice(), "from alice"), (bob(), "from bob")] {
        let mut read = db.query(&user, &pay(), None).unwrap().rows.remove(0);
        assert_eq!(read.contains_key("salary"), user.id.as_str() == "alice");
        read.remove("id");
        read.remove("_version");
        read.insert("title".into(), text(title));
        db.write(&user, vec![Op::Update { collection: pay(), id: "p1".into(), set: read }]).unwrap();
        assert_eq!(stored(&db, "p1").unwrap()["title"], text(title));
    }
}

#[test]
fn a_user_who_cannot_read_the_field_is_denied_whatever_the_value_so_the_answer_tells_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // bob cannot read salary in p1: the true stored value and another value get the same answer
    let same = db.write(&bob(), vec![update("p1", &[("salary", Value::Int(100))])]).unwrap_err();
    let other = db.write(&bob(), vec![update("p1", &[("salary", Value::Int(5))])]).unwrap_err();
    assert_eq!(same, denied("salary"));
    assert_eq!(same.to_string(), other.to_string());
    // without the field the update passes; an admin, who passes the rule, writes it
    db.write(&bob(), vec![update("p1", &[("title", text("b"))])]).unwrap();
    db.write(&carol(), vec![update("p1", &[("salary", Value::Int(5))])]).unwrap();
    assert_eq!(stored(&db, "p1").unwrap()["salary"], Value::Int(5));
}

#[test]
fn on_update_the_rule_sees_the_stored_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // only the owner may change locked; bob sends the stored value: unchanged, so it passes
    db.write(&bob(), vec![update("p1", &[("locked", Value::Bool(false))])]).unwrap();
    assert_eq!(db.write(&bob(), vec![update("p1", &[("locked", Value::Bool(true))])]).unwrap_err(), denied("locked"));
    // bob makes himself the owner in the same set: the rule is judged on the stored row, owned by alice
    let takeover = update("p1", &[("owner", text("bob")), ("locked", Value::Bool(true))]);
    assert_eq!(db.write(&bob(), vec![takeover]).unwrap_err(), denied("locked"));
    db.write(&alice(), vec![update("p1", &[("locked", Value::Bool(true))])]).unwrap();
    let row = stored(&db, "p1").unwrap();
    assert_eq!((row["owner"].clone(), row["locked"].clone()), (text("alice"), Value::Bool(true)));
}

#[test]
fn an_insert_is_checked_only_for_a_field_that_it_sends_with_another_value_than_the_server_fills() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let base = |id: &str| vec![("id", text(id)), ("owner", text("alice")), ("title", text("t"))];
    let with = |id: &str, field: &'static str, value: Value| {
        let mut pairs = base(id);
        pairs.push((field, value));
        insert(&pairs)
    };
    // absent: the server fills null (salary) and the default false (locked)
    db.write(&alice(), vec![insert(&base("i1"))]).unwrap();
    // present with the value that the server fills
    db.write(&alice(), vec![with("i2", "salary", Value::Null)]).unwrap();
    db.write(&bob(), vec![with("i3", "locked", Value::Bool(false))]).unwrap();
    // present with another value
    assert_eq!(db.write(&alice(), vec![with("i4", "salary", Value::Int(5))]).unwrap_err(), denied("salary"));
    db.write(&carol(), vec![with("i5", "salary", Value::Int(5))]).unwrap();
    let ids: Vec<Value> = db.query(&carol(), &pay(), None).unwrap().rows.into_iter().map(|row| row["id"].clone()).collect();
    assert_eq!(ids, vec![text("i1"), text("i2"), text("i3"), text("i5")]);
}

#[test]
fn on_insert_the_rule_sees_the_new_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let locked =
        |id: &str, owner: &str| insert(&[("id", text(id)), ("owner", text(owner)), ("title", text("t")), ("locked", Value::Bool(true))]);
    // bob may lock a new row that he owns, and not one that alice owns
    db.write(&bob(), vec![locked("l1", "bob")]).unwrap();
    assert_eq!(db.write(&bob(), vec![locked("l2", "alice")]).unwrap_err(), denied("locked"));
    assert_eq!(stored(&db, "l1").unwrap()["locked"], Value::Bool(true));
    assert!(stored(&db, "l2").is_none());
}

#[test]
fn a_value_is_compared_after_normalization() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // a real field: the integer 2 is the stored 2.0, unchanged; 2.5 is a change
    db.write(&alice(), vec![update("p1", &[("rate", Value::Int(2))])]).unwrap();
    assert_eq!(db.write(&alice(), vec![update("p1", &[("rate", Value::Real(2.5))])]).unwrap_err(), denied("rate"));
    // an int field sent as 100.0 is not normalized: it differs from the stored 100, so the rule decides;
    // for a user who passes the rule, the type check then refuses it
    assert_eq!(db.write(&alice(), vec![update("p1", &[("salary", Value::Real(100.0))])]).unwrap_err(), denied("salary"));
    let error = db.write(&carol(), vec![update("p1", &[("salary", Value::Real(100.0))])]).unwrap_err();
    assert_eq!(error.code(), "invalid_row", "{error}");
}

#[test]
fn a_json_value_is_compared_as_json_key_order_does_not_count_and_a_number_keeps_its_text() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let reordered: serde_json::Value = serde_json::from_str(r#"{"b": [1, 2], "a": 1}"#).unwrap();
    db.write(&alice(), vec![update("p1", &[("meta", Value::Json(reordered))])]).unwrap();
    let other_number: serde_json::Value = serde_json::from_str(r#"{"a": 1.0, "b": [1, 2]}"#).unwrap();
    assert_eq!(db.write(&alice(), vec![update("p1", &[("meta", Value::Json(other_number))])]).unwrap_err(), denied("meta"));
    assert_eq!(db.write(&alice(), vec![update("p1", &[("meta", Value::Json(json!({"a": 2})))])]).unwrap_err(), denied("meta"));
}

#[test]
fn the_row_rule_is_checked_first_then_the_field_rules_then_the_types() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // insert: the create rule denies a frozen title before the field rule of salary
    let frozen = insert(&[("id", text("f1")), ("owner", text("bob")), ("title", text("frozen")), ("salary", Value::Int(5))]);
    assert_eq!(db.write(&bob(), vec![frozen]).unwrap_err(), row_denied("create"));
    // insert: the field rule comes before the type check of the same field
    let bad_type = |user: &User| {
        let op = insert(&[("id", text("f2")), ("owner", text("bob")), ("title", text("t")), ("salary", text("x"))]);
        db.write(user, vec![op]).unwrap_err()
    };
    assert_eq!(bad_type(&bob()), denied("salary"));
    assert_eq!(bad_type(&carol()).code(), "invalid_row");
    // update: the merged row fails the update rule; the field rule would deny too, but the row rule answers
    let error = db.write(&bob(), vec![update("p1", &[("title", text("frozen")), ("salary", Value::Int(5))])]).unwrap_err();
    assert_eq!(error, row_denied("update"));
    // update: a stored row that fails the update rule gives the row rule's denial, with no field named
    db.write(&carol(), vec![insert(&[("id", text("p2")), ("owner", text("bob")), ("title", text("t"))])]).unwrap();
    db.with_writer(|conn| conn.execute("UPDATE app_pay SET title = 'frozen' WHERE id = 'p2'", [])).unwrap().unwrap();
    assert_eq!(db.write(&bob(), vec![update("p2", &[("salary", Value::Int(5))])]).unwrap_err(), row_denied("update"));
    // update: the field rule comes before the type check
    assert_eq!(db.write(&alice(), vec![update("p1", &[("salary", text("x"))])]).unwrap_err(), denied("salary"));
    assert_eq!(db.write(&carol(), vec![update("p1", &[("salary", text("x"))])]).unwrap_err().code(), "invalid_row");
}

#[test]
fn several_denied_fields_name_the_first_in_name_order() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let set = update("p1", &[("salary", Value::Int(1)), ("rate", Value::Real(9.0)), ("meta", Value::Json(json!(1)))]);
    assert_eq!(db.write(&alice(), vec![set]).unwrap_err(), denied("meta"));
}

#[test]
fn a_hook_may_set_a_write_protected_field() {
    struct Raise;
    impl Hooks for Raise {
        fn before_create(&mut self, _collection: &CollectionName, mut row: Row) -> Result<Row, HookError> {
            row.insert("salary".into(), Value::Int(999));
            Ok(row)
        }
        fn before_update(&mut self, _collection: &CollectionName, mut new: Row, _old: &Row) -> Result<Row, HookError> {
            new.insert("salary".into(), Value::Int(777));
            Ok(new)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let db = open_with(dir.path(), Box::new(|| Box::new(Raise)));
    db.write(&alice(), vec![insert(&[("id", text("h1")), ("owner", text("alice")), ("title", text("t"))])]).unwrap();
    assert_eq!(stored(&db, "h1").unwrap()["salary"], Value::Int(999));
    db.write(&alice(), vec![update("h1", &[("title", text("u"))])]).unwrap();
    assert_eq!(stored(&db, "h1").unwrap()["salary"], Value::Int(777));
}

#[test]
fn a_batch_with_one_denied_field_stores_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let seq = db.seq().unwrap();
    let ops = vec![
        update("p1", &[("title", text("changed"))]),
        insert(&[("id", text("p9")), ("owner", text("alice")), ("title", text("t"))]),
        update("p1", &[("salary", Value::Int(1))]),
    ];
    assert_eq!(db.write(&alice(), ops).unwrap_err(), denied("salary"));
    assert_eq!(db.seq().unwrap(), seq);
    assert_eq!(stored(&db, "p1").unwrap()["title"], text("a"));
    assert!(stored(&db, "p9").is_none());
}
