//! `fields` of `get` and `find` of server code (lane g123, Task 2): a field list narrows the fields of each row to the
//! listed ones, `id` and `_version`. The read rule, the field read rules, the filter and the order work as in a read with
//! no list.
use std::collections::BTreeSet;
use std::path::Path;

use ferrobase_data::{
    Authority, CollectionName, Database, Direction, Expr, FindQuery, Nulls, Op, Options, OrderTerm, PackageName, QueryError, ReadShape,
    Row, RowId, Schema, User, Value, test_id,
};
use serde_json::json;

use crate::support;

/// The schema of `tests/server_read.rs`: `notes`, whose `secret` is readable by the row's owner and `vault` by an admin.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "title": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true, "default": false },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } },
                "vault": { "type": "text", "required": false, "read": { "_user": { "role": { "_eq": "admin" } } } },
                "label": { "type": "text", "required": false },
                "other": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "meta": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "private": { "_eq": false } }] },
                "create": {},
                "update": {},
                "delete": {}
            }
        },
        "tagged": {
            "fields": {
                "expand": { "type": "text", "required": false },
                "body": { "type": "text", "required": false, "read": { "expand": { "_eq": "open" } } }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {} }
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

fn bob() -> User {
    ferrobase_data::test_user(test_id("bob"), "member")
}

fn admin() -> User {
    ferrobase_data::test_user(test_id("carol"), "admin")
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

fn note(id: &str, owner: &User, extra: &[(&str, Value)]) -> Op {
    let mut row: Row = [("id", text(&test_id(id))), ("owner", text(owner.id.as_str())), ("title", text("t"))]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    row.extend(extra.iter().map(|(key, value)| ((*key).to_string(), value.clone())));
    Op::Insert { collection: notes(), row }
}

/// The `sample` of `tests/server_read.rs`: `a1` (alice's, private, secret "sa", rank 3), `b1` (bob's, public, secret
/// "sb", rank 1), `b2` (bob's, private, secret "sb2", rank 2), each with vault "v"; and a `meta` on each.
fn sample(db: &Database) {
    let vault = ("vault", text("v"));
    let meta = ("meta", Value::Json(json!({ "k": 1 })));
    db.write_as(
        &Authority::Full,
        vec![
            note(
                "a1",
                &alice(),
                &[("private", Value::Bool(true)), ("secret", text("sa")), vault.clone(), ("rank", Value::Int(3)), meta.clone()],
            ),
            note("b1", &bob(), &[("secret", text("sb")), vault.clone(), ("rank", Value::Int(1)), meta.clone()]),
            note("b2", &bob(), &[("private", Value::Bool(true)), ("secret", text("sb2")), vault, ("rank", Value::Int(2)), meta]),
        ],
    )
    .unwrap();
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_string()).collect()
}

fn keys(row: &Row) -> BTreeSet<&str> {
    row.keys().map(String::as_str).collect()
}

fn set<'a>(list: &[&'a str]) -> BTreeSet<&'a str> {
    list.iter().copied().collect()
}

fn id_of(row: &Row) -> String {
    match &row["id"] {
        Value::Text(id) => id.clone(),
        other => panic!("an id: {other:?}"),
    }
}

/// The row of `name` in `rows`.
fn row_of<'a>(rows: &'a [Row], name: &str) -> &'a Row {
    let id = test_id(name);
    rows.iter().find(|row| id_of(row) == id).unwrap_or_else(|| panic!("no row {name}"))
}

/// `find_records_shaped` with no filter, order, limit or expand, and the field list `fields`.
fn find(db: &Database, authority: &Authority, fields: &[&str]) -> Result<Vec<Row>, QueryError> {
    let shape = ReadShape { fields: Some(names(fields)), ..ReadShape::default() };
    db.find_records_shaped(authority, &notes(), &FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &shape })
}

fn get(db: &Database, authority: &Authority, name: &str, fields: &[&str]) -> Result<Option<Row>, QueryError> {
    db.get_record_shaped(authority, &notes(), &RowId::from(test_id(name).as_str()), Some(&names(fields)))
}

#[test]
fn find_with_fields_gives_the_listed_fields_id_and_version() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let rows = find(&db, &Authority::Full, &["title", "meta"]).unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(keys(row), set(&["id", "title", "meta", "_version"]));
    }
    assert_eq!(row_of(&rows, "a1")["meta"], Value::Json(json!({ "k": 1 })));
}

#[test]
fn an_empty_list_gives_id_and_version() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let rows = find(&db, &Authority::Full, &[]).unwrap();
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(keys(row), set(&["id", "_version"]));
    }
    let row = get(&db, &Authority::Full, "b1", &[]).unwrap().unwrap();
    assert_eq!(keys(&row), set(&["id", "_version"]));
}

#[test]
fn where_and_order_by_can_use_a_field_that_is_not_listed() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let filter: Expr = ferrobase_data::condition_from_str(&json!({ "rank": { "_gt": 1 } }).to_string()).unwrap();
    let order = [OrderTerm { field: "rank".into(), direction: Direction::Desc, nulls: Nulls::Last }];
    let shape = ReadShape { fields: Some(names(&["title"])), ..ReadShape::default() };
    let rows = db
        .find_records_shaped(
            &Authority::Full,
            &notes(),
            &FindQuery { filter: Some(&filter), order: &order, limit: None, expand: None, shape: &shape },
        )
        .unwrap();
    assert_eq!(rows.iter().map(id_of).collect::<Vec<_>>(), vec![test_id("a1"), test_id("b2")]);
    assert!(rows.iter().all(|row| !row.contains_key("rank")), "{rows:?}");
}

#[test]
fn an_unknown_or_duplicate_name_is_invalid_request() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let full = Authority::Full;
    for list in [&["title", "nope"][..], &["title", "title"][..], &["_version", "_version"][..]] {
        let found = find(&db, &full, list).unwrap_err();
        assert_eq!(found.code(), "invalid_request", "find {list:?}: {found}");
        let got = get(&db, &full, "b1", list).unwrap_err();
        assert_eq!(got.code(), "invalid_request", "get {list:?}: {got}");
    }
    // `_version` is accepted with no effect, as `id` is (owner answer O5).
    for row in find(&db, &full, &["_version"]).unwrap() {
        assert_eq!(keys(&row), set(&["id", "_version"]));
    }
    let row = get(&db, &full, "b1", &["_version", "id"]).unwrap().unwrap();
    assert_eq!(keys(&row), set(&["id", "_version"]));
}

#[test]
fn a_hidden_field_in_the_list_is_absent_as_in_a_read_with_no_list() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let rows = find(&db, &Authority::User(bob()), &["title", "vault"]).unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|row| !row.contains_key("vault")), "{rows:?}");
    let got = get(&db, &Authority::User(bob()), "b1", &["title", "vault"]).unwrap().unwrap();
    assert!(!got.contains_key("vault"), "{got:?}");
    let rows = find(&db, &Authority::User(admin()), &["title", "vault"]).unwrap();
    assert_eq!(row_of(&rows, "b1").get("vault"), Some(&text("v")));
}

#[test]
fn a_field_rule_sees_its_columns_when_they_are_not_listed() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let rows = find(&db, &Authority::User(bob()), &["secret"]).unwrap();
    assert_eq!(row_of(&rows, "b1").get("secret"), Some(&text("sb")));
    assert!(rows.iter().all(|row| !row.contains_key("owner")), "{rows:?}");
    let got = get(&db, &Authority::User(bob()), "b1", &["secret"]).unwrap().unwrap();
    assert_eq!(keys(&got), set(&["id", "secret", "_version"]));
    let rows = find(&db, &Authority::User(alice()), &["secret"]).unwrap();
    assert!(!row_of(&rows, "b1").contains_key("secret"), "{rows:?}");
    assert!(rows.iter().all(|row| !row.contains_key("owner")), "{rows:?}");
}

/// A field named `expand` is a field like any other: when only a read rule reads it, it is a rule column (ruling R4),
/// and the row does not return it. The key `expand` of related records cannot collide with it: `check_reserved` refuses
/// a plan over a collection with such a field.
#[test]
fn a_field_named_expand_that_only_a_rule_reads_is_not_returned() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let tagged = CollectionName::parse("demo/tagged").unwrap();
    let row = |id: &str, tag: &str| Op::Insert {
        collection: tagged.clone(),
        row: [("id", text(&test_id(id))), ("expand", text(tag)), ("body", text("b"))]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    };
    db.write_as(&Authority::Full, vec![row("t1", "open"), row("t2", "shut")]).unwrap();
    let as_bob = Authority::User(bob());
    let shape = ReadShape { fields: Some(names(&["body"])), ..ReadShape::default() };
    let rows = db
        .find_records_shaped(&as_bob, &tagged, &FindQuery { filter: None, order: &[], limit: None, expand: None, shape: &shape })
        .unwrap();
    assert_eq!(keys(row_of(&rows, "t1")), set(&["id", "body", "_version"]));
    assert_eq!(keys(row_of(&rows, "t2")), set(&["id", "_version"]));
    let got = db.get_record_shaped(&as_bob, &tagged, &RowId::from(test_id("t1").as_str()), Some(&names(&["body"]))).unwrap().unwrap();
    assert_eq!(keys(&got), set(&["id", "body", "_version"]));
    // Listed, the field is returned.
    let got = db.get_record_shaped(&as_bob, &tagged, &RowId::from(test_id("t2").as_str()), Some(&names(&["expand"]))).unwrap().unwrap();
    assert_eq!(got.get("expand"), Some(&text("shut")));
}

#[test]
fn get_with_fields_gives_the_listed_fields() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let row = get(&db, &Authority::Full, "a1", &["title"]).unwrap().unwrap();
    assert_eq!(keys(&row), set(&["id", "title", "_version"]));
    assert_eq!(row["title"], text("t"));
}
