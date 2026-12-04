//! Field read rules on the way out of the data layer: `query` and `query_ids` give each user the rows
//! without the fields that the user may not read, and a filter sees such a field as null.
use std::{collections::BTreeSet, path::Path};

use ferrobase_data::{
    CollectionName, Database, Expr, ExprError, Op, Options, PackageName, QueryError, Row, RowId, Schema, User, Value, test_id,
};

mod support;

/// `people`: every row is readable. `salary` is readable by the row's owner; `grade` by an admin (a rule
/// that names no row field); `bonus` by a user who is not the row's owner (a rule that reads a field with no read rule: a field
/// rule cannot name a field that has a read rule).
/// `pay`: the row's read rule reads `amount`, which nobody but an admin may read.
const SCHEMA: &str = r#"{
    "formatVersion": 2,
    "collections": {
        "people": {
            "fields": {
                "name": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "salary": { "type": "int", "required": false, "read": { "eq": [{ "field": "owner" }, { "user": "id" }] } },
                "grade": { "type": "int", "required": false, "read": { "eq": [{ "user": "role" }, { "value": "admin" }] } },
                "bonus": { "type": "int", "required": false, "read": { "ne": [{ "field": "owner" }, { "user": "id" }] } }
            },
            "indexes": [],
            "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
        },
        "pay": {
            "fields": {
                "amount": { "type": "int", "required": true, "read": { "eq": [{ "user": "role" }, { "value": "admin" }] } }
            },
            "indexes": [],
            "rules": { "read": { "gt": [{ "field": "amount" }, { "value": 5 }] }, "create": { "and": [] }, "update": { "and": [] }, "delete": null }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("app").unwrap(), SCHEMA).unwrap()
}

fn people() -> CollectionName {
    CollectionName::parse("app/people").unwrap()
}

fn user(id: &str, role: &str) -> User {
    User { id: id.into(), role: role.into() }
}

fn alice() -> User {
    user(&test_id("alice"), "member")
}

fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn person(id: &str, owner: &str, salary: i64) -> Op {
    let row: Row = [
        ("id", Value::Text(id.into())),
        ("name", Value::Text(format!("name {id}"))),
        ("owner", Value::Text(owner.into())),
        ("salary", Value::Int(salary)),
        ("grade", Value::Int(3)),
        ("bonus", Value::Int(1)),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    Op::Insert { collection: people(), row }
}

fn set_salary(id: &str, salary: i64) -> Op {
    Op::Update { collection: people(), id: id.into(), set: [("salary".to_string(), Value::Int(salary))].into() }
}

fn expr(json: serde_json::Value) -> Expr {
    serde_json::from_value(json).unwrap()
}

fn keys(row: &Row) -> BTreeSet<&str> {
    row.keys().map(String::as_str).collect()
}

fn set<'a>(names: &[&'a str]) -> BTreeSet<&'a str> {
    names.iter().copied().collect()
}

fn ids(db: &Database, user: &User, filter: &Expr) -> Vec<String> {
    let snapshot = db.query(user, &people(), Some(filter)).unwrap();
    snapshot
        .rows
        .iter()
        .map(|row| match &row["id"] {
            Value::Text(id) => id.clone(),
            other => panic!("an id that is not text: {other:?}"),
        })
        .collect()
}

/// Alice owns `a1` (salary 100); bob owns `b1` (salary 10) and `b2` (salary 100).
fn sample(db: &Database) {
    db.write(
        &alice(),
        vec![
            person(&test_id("a1"), &test_id("alice"), 100),
            person(&test_id("b1"), &test_id("bob"), 10),
            person(&test_id("b2"), &test_id("bob"), 100),
        ],
    )
    .unwrap();
}

#[test]
fn a_snapshot_lacks_the_hidden_keys_for_each_user_and_each_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let rows = db.query(&alice(), &people(), None).unwrap().rows;
    assert_eq!(keys(&rows[0]), set(&["id", "name", "owner", "salary", "_version"]), "a1: own salary, no own bonus");
    assert_eq!(keys(&rows[1]), set(&["id", "name", "owner", "bonus", "_version"]), "b1: no salary, another's bonus");
    assert_eq!(keys(&rows[2]), set(&["id", "name", "owner", "bonus", "_version"]), "b2: as b1");
    let admin = db.query(&user(&test_id("carol"), "admin"), &people(), None).unwrap().rows;
    assert_eq!(keys(&admin[0]), set(&["id", "name", "owner", "grade", "bonus", "_version"]));
    assert_eq!(keys(&admin[1]), set(&["id", "name", "owner", "grade", "bonus", "_version"]));
}

#[test]
fn query_ids_projects_the_rows_as_query_does() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let ids: Vec<RowId> = vec![test_id("a1").into(), test_id("b1").into()];
    let rows = db.query_ids(&alice(), &people(), None, &ids).unwrap().rows;
    assert_eq!(rows, db.query(&alice(), &people(), None).unwrap().rows[..2]);
    assert!(!rows[1].contains_key("salary"));
}

/// Review focus 1: the filters that an attacker can build to probe a hidden salary.
fn probes() -> Vec<Expr> {
    let salary = || serde_json::json!({ "field": "salary" });
    [
        serde_json::json!({ "eq": [salary(), { "value": 100 }] }),
        serde_json::json!({ "eq": [salary(), { "value": 10 }] }),
        serde_json::json!({ "gt": [salary(), { "value": 50 }] }),
        serde_json::json!({ "lte": [{ "value": 50 }, salary()] }),
        serde_json::json!({ "in": [salary(), [{ "value": 10 }, { "value": 100 }]] }),
        serde_json::json!({ "not": { "eq": [salary(), { "value": 10 }] } }),
        serde_json::json!({ "eq": [salary(), { "value": null }] }),
        serde_json::json!({ "ne": [salary(), { "value": null }] }),
        serde_json::json!({ "ne": [salary(), { "field": "owner" }] }),
        serde_json::json!({ "and": [{ "ne": [salary(), { "value": 10 }] }, { "ne": [{ "field": "owner" }, { "value": test_id("alice") }] }] }),
    ]
    .into_iter()
    .map(expr)
    .collect()
}

#[test]
fn a_filter_on_a_hidden_field_does_not_select_by_its_real_value() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    for probe in probes() {
        let found = ids(&db, &alice(), &probe);
        assert_eq!(found.contains(&test_id("b1")), found.contains(&test_id("b2")), "{probe:?}: {found:?}");
    }
    // The hidden salary reads as null; the own salary is the real one.
    assert_eq!(ids(&db, &alice(), &probes()[6]), [test_id("b1"), test_id("b2")]);
    assert_eq!(ids(&db, &alice(), &probes()[2]), [test_id("a1")]);
    // Bob sees his own salaries.
    assert_eq!(ids(&db, &user(&test_id("bob"), "member"), &probes()[2]), [test_id("b2")]);
}

#[test]
fn the_rows_that_a_filter_gives_do_not_depend_on_hidden_values() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let before: Vec<Vec<String>> = probes().iter().map(|probe| ids(&db, &alice(), probe)).collect();
    db.write(&alice(), vec![set_salary(&test_id("b1"), 100), set_salary(&test_id("b2"), 7)]).unwrap();
    let after: Vec<Vec<String>> = probes().iter().map(|probe| ids(&db, &alice(), probe)).collect();
    assert_eq!(before, after);
    // Bob's answers do change: the values are his.
    assert_eq!(ids(&db, &user(&test_id("bob"), "member"), &probes()[2]), [test_id("b1")]);
}

#[test]
fn a_filter_on_a_statically_hidden_field_is_invalid_expression_and_names_the_field() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sample(&db);
    let filter = expr(
        serde_json::json!({ "or": [{ "eq": [{ "field": "name" }, { "value": "x" }] }, { "in": [{ "field": "grade" }, [{ "value": 3 }]] }] }),
    );
    let refused = db.query(&alice(), &people(), Some(&filter)).unwrap_err();
    assert_eq!(refused, QueryError::InvalidExpression(ExprError::HiddenField { field: "grade".into() }));
    assert_eq!(refused.code(), "invalid_expression");
    let message = refused.to_string();
    assert!(message.contains("\"grade\"") && !message.contains('3'), "{message}");
    assert_eq!(db.query_ids(&alice(), &people(), Some(&filter), &[test_id("a1").into()]).unwrap_err(), refused);
    // An admin can read the field, so the filter is fine.
    assert_eq!(db.query(&user(&test_id("carol"), "admin"), &people(), Some(&filter)).unwrap().rows.len(), 3);
}

#[test]
fn the_read_rule_of_the_row_sees_the_real_value_of_a_hidden_field() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let pay = CollectionName::parse("app/pay").unwrap();
    let insert = |id: &str, amount: i64| Op::Insert {
        collection: pay.clone(),
        row: [("id".to_string(), Value::Text(id.into())), ("amount".to_string(), Value::Int(amount))].into(),
    };
    db.write(&alice(), vec![insert(&test_id("low"), 1), insert(&test_id("high"), 9)]).unwrap();
    let rows = db.query(&alice(), &pay, None).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(keys(&rows[0]), set(&["id", "_version"]));
    assert_eq!(rows[0]["id"], Value::Text(test_id("high")));
}

#[test]
fn a_masked_node_cannot_come_from_json_and_check_refuses_it() {
    let json = serde_json::json!({ "masked": { "field": "salary", "rule": { "and": [] } } });
    assert!(serde_json::from_value::<Expr>(json).is_err());
    let nested = serde_json::json!({ "eq": [{ "masked": { "field": "salary", "rule": { "and": [] } } }, { "value": 1 }] });
    assert!(serde_json::from_value::<Expr>(nested).is_err());
    let masked = Expr::Eq(
        Box::new(Expr::Masked { field: "salary".into(), rule: Box::new(Expr::And(vec![])) }),
        Box::new(Expr::Value(ferrobase_data::Scalar::Int(1))),
    );
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let refused = db.query(&alice(), &people(), Some(&masked)).unwrap_err();
    assert_eq!(refused.code(), "invalid_expression", "{refused}");
}
