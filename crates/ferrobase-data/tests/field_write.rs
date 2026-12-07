//! Field write rules on the write path: a rule is checked when a write changes its field, on the stored
//! row for an update and on the new row for an insert, after the row rule and before the type check.
use std::path::Path;

use ferrobase_data::{
    Authority, CollectionName, Database, Hooks, Op, Options, PackageName, Row, Schema, User, Value, WriteError, database::HookError,
    test_id,
};
use serde_json::json;

mod support;

/// `pay`: `salary` is readable by the row's owner and an admin, and writable by an admin; `locked` is
/// writable by the row's owner (a rule that reads the row); `rate` (real) and `meta` (json) are
/// writable by an admin; `title` has no rules. The create and update rules deny a row whose title is
/// `frozen`, so that a test can fail the row rule and a field rule at once.
const SCHEMA: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "pay": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": true },
                "salary": {
                    "type": "int", "required": false,
                    "read": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "_user": { "role": { "_eq": "admin" } } }] },
                    "write": { "_user": { "role": { "_eq": "admin" } } }
                },
                "locked": { "type": "bool", "required": true, "default": false, "write": { "owner": { "_eq": { "_user": "id" } } } },
                "rate": { "type": "real", "required": false, "write": { "_user": { "role": { "_eq": "admin" } } } },
                "meta": { "type": "json", "required": false, "write": { "_user": { "role": { "_eq": "admin" } } } }
            },
            "indexes": [],
            "rules": {
                "read": {},
                "create": { "title": { "_neq": "frozen" } },
                "update": { "title": { "_neq": "frozen" } },
                "delete": {}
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
    User { id: test_id("alice").into(), role: "member".into() }
}

fn bob() -> User {
    User { id: test_id("bob").into(), role: "member".into() }
}

fn carol() -> User {
    User { id: test_id("carol").into(), role: "admin".into() }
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
        ("id", text(&test_id("p1"))),
        ("owner", text(&test_id("alice"))),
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
    let error = db.write(&alice(), vec![update(&test_id("p1"), &[("salary", Value::Int(200))])]).unwrap_err();
    assert_eq!(error, denied("salary"));
    assert_eq!(error.code(), "rule_denied");
    let message = error.to_string();
    assert!(message.contains("\"salary\"") && message.contains("app/pay"), "{message}");
    assert!(!message.contains("100") && !message.contains("200"), "{message}");
    assert_eq!(stored(&db, &test_id("p1")).unwrap()["salary"], Value::Int(100));
}

#[test]
fn an_update_with_the_stored_value_or_without_the_field_passes() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let seq = db.seq().unwrap();
    // The stored value passes the field write rule; the update changes nothing, so it makes no commit.
    assert_eq!(db.write(&alice(), vec![update(&test_id("p1"), &[("salary", Value::Int(100))])]).unwrap(), seq);
    db.write(&alice(), vec![update(&test_id("p1"), &[("title", text("b"))])]).unwrap();
    let row = stored(&db, &test_id("p1")).unwrap();
    assert_eq!((row["title"].clone(), row["salary"].clone(), row["_version"].clone()), (text("b"), Value::Int(100), Value::Int(2)));
}

#[test]
fn a_client_can_send_back_the_row_that_it_read_with_one_changed_title() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // alice sees salary (her row); bob does not. Each sends back all that he or she read.
    for (user, title) in [(alice(), "from alice"), (bob(), "from bob")] {
        let mut read = db.query(&user, &pay(), None).unwrap().rows.remove(0);
        assert_eq!(read.contains_key("salary"), user.id.as_str() == test_id("alice"));
        read.remove("id");
        read.remove("_version");
        read.insert("title".into(), text(title));
        db.write(&user, vec![Op::Update { collection: pay(), id: test_id("p1").into(), set: read }]).unwrap();
        assert_eq!(stored(&db, &test_id("p1")).unwrap()["title"], text(title));
    }
}

#[test]
fn a_user_who_cannot_read_the_field_is_denied_whatever_the_value_so_the_answer_tells_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // bob cannot read salary in p1: the true stored value and another value get the same answer
    let same = db.write(&bob(), vec![update(&test_id("p1"), &[("salary", Value::Int(100))])]).unwrap_err();
    let other = db.write(&bob(), vec![update(&test_id("p1"), &[("salary", Value::Int(5))])]).unwrap_err();
    assert_eq!(same, denied("salary"));
    assert_eq!(same.to_string(), other.to_string());
    // without the field the update passes; an admin, who passes the rule, writes it
    db.write(&bob(), vec![update(&test_id("p1"), &[("title", text("b"))])]).unwrap();
    db.write(&carol(), vec![update(&test_id("p1"), &[("salary", Value::Int(5))])]).unwrap();
    assert_eq!(stored(&db, &test_id("p1")).unwrap()["salary"], Value::Int(5));
}

#[test]
fn on_update_the_rule_sees_the_stored_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // only the owner may change locked; bob sends the stored value: unchanged, so it passes
    db.write(&bob(), vec![update(&test_id("p1"), &[("locked", Value::Bool(false))])]).unwrap();
    assert_eq!(db.write(&bob(), vec![update(&test_id("p1"), &[("locked", Value::Bool(true))])]).unwrap_err(), denied("locked"));
    // bob makes himself the owner in the same set: the rule is judged on the stored row, owned by alice
    let takeover = update(&test_id("p1"), &[("owner", text(&test_id("bob"))), ("locked", Value::Bool(true))]);
    assert_eq!(db.write(&bob(), vec![takeover]).unwrap_err(), denied("locked"));
    db.write(&alice(), vec![update(&test_id("p1"), &[("locked", Value::Bool(true))])]).unwrap();
    let row = stored(&db, &test_id("p1")).unwrap();
    assert_eq!((row["owner"].clone(), row["locked"].clone()), (text(&test_id("alice")), Value::Bool(true)));
}

#[test]
fn an_insert_is_checked_only_for_a_field_that_it_sends_with_another_value_than_the_server_fills() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let base = |id: &str| vec![("id", text(id)), ("owner", text(&test_id("alice"))), ("title", text("t"))];
    let with = |id: &str, field: &'static str, value: Value| {
        let mut pairs = base(id);
        pairs.push((field, value));
        insert(&pairs)
    };
    // absent: the server fills null (salary) and the default false (locked)
    db.write(&alice(), vec![insert(&base(&test_id("i1")))]).unwrap();
    // present with the value that the server fills
    db.write(&alice(), vec![with(&test_id("i2"), "salary", Value::Null)]).unwrap();
    db.write(&bob(), vec![with(&test_id("i3"), "locked", Value::Bool(false))]).unwrap();
    // present with another value
    assert_eq!(db.write(&alice(), vec![with(&test_id("i4"), "salary", Value::Int(5))]).unwrap_err(), denied("salary"));
    db.write(&carol(), vec![with(&test_id("i5"), "salary", Value::Int(5))]).unwrap();
    let ids: Vec<Value> = db.query(&carol(), &pay(), None).unwrap().rows.into_iter().map(|row| row["id"].clone()).collect();
    assert_eq!(ids, vec![text(&test_id("i1")), text(&test_id("i2")), text(&test_id("i3")), text(&test_id("i5"))]);
}

#[test]
fn on_insert_the_rule_sees_the_new_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let locked =
        |id: &str, owner: &str| insert(&[("id", text(id)), ("owner", text(owner)), ("title", text("t")), ("locked", Value::Bool(true))]);
    // bob may lock a new row that he owns, and not one that alice owns
    db.write(&bob(), vec![locked(&test_id("l1"), &test_id("bob"))]).unwrap();
    assert_eq!(db.write(&bob(), vec![locked(&test_id("l2"), &test_id("alice"))]).unwrap_err(), denied("locked"));
    assert_eq!(stored(&db, &test_id("l1")).unwrap()["locked"], Value::Bool(true));
    assert!(stored(&db, &test_id("l2")).is_none());
}

#[test]
fn a_value_is_compared_after_normalization() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // a real field: the integer 2 is the stored 2.0, unchanged; 2.5 is a change
    db.write(&alice(), vec![update(&test_id("p1"), &[("rate", Value::Int(2))])]).unwrap();
    assert_eq!(db.write(&alice(), vec![update(&test_id("p1"), &[("rate", Value::Real(2.5))])]).unwrap_err(), denied("rate"));
    // an int field sent as 100.0 is not normalized: it differs from the stored 100, so the rule decides;
    // for a user who passes the rule, the type check then refuses it
    assert_eq!(db.write(&alice(), vec![update(&test_id("p1"), &[("salary", Value::Real(100.0))])]).unwrap_err(), denied("salary"));
    let error = db.write(&carol(), vec![update(&test_id("p1"), &[("salary", Value::Real(100.0))])]).unwrap_err();
    assert_eq!(error.code(), "invalid_row", "{error}");
}

#[test]
fn a_json_value_is_compared_by_value_key_order_and_number_text_do_not_count() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let reordered: serde_json::Value = serde_json::from_str(r#"{"b": [1, 2], "a": 1}"#).unwrap();
    db.write(&alice(), vec![update(&test_id("p1"), &[("meta", Value::Json(reordered))])]).unwrap();
    let other_number: serde_json::Value = serde_json::from_str(r#"{"a": 1.0, "b": [1, 2]}"#).unwrap();
    db.write(&alice(), vec![update(&test_id("p1"), &[("meta", Value::Json(other_number))])]).unwrap();
    assert_eq!(db.write(&alice(), vec![update(&test_id("p1"), &[("meta", Value::Json(json!({"a": 2})))])]).unwrap_err(), denied("meta"));
}

#[test]
fn the_row_rule_is_checked_first_then_the_field_rules_then_the_types() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    // insert: the create rule denies a frozen title before the field rule of salary
    let frozen =
        insert(&[("id", text(&test_id("f1"))), ("owner", text(&test_id("bob"))), ("title", text("frozen")), ("salary", Value::Int(5))]);
    assert_eq!(db.write(&bob(), vec![frozen]).unwrap_err(), row_denied("create"));
    // insert: the field rule comes before the type check of the same field
    let bad_type = |user: &User| {
        let op = insert(&[("id", text(&test_id("f2"))), ("owner", text(&test_id("bob"))), ("title", text("t")), ("salary", text("x"))]);
        db.write(user, vec![op]).unwrap_err()
    };
    assert_eq!(bad_type(&bob()), denied("salary"));
    assert_eq!(bad_type(&carol()).code(), "invalid_row");
    // update: the merged row fails the update rule; the field rule would deny too, but the row rule answers
    let error = db.write(&bob(), vec![update(&test_id("p1"), &[("title", text("frozen")), ("salary", Value::Int(5))])]).unwrap_err();
    assert_eq!(error, row_denied("update"));
    // update: a stored row that fails the update rule gives the row rule's denial, with no field named
    db.write(&carol(), vec![insert(&[("id", text(&test_id("p2"))), ("owner", text(&test_id("bob"))), ("title", text("t"))])]).unwrap();
    db.with_writer(|conn| conn.execute("UPDATE app_pay SET title = 'frozen' WHERE id = ?1", [test_id("p2")])).unwrap().unwrap();
    assert_eq!(db.write(&bob(), vec![update(&test_id("p2"), &[("salary", Value::Int(5))])]).unwrap_err(), row_denied("update"));
    // update: the field rule comes before the type check
    assert_eq!(db.write(&alice(), vec![update(&test_id("p1"), &[("salary", text("x"))])]).unwrap_err(), denied("salary"));
    assert_eq!(db.write(&carol(), vec![update(&test_id("p1"), &[("salary", text("x"))])]).unwrap_err().code(), "invalid_row");
}

#[test]
fn several_denied_fields_name_the_first_in_name_order() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let set = update(&test_id("p1"), &[("salary", Value::Int(1)), ("rate", Value::Real(9.0)), ("meta", Value::Json(json!(1)))]);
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
    db.write(&alice(), vec![insert(&[("id", text(&test_id("h1"))), ("owner", text(&test_id("alice"))), ("title", text("t"))])]).unwrap();
    assert_eq!(stored(&db, &test_id("h1")).unwrap()["salary"], Value::Int(999));
    db.write(&alice(), vec![update(&test_id("h1"), &[("title", text("u"))])]).unwrap();
    assert_eq!(stored(&db, &test_id("h1")).unwrap()["salary"], Value::Int(777));
}

#[test]
fn a_batch_with_one_denied_field_stores_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let seq = db.seq().unwrap();
    let ops = vec![
        update(&test_id("p1"), &[("title", text("changed"))]),
        insert(&[("id", text(&test_id("p9"))), ("owner", text(&test_id("alice"))), ("title", text("t"))]),
        update(&test_id("p1"), &[("salary", Value::Int(1))]),
    ];
    assert_eq!(db.write(&alice(), ops).unwrap_err(), denied("salary"));
    assert_eq!(db.seq().unwrap(), seq);
    assert_eq!(stored(&db, &test_id("p1")).unwrap()["title"], text("a"));
    assert!(stored(&db, &test_id("p9")).is_none());
}

/// `tasks`: only the owner reads a task; a worker updates every task; only an admin changes `status`
/// (which has no read rule). `shared`: the same, but a user reads a row when a `members` row links the
/// user to the row's project (a read rule with `exists`).
const UNREADABLE: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        },
        "tasks": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "status": { "type": "text", "required": true, "write": { "_user": { "role": { "_eq": "admin" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": {},
                "update": { "_or": [{ "_user": { "role": { "_eq": "worker" } } }, { "_user": { "role": { "_eq": "admin" } } }] },
                "delete": null
            }
        },
        "shared": {
            "fields": {
                "project": { "type": "text", "required": true },
                "status": { "type": "text", "required": true, "write": { "_user": { "role": { "_eq": "admin" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {},
                "update": { "_or": [{ "_user": { "role": { "_eq": "worker" } } }, { "_user": { "role": { "_eq": "admin" } } }] },
                "delete": null
            }
        }
    }
}"#;

fn unreadable_db(dir: &Path) -> Database {
    let schema = Schema::from_compiled(&PackageName::parse("app").unwrap(), UNREADABLE).unwrap();
    let ddl = support::ddl(&schema);
    let db = Database::open(&dir.join("data"), schema, Options::default()).unwrap();
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn in_app(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("app/{collection}")).unwrap()
}

fn set_status(collection: &str, id: &str, status: &str) -> Op {
    Op::Update { collection: in_app(collection), id: id.into(), set: row(&[("status", text(status))]) }
}

fn worker(id: &str) -> User {
    User { id: id.into(), role: "worker".into() }
}

/// A user who cannot read the stored row gets `not_found` whatever the value in `set`, as for a row that does not
/// exist: else "same value passes, another value is denied" tells the user the stored value of a field of a row
/// that the user cannot read, and a denial tells that the row exists (spec section 9.1). The update rule alone
/// would let the user write the row.
fn assert_no_leak(db: &Database, collection: &str, id: &str) {
    let same = db.write(&worker(&test_id("bob")), vec![set_status(collection, id, "done")]).unwrap_err();
    let other = db.write(&worker(&test_id("bob")), vec![set_status(collection, id, "open")]).unwrap_err();
    let expected = WriteError::NotFound { collection: in_app(collection), id: id.into() };
    assert_eq!((&same, &other), (&expected, &expected));
    assert_eq!(same.to_string(), other.to_string());
    assert_eq!(same.code(), "not_found");
    // The row exists: a full-authority write of it passes.
    db.write_as(&Authority::Full, vec![set_status(collection, id, "open")]).unwrap();
}

#[test]
fn a_user_who_cannot_read_the_row_gets_not_found_for_the_stored_value_and_another_value() {
    let dir = tempfile::tempdir().unwrap();
    let db = unreadable_db(dir.path());
    let t1 = Op::Insert {
        collection: in_app("tasks"),
        row: row(&[("id", text(&test_id("t1"))), ("owner", text(&test_id("alice"))), ("status", text("done"))]),
    };
    db.write(&carol(), vec![t1]).unwrap();
    assert_no_leak(&db, "tasks", &test_id("t1"));
}

#[test]
fn a_user_who_cannot_read_the_row_by_an_exists_read_rule_gets_not_found_for_each_value() {
    let dir = tempfile::tempdir().unwrap();
    let db = unreadable_db(dir.path());
    let s1 = Op::Insert {
        collection: in_app("shared"),
        row: row(&[("id", text(&test_id("s1"))), ("project", text(&test_id("p1"))), ("status", text("done"))]),
    };
    // alice is a member of p1; bob is a member of p2 only
    let alice_in_p1 = Op::Insert {
        collection: in_app("members"),
        row: row(&[("id", text(&test_id("m1"))), ("project", text(&test_id("p1"))), ("user", text(&test_id("alice")))]),
    };
    let bob_in_p2 = Op::Insert {
        collection: in_app("members"),
        row: row(&[("id", text(&test_id("m2"))), ("project", text(&test_id("p2"))), ("user", text(&test_id("bob")))]),
    };
    db.write(&carol(), vec![s1, alice_in_p1, bob_in_p2]).unwrap();
    assert_no_leak(&db, "shared", &test_id("s1"));
    // a worker who can read the row keeps the write-back: the stored value passes, another is denied
    let back = Op::Update { collection: in_app("shared"), id: test_id("s1").into(), set: row(&[("status", text("open"))]) };
    db.write(&worker(&test_id("alice")), vec![back]).unwrap();
    let error = db.write(&worker(&test_id("alice")), vec![set_status("shared", &test_id("s1"), "closed")]).unwrap_err();
    assert_eq!(error, WriteError::FieldDenied { collection: in_app("shared"), field: "status".into() });
}

#[test]
fn a_user_who_can_read_the_row_writes_back_the_stored_value_of_a_field_without_a_read_rule() {
    let dir = tempfile::tempdir().unwrap();
    let db = unreadable_db(dir.path());
    let t1 = Op::Insert {
        collection: in_app("tasks"),
        row: row(&[("id", text(&test_id("t1"))), ("owner", text(&test_id("bob"))), ("status", text("done"))]),
    };
    db.write(&carol(), vec![t1]).unwrap();
    db.write(&worker(&test_id("bob")), vec![set_status("tasks", &test_id("t1"), "done")]).unwrap();
    let error = db.write(&worker(&test_id("bob")), vec![set_status("tasks", &test_id("t1"), "open")]).unwrap_err();
    assert_eq!(error, WriteError::FieldDenied { collection: in_app("tasks"), field: "status".into() });
}

#[test]
fn a_json_value_written_back_with_other_number_text_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let stored_meta: serde_json::Value = serde_json::from_str(r#"{"a": 1.50, "b": [1.0, 2]}"#).unwrap();
    let p1 = insert(&[
        ("id", text(&test_id("p1"))),
        ("owner", text(&test_id("alice"))),
        ("title", text("a")),
        ("meta", Value::Json(stored_meta)),
    ]);
    db.write(&carol(), vec![p1]).unwrap();
    // what a JavaScript client sends back for the row that it read
    let sent_back: serde_json::Value = serde_json::from_str(r#"{"a": 1.5, "b": [1, 2.0]}"#).unwrap();
    db.write(&alice(), vec![update(&test_id("p1"), &[("meta", Value::Json(sent_back))])]).unwrap();
    let changed: serde_json::Value = serde_json::from_str(r#"{"a": 1.6, "b": [1, 2]}"#).unwrap();
    assert_eq!(db.write(&alice(), vec![update(&test_id("p1"), &[("meta", Value::Json(changed))])]).unwrap_err(), denied("meta"));
    let fewer: serde_json::Value = serde_json::from_str(r#"{"a": 1.5}"#).unwrap();
    assert_eq!(db.write(&alice(), vec![update(&test_id("p1"), &[("meta", Value::Json(fewer))])]).unwrap_err(), denied("meta"));
}
