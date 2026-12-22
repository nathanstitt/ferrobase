//! The reads of server code: `get_record`, `find_records` and `stored_rows`, with full authority and with
//! the rules of a user. A user read is the read of a `sub` (one `condition`, the rule in the SQL), so a row
//! that the read rule refuses is never in the answer, whatever the filter, the order or the limit.
use std::path::Path;

use ferrobase_data::{
    AggregateError, Authority, CollectionName, Database, Direction, Expr, ExprError, MAX_FIND_ROWS, Nulls, Op, Options, OrderError,
    OrderTerm, PackageName, QueryError, Row, RowId, Scalar, Schema, User, Value, test_id,
};
use serde_json::json;

use crate::support;

/// `notes`: a user reads a row that is theirs or that is not private. `secret` is readable by the row's
/// owner; `vault` by an admin only (hidden from a member in every row). `label`, `other` and `rank` can
/// be null and have no read rule. Each user may create, update and delete.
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
        "hidden": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "create": {} }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

fn hidden() -> CollectionName {
    CollectionName::parse("demo/hidden").unwrap()
}

fn member(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

fn alice() -> User {
    member("alice")
}

fn bob() -> User {
    member("bob")
}

fn as_alice() -> Authority {
    Authority::User(alice())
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

/// A note of `owner` with the given extra fields.
fn note(id: &str, owner: &User, extra: &[(&str, Value)]) -> Op {
    let mut row: Row = [("id", text(&test_id(id))), ("owner", text(owner.id.as_str())), ("title", text("t"))]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    row.extend(extra.iter().map(|(key, value)| ((*key).to_string(), value.clone())));
    Op::Insert { collection: notes(), row }
}

fn write(db: &Database, ops: Vec<Op>) {
    db.write_as(&Authority::Full, ops).unwrap();
}

/// `a1` (alice's, private, secret "sa"), `b1` (bob's, public, secret "sb"), `b2` (bob's, private, secret
/// "sb2"), each with vault "v".
fn sample(db: &Database) {
    let vault = ("vault", text("v"));
    write(
        db,
        vec![
            note("a1", &alice(), &[("private", Value::Bool(true)), ("secret", text("sa")), vault.clone(), ("rank", Value::Int(3))]),
            note("b1", &bob(), &[("secret", text("sb")), vault.clone(), ("rank", Value::Int(1))]),
            note("b2", &bob(), &[("private", Value::Bool(true)), ("secret", text("sb2")), vault, ("rank", Value::Int(2))]),
        ],
    );
}

fn expr(json: serde_json::Value) -> Expr {
    ferrobase_data::condition_from_str(&json.to_string()).unwrap()
}

fn term(field: &str, direction: Direction) -> OrderTerm {
    OrderTerm { field: field.into(), direction, nulls: Nulls::Last }
}

fn find(db: &Database, authority: &Authority, filter: Option<&Expr>) -> Result<Vec<Row>, QueryError> {
    db.find_records(authority, &notes(), filter, &[], None)
}

fn ids(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| row["id"].clone())
        .map(|id| match id {
            Value::Text(id) => id,
            other => panic!("an id: {other:?}"),
        })
        .collect()
}

/// The test ids of `names`, in id order.
fn sorted(names: &[&str]) -> Vec<String> {
    let mut ids: Vec<String> = names.iter().map(|name| test_id(name)).collect();
    ids.sort();
    ids
}

#[test]
fn find_with_full_authority_returns_hidden_rows_and_hidden_fields() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let rows = find(&db, &Authority::Full, None).unwrap();
    assert_eq!(ids(&rows), sorted(&["a1", "b1", "b2"]));
    for row in &rows {
        assert!(row.contains_key("secret") && row.contains_key("vault") && row.contains_key("_version"), "{row:?}");
    }
    // A filter and an order on fields that a member cannot read.
    let filter = expr(json!({ "vault": { "_eq": "v" }, "secret": { "_eq": "sb2" } }));
    let rows = db.find_records(&Authority::Full, &notes(), Some(&filter), &[term("vault", Direction::Asc)], None).unwrap();
    assert_eq!(ids(&rows), vec![test_id("b2")]);
    // A collection with no read rule.
    write(
        &db,
        vec![Op::Insert { collection: hidden(), row: [("id".to_string(), text(&test_id("h1"))), ("title".to_string(), text("h"))].into() }],
    );
    assert_eq!(db.find_records(&Authority::Full, &hidden(), None, &[], None).unwrap().len(), 1);
    assert!(db.find_records(&as_alice(), &hidden(), None, &[], None).unwrap().is_empty());
}

#[test]
fn find_as_a_user_equals_query_for_that_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let filters = [
        None,
        Some(expr(json!({ "rank": { "_gte": 2 } }))),
        Some(expr(json!({ "secret": { "_is_null": true } }))),
        Some(expr(json!({ "_or": [{ "secret": { "_eq": "sb" } }, { "owner": { "_eq": test_id("alice") } }] }))),
    ];
    let mut seen = 0;
    for user in [alice(), bob()] {
        for filter in &filters {
            let found = find(&db, &Authority::User(user.clone()), filter.as_ref()).unwrap();
            let queried = db.query(&user, &notes(), filter.as_ref()).unwrap().rows;
            assert_eq!(found, queried, "{user:?} {filter:?}");
            seen += 1;
        }
    }
    assert_eq!(seen, 8);
    // Alice sees her own row and bob's public row; bob's `secret` is hidden from her.
    let rows = find(&db, &as_alice(), None).unwrap();
    assert_eq!(ids(&rows), sorted(&["a1", "b1"]));
    let b1 = rows.iter().find(|row| row["id"] == text(&test_id("b1"))).unwrap();
    assert!(!b1.contains_key("secret") && !b1.contains_key("vault"), "{b1:?}");
}

#[test]
fn find_reads_exactly_limit_rows_in_the_order_then_id() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    write(&db, ["c", "d", "e", "f"].iter().map(|name| note(name, &alice(), &[])).collect());
    let order = [term("title", Direction::Asc)];
    for authority in [Authority::Full, as_alice()] {
        let rows = db.find_records(&authority, &notes(), None, &order, Some(2)).unwrap();
        assert_eq!(ids(&rows), sorted(&["c", "d", "e", "f"])[..2].to_vec(), "{authority:?}");
    }
    // The order of the terms comes first; no term is the order of `id`.
    write(&db, vec![note("g", &alice(), &[("rank", Value::Int(9))]), note("h", &alice(), &[("rank", Value::Int(8))])]);
    let rows = db.find_records(&Authority::Full, &notes(), None, &[term("rank", Direction::Desc)], Some(2)).unwrap();
    assert_eq!(ids(&rows), vec![test_id("g"), test_id("h")]);
    let rows = db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap();
    assert_eq!(ids(&rows), sorted(&["c", "d", "e", "f", "g", "h"]));
}

/// The rule comes before the order and the limit: the rows that alice cannot read come first in the
/// order and do not take places of the limit.
#[test]
fn the_limit_and_the_order_apply_after_the_rule() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let private = ("private", Value::Bool(true));
    write(
        &db,
        vec![
            note("p1", &bob(), &[private.clone(), ("rank", Value::Int(1))]),
            note("p2", &bob(), &[private, ("rank", Value::Int(2))]),
            note("q3", &alice(), &[("rank", Value::Int(3))]),
            note("q4", &bob(), &[("rank", Value::Int(4))]),
            note("q5", &alice(), &[("rank", Value::Int(5))]),
        ],
    );
    let rows = db.find_records(&as_alice(), &notes(), None, &[term("rank", Direction::Asc)], Some(2)).unwrap();
    assert_eq!(ids(&rows), vec![test_id("q3"), test_id("q4")]);
    let rows = db.find_records(&Authority::Full, &notes(), None, &[term("rank", Direction::Asc)], Some(2)).unwrap();
    assert_eq!(ids(&rows), vec![test_id("p1"), test_id("p2")]);
}

/// A field that the read rule of a field hides in a row that the user can read orders as null.
#[test]
fn an_order_on_a_field_hidden_in_a_row_sorts_it_as_null() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    write(&db, vec![note("a1", &alice(), &[("secret", text("z"))]), note("b1", &bob(), &[("secret", text("a"))])]);
    let order = [OrderTerm { field: "secret".into(), direction: Direction::Asc, nulls: Nulls::Last }];
    let rows = db.find_records(&as_alice(), &notes(), None, &order, None).unwrap();
    assert_eq!(ids(&rows), vec![test_id("a1"), test_id("b1")]);
    let rows = db.find_records(&Authority::Full, &notes(), None, &order, None).unwrap();
    assert_eq!(ids(&rows), vec![test_id("b1"), test_id("a1")]);
}

/// No filter finds a row that the read rule refuses, also a filter on the row's hidden fields, and a
/// filter on a field that is hidden in a readable row sees null, not the value.
#[test]
fn a_filter_cannot_probe_a_hidden_row_or_a_hidden_value() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let probes = [
        json!({ "secret": { "_eq": "sb2" } }),
        json!({ "_not": { "secret": { "_eq": "x" } } }),
        json!({ "secret": { "_is_null": true } }),
        json!({ "secret": { "_is_null": false } }),
        json!({ "_or": [{ "secret": { "_eq": "sb2" } }, { "secret": { "_is_null": true } }] }),
        json!({ "rank": { "_eq": 2 } }),
        json!({ "private": { "_eq": true } }),
        json!({ "owner": { "_eq": test_id("bob") } }),
    ];
    let mut seen = 0;
    for probe in &probes {
        let rows = find(&db, &as_alice(), Some(&expr(probe.clone()))).unwrap();
        assert!(!ids(&rows).contains(&test_id("b2")), "{probe}: alice found bob's private row");
        seen += 1;
    }
    assert_eq!(seen, probes.len());
    // Bob's public row: its secret is hidden from alice, so a filter on the real value finds nothing and
    // a filter on null finds it.
    let by_value = find(&db, &as_alice(), Some(&expr(json!({ "secret": { "_eq": "sb" } })))).unwrap();
    assert!(by_value.is_empty(), "{by_value:?}");
    let by_null = find(&db, &as_alice(), Some(&expr(json!({ "secret": { "_is_null": true } })))).unwrap();
    assert_eq!(ids(&by_null), vec![test_id("b1")]);
    // With full authority the same filters find the real values.
    assert_eq!(ids(&find(&db, &Authority::Full, Some(&expr(json!({ "secret": { "_eq": "sb2" } })))).unwrap()), vec![test_id("b2")]);
    // A field hidden in each row is refused for the user, and not for the system.
    let vault = expr(json!({ "vault": { "_eq": "v" } }));
    assert_eq!(find(&db, &as_alice(), Some(&vault)), Err(QueryError::InvalidExpression(ExprError::HiddenField { field: "vault".into() })));
    assert_eq!(find(&db, &Authority::Full, Some(&vault)).unwrap().len(), 3);
    let order = [term("vault", Direction::Asc)];
    let error = db.find_records(&as_alice(), &notes(), None, &order, None).unwrap_err();
    assert_eq!(error, QueryError::InvalidOrder(OrderError::HiddenField { field: "vault".into() }));
}

/// 10,001 rows: with no limit a read of all of them is `too_many_rows`; a limit of 10,000 reads 10,000.
/// The rows that the rule refuses do not count: alice reads her one row.
#[test]
fn find_with_no_limit_and_10_001_rows_is_too_many_rows() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let private = ("private", Value::Bool(true));
    let mut ops: Vec<Op> = (0..=MAX_FIND_ROWS).map(|index| note(&format!("r{index}"), &bob(), std::slice::from_ref(&private))).collect();
    assert_eq!(ops.len(), 10_001);
    ops.push(note("mine", &alice(), &[]));
    write(&db, ops);
    let error = find(&db, &Authority::Full, Some(&expr(json!({ "private": { "_eq": true } })))).unwrap_err();
    assert_eq!(error, QueryError::TooManyRows { limit: MAX_FIND_ROWS });
    assert_eq!(error.code(), "too_many_rows");
    let rows = db.find_records(&Authority::Full, &notes(), None, &[], Some(MAX_FIND_ROWS)).unwrap();
    assert_eq!(rows.len(), MAX_FIND_ROWS);
    assert_eq!(ids(&find(&db, &as_alice(), None).unwrap()), vec![test_id("mine")]);
}

#[test]
fn a_limit_of_0_or_10_001_is_invalid_order() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    assert_eq!(MAX_FIND_ROWS, 10_000);
    for limit in [0, MAX_FIND_ROWS + 1] {
        for authority in [Authority::Full, as_alice()] {
            let error = db.find_records(&authority, &notes(), None, &[], Some(limit)).unwrap_err();
            assert_eq!(error, QueryError::InvalidOrder(OrderError::LimitOutOfRange { max: MAX_FIND_ROWS }), "{limit}");
            assert_eq!(error.code(), "invalid_order");
        }
    }
    assert!(db.find_records(&Authority::Full, &notes(), None, &[], Some(1)).unwrap().is_empty());
}

#[test]
fn an_order_has_at_most_three_terms_of_known_fields() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let four: Vec<OrderTerm> = ["title", "rank", "label", "other"].iter().map(|field| term(field, Direction::Asc)).collect();
    let error = db.find_records(&Authority::Full, &notes(), None, &four, None).unwrap_err();
    assert_eq!(error, QueryError::InvalidOrder(OrderError::TooManyTerms { limit: 3 }));
    let error = db.find_records(&Authority::Full, &notes(), None, &[term("colour", Direction::Asc)], None).unwrap_err();
    assert_eq!(error, QueryError::InvalidOrder(OrderError::UnknownField { field: "colour".into() }));
    let error = db.find_records(&Authority::Full, &notes(), None, &[term("meta", Direction::Asc)], None).unwrap_err();
    assert_eq!(error, QueryError::InvalidOrder(OrderError::NotOrderable { field: "meta".into() }));
}

#[test]
fn a_filter_with_a_user_value_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let filter = expr(json!({ "owner": { "_eq": { "_user": "id" } } }));
    for authority in [Authority::Full, as_alice()] {
        assert_eq!(find(&db, &authority, Some(&filter)), Err(QueryError::InvalidExpression(ExprError::UserNotAllowed)), "{authority:?}");
    }
    // A user value in an `is_null`, inside a `not`.
    let nested = Expr::Not(Box::new(Expr::IsNull(Box::new(Expr::User("id".into())))));
    assert_eq!(find(&db, &Authority::Full, Some(&nested)), Err(QueryError::InvalidExpression(ExprError::UserNotAllowed)));
}

#[test]
fn an_unknown_collection_an_unknown_field_and_a_json_field_are_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let other = CollectionName::parse("demo/other").unwrap();
    for authority in [Authority::Full, as_alice()] {
        let error = db.find_records(&authority, &other, None, &[], None).unwrap_err();
        assert_eq!(error, QueryError::UnknownCollection(other.clone()));
        assert_eq!(error.code(), "unknown_collection");
        let error = db.get_record(&authority, &other, &RowId::from(test_id("x").as_str())).unwrap_err();
        assert_eq!(error.code(), "unknown_collection");
        let error = find(&db, &authority, Some(&expr(json!({ "colour": { "_eq": "red" } })))).unwrap_err();
        assert_eq!(error, QueryError::InvalidExpression(ExprError::UnknownField("colour".into())));
        assert_eq!(error.code(), "invalid_expression");
        let error = find(&db, &authority, Some(&expr(json!({ "meta": { "_is_null": true } })))).unwrap_err();
        assert_eq!(error, QueryError::InvalidExpression(ExprError::JsonOperand { field: "meta".into() }));
    }
}

/// Null is refused as a literal, as in a rule: in a comparison and in the list of `in`.
#[test]
fn a_null_literal_is_refused_with_the_hint() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let field = || Box::new(Expr::Field("label".into()));
    let null = || Box::new(Expr::Value(Scalar::Null));
    let comparisons = [
        ("_eq", Expr::Eq(field(), null())),
        ("_neq", Expr::Ne(field(), null())),
        ("_lt", Expr::Lt(field(), null())),
        ("_lte", Expr::Lte(null(), field())),
        ("_gt", Expr::Gt(field(), null())),
        ("_gte", Expr::Gte(field(), null())),
    ];
    for authority in [Authority::Full, as_alice()] {
        for (operator, filter) in &comparisons {
            let error = find(&db, &authority, Some(filter)).unwrap_err();
            assert_eq!(error, QueryError::InvalidExpression(ExprError::NullLiteral { operator: (*operator).into() }));
            assert!(error.to_string().contains("_is_null"), "{error}");
        }
        let list = Expr::In(field(), vec![Scalar::Text("x".into()), Scalar::Null]);
        assert_eq!(find(&db, &authority, Some(&list)), Err(QueryError::InvalidExpression(ExprError::NullInList)));
    }
}

/// Each form of section 2 of the null logic spec gives no match on a row where its fields are null,
/// with full authority and with a user; and a filter gives the rows for which the rule engine
/// (`Expr::eval`) is true, also for a literal of another kind than its field.
#[test]
fn the_null_rules_and_the_kinds_are_those_of_the_rules() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    write(&db, vec![note("z", &alice(), &[]), note("y", &alice(), &[("label", text("y")), ("other", text("y")), ("rank", Value::Int(5))])]);
    let no_match_on_z = [
        json!({ "_not": { "label": { "_eq": "x" } } }),
        json!({ "label": { "_nin": ["x", "y"] } }),
        json!({ "label": { "_eq": { "_field": "other" } } }),
        json!({ "_not": { "rank": { "_gt": 1 } } }),
        json!({ "_not": { "_and": [{ "label": { "_eq": "x" } }, { "private": { "_eq": false } }] } }),
        json!({ "_not": { "_or": [{ "label": { "_eq": "x" } }, { "private": { "_eq": true } }] } }),
    ];
    let kinds = [
        json!({ "title": { "_eq": 5 } }),
        json!({ "title": { "_neq": 5 } }),
        json!({ "rank": { "_eq": "5" } }),
        json!({ "rank": { "_lt": "a" } }),
        json!({ "private": { "_eq": 0 } }),
        json!({ "label": { "_in": [5, "y"] } }),
    ];
    let full_rows = find(&db, &Authority::Full, None).unwrap();
    assert_eq!(full_rows.len(), 2);
    let mut seen = 0;
    for filter in no_match_on_z.iter().chain(&kinds) {
        let tree = expr(filter.clone());
        let by_rule: Vec<String> = ids(&full_rows.iter().filter(|row| tree.eval(row, &alice())).cloned().collect::<Vec<_>>());
        for authority in [Authority::Full, as_alice()] {
            let found = ids(&find(&db, &authority, Some(&tree)).unwrap());
            assert_eq!(found, by_rule, "{filter} {authority:?}");
            if no_match_on_z.contains(filter) {
                assert!(!found.contains(&test_id("z")), "{filter} matched the row of nulls");
            }
        }
        seen += 1;
    }
    assert_eq!(seen, 12);
}

#[test]
fn get_as_a_user_who_cannot_read_the_row_is_none() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let b2: RowId = test_id("b2").as_str().into();
    assert_eq!(db.get_record(&as_alice(), &notes(), &b2).unwrap(), None);
    let full = db.get_record(&Authority::Full, &notes(), &b2).unwrap().unwrap();
    assert_eq!((full["secret"].clone(), full["vault"].clone()), (text("sb2"), text("v")));
    assert_eq!(full["_version"], Value::Int(1));
    // A readable row is projected for the user; a missing id is `None` for both.
    let b1 = db.get_record(&as_alice(), &notes(), &test_id("b1").as_str().into()).unwrap().unwrap();
    assert!(!b1.contains_key("secret") && b1.contains_key("title"), "{b1:?}");
    let own = db.get_record(&as_alice(), &notes(), &test_id("a1").as_str().into()).unwrap().unwrap();
    assert_eq!(own["secret"], text("sa"));
    let missing: RowId = test_id("none").as_str().into();
    assert_eq!(db.get_record(&Authority::Full, &notes(), &missing).unwrap(), None);
    assert_eq!(db.get_record(&as_alice(), &notes(), &missing).unwrap(), None);
}

#[test]
fn stored_rows_gives_none_for_a_missing_id_and_keeps_the_order() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let id = |name: &str| (notes(), RowId::from(test_id(name).as_str()));
    let rows = db.stored_rows(&bob(), &[id("b2"), id("none"), id("b1"), id("b2")]).unwrap();
    let got: Vec<Option<Value>> = rows.iter().map(|row| row.as_ref().map(|row| row["id"].clone())).collect();
    assert_eq!(got, vec![Some(text(&test_id("b2"))), None, Some(text(&test_id("b1"))), Some(text(&test_id("b2")))]);
    // Full rows: also the fields that no member can read.
    assert_eq!(rows[0].as_ref().unwrap()["vault"], text("v"));
    assert!(db.stored_rows(&bob(), &[]).unwrap().is_empty());
    let error = db.stored_rows(&bob(), &[(CollectionName::parse("demo/other").unwrap(), RowId::from(test_id("x").as_str()))]).unwrap_err();
    assert_eq!(error.code(), "unknown_collection");
}

/// No existence oracle (spec section 9.1): the `old` row of a guard is `None` for a row that the user cannot read,
/// as for a row that does not exist; a row that the user can read is there.
#[test]
fn stored_rows_gives_none_for_a_row_that_the_user_cannot_read() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let id = |name: &str| (notes(), RowId::from(test_id(name).as_str()));
    let rows = db.stored_rows(&alice(), &[id("b2"), id("none"), id("b1"), id("a1")]).unwrap();
    let got: Vec<Option<Value>> = rows.iter().map(|row| row.as_ref().map(|row| row["id"].clone())).collect();
    assert_eq!(got, vec![None, None, Some(text(&test_id("b1"))), Some(text(&test_id("a1")))]);
    // A collection with no read rule: no user reads a row of it.
    let title: Row = [("id", text(&test_id("h1"))), ("title", text("t"))].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    write(&db, vec![Op::Insert { collection: hidden(), row: title }]);
    let rows = db.stored_rows(&alice(), &[(hidden(), RowId::from(test_id("h1").as_str()))]).unwrap();
    assert_eq!(rows, vec![None]);
}

/// The count groups of `owner`, as (the owner's user id, the count).
fn owner_counts(db: &Database, authority: &Authority, filter: Option<&Expr>, limit: usize) -> Result<Vec<(Scalar, u64)>, QueryError> {
    db.count_groups(authority, &notes(), filter, "owner", None, limit)
}

/// Each group of `field`, read one group at a time with `after`.
fn paged_counts(db: &Database, authority: &Authority, field: &str) -> Vec<(Scalar, u64)> {
    let mut groups = Vec::new();
    let mut after: Option<Scalar> = None;
    for _ in 0..10 {
        let page = db.count_groups(authority, &notes(), None, field, after.as_ref(), 1).unwrap();
        let Some((last, _)) = page.last().cloned() else { break };
        groups.extend(page);
        after = Some(last);
    }
    groups
}

fn key(user: &User) -> Scalar {
    Scalar::Text(user.id.as_str().to_string())
}

/// `count_groups` with full authority counts each row that the filter keeps, in key order, at most `limit` groups; a
/// filter after the last key gives the next groups, and a limit of 0 is 1.
#[test]
fn count_groups_counts_the_rows_of_each_value_in_key_order() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    // A test id keeps the order of its name.
    let all = vec![(key(&alice()), 1), (key(&bob()), 2)];
    assert_eq!(owner_counts(&db, &Authority::Full, None, 10).unwrap(), all);
    let first = owner_counts(&db, &Authority::Full, None, 1).unwrap();
    assert_eq!(first, all[..1]);
    assert_eq!(owner_counts(&db, &Authority::Full, None, 0).unwrap(), all[..1], "a limit of 0 is 1");
    let next = db.count_groups(&Authority::Full, &notes(), None, "owner", Some(&first[0].0), 1).unwrap();
    assert_eq!(next, all[1..], "the next group");
    assert_eq!(paged_counts(&db, &Authority::Full, "owner"), all);
    let public = expr(json!({ "private": { "_eq": false } }));
    assert_eq!(owner_counts(&db, &Authority::Full, Some(&public), 10).unwrap(), vec![(key(&bob()), 1)]);
    let none = expr(json!({ "title": { "_eq": "none" } }));
    assert_eq!(owner_counts(&db, &Authority::Full, Some(&none), 10).unwrap(), Vec::new(), "no row, no group");
}

/// The pages of a field with nulls give each group one time: the null group comes first, and the page after it starts at
/// the first value (`> null` would match no row and end the read).
#[test]
fn count_groups_pages_past_the_null_group() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    write(&db, vec![note("x1", &alice(), &[("label", text("x"))]), note("y1", &bob(), &[("label", text("y"))])]);
    let expected = vec![(Scalar::Null, 3), (Scalar::Text("x".into()), 1), (Scalar::Text("y".into()), 1)];
    assert_eq!(db.count_groups(&Authority::Full, &notes(), None, "label", None, 10).unwrap(), expected);
    assert_eq!(paged_counts(&db, &Authority::Full, "label"), expected);
}

/// Security: `count_groups` as a user counts only the rows that the read rule lets the user read: bob's private note is
/// not counted for alice (twin: full authority counts it, and bob counts it).
#[test]
fn count_groups_as_a_user_obeys_the_read_rule() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let bob_count = |authority: &Authority| {
        owner_counts(&db, authority, None, 10).unwrap().into_iter().find(|(owner, _)| *owner == key(&bob())).map(|(_, count)| count)
    };
    assert_eq!(bob_count(&as_alice()), Some(1), "alice reads b1, not b2");
    assert_eq!(bob_count(&Authority::User(bob())), Some(2));
    assert_eq!(bob_count(&Authority::Full), Some(2));
    // A filter cannot reach a hidden row either.
    let private = expr(json!({ "private": { "_eq": true }, "owner": { "_eq": bob().id.as_str() } }));
    assert_eq!(owner_counts(&db, &as_alice(), Some(&private), 10).unwrap(), Vec::new());
}

/// A field with a read rule cannot group rows, for each authority (its values would show through the keys); an unknown
/// field and a collection with no such name are refused.
#[test]
fn count_groups_refuses_a_hidden_or_unknown_field() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    for authority in [Authority::Full, as_alice()] {
        let error = db.count_groups(&authority, &notes(), None, "secret", None, 10).unwrap_err();
        assert_eq!(error, QueryError::InvalidAggregate(AggregateError::HiddenField { field: "secret".into() }), "{authority:?}");
        let error = db.count_groups(&authority, &notes(), None, "colour", None, 10).unwrap_err();
        assert_eq!(error, QueryError::InvalidAggregate(AggregateError::UnknownField { field: "colour".into() }));
        let other = CollectionName::parse("demo/other").unwrap();
        assert_eq!(db.count_groups(&authority, &other, None, "owner", None, 10).unwrap_err(), QueryError::UnknownCollection(other));
    }
}
