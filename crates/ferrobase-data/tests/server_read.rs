//! The reads of server code: `get_record`, `find_records` and `stored_rows`, with full authority and with
//! the rules of a user. A user read is the read of a `sub` (one `condition`, the rule in the SQL), so a row
//! that the read rule refuses is never in the answer, whatever the filter, the order or the limit.
use std::path::Path;

use ferrobase_data::{
    Authority, ByteStop, CollectionName, Database, Direction, Expr, ExprError, MAX_FIND_ROWS, Nulls, Op, Options, OrderError, OrderTerm,
    PackageName, QueryError, Row, RowId, Scalar, Schema, User, Value, test_id,
};
use serde_json::json;

use crate::support;

/// `notes`: a user reads a row that is theirs or that is not private. `secret` is readable by the row's
/// owner; `vault` by an admin only (hidden from a member in every row). `label`, `other` and `rank` can
/// be null and have no read rule. Each user may create, update and delete.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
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

/// The stored bytes of a row read with full authority (every column, and `_version`): the byte length of a text, 8 for
/// an integer or a boolean (SQLite stores it as an integer), 0 for null.
fn stored_bytes(row: &Row) -> u64 {
    row.values()
        .map(|value| match value {
            Value::Null => 0,
            Value::Bool(_) | Value::Int(_) | Value::Real(_) => 8,
            Value::Text(text) => text.len() as u64,
            Value::Json(json) => panic!("the tests of find_within write no json value: {json}"),
            Value::StoredJson(json) => panic!("the tests of find_within write no json value: {}", json.text()),
        })
        .sum()
}

/// The stored bytes of the note `name`, from a read with full authority.
fn bytes_of(db: &Database, name: &str) -> u64 {
    let row = db.get_record(&Authority::Full, &notes(), &RowId::from(test_id(name).as_str())).unwrap();
    stored_bytes(&row.unwrap_or_else(|| panic!("the note {name} is stored")))
}

fn bound(bytes: u64) -> std::num::NonZeroU64 {
    std::num::NonZeroU64::new(bytes).unwrap()
}

/// The notes `w1`, `w2`, `w3` of alice, each with a `title` of 1,000 bytes.
fn wide_notes(db: &Database) {
    let title = "a".repeat(1_000);
    write(db, ["w1", "w2", "w3"].iter().map(|name| note(name, &alice(), &[("title", text(&title))])).collect());
}

/// Y1: the read adds rows while the sum of their stored bytes is at most the bound; the first row that does not fit is
/// named. Twin: a bound of all the bytes gives all the rows and no stop.
#[test]
fn find_within_stops_before_the_byte_bound() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    wide_notes(&db);
    let [w1, w2, w3] = ["w1", "w2", "w3"].map(|name| bytes_of(&db, name));
    assert!(w1 > 1_000 && w2 > 1_000 && w3 > 1_000, "{w1} {w2} {w3}");
    let read = db.find_records_within(&Authority::Full, &notes(), None, &[], 50, bound(w1 + w2 + 1)).unwrap();
    assert_eq!(ids(&read.rows), sorted(&["w1", "w2"]));
    assert_eq!(read.stop, Some(ByteStop { next: RowId::from(test_id("w3").as_str()), next_bytes: w3 }));
    let read = db.find_records_within(&Authority::Full, &notes(), None, &[], 50, bound(w1 + w2 + w3)).unwrap();
    assert_eq!(ids(&read.rows), sorted(&["w1", "w2", "w3"]));
    assert_eq!(read.stop, None);
}

/// Y2: a row alone above the bound gives no row and a stop that names it.
#[test]
fn a_row_alone_above_the_bound_is_named() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    wide_notes(&db);
    let w1 = bytes_of(&db, "w1");
    let read = db.find_records_within(&Authority::Full, &notes(), None, &[], 50, bound(w1 - 1)).unwrap();
    assert!(read.rows.is_empty(), "{:?}", ids(&read.rows));
    let stop = read.stop.expect("the bound stops the read at the first row");
    assert_eq!(stop.next, RowId::from(test_id("w1").as_str()));
    assert_eq!(stop.next_bytes, w1);
    assert!(stop.next_bytes > w1 - 1);
}

/// Y3: a read that stops at `limit` has no byte stop.
#[test]
fn the_limit_is_not_a_byte_stop() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    wide_notes(&db);
    let read = db.find_records_within(&Authority::Full, &notes(), None, &[], 2, bound(u64::MAX)).unwrap();
    assert_eq!(ids(&read.rows), sorted(&["w1", "w2"]));
    assert_eq!(read.stop, None);
}

/// Y4: the measure is of stored bytes, not of characters: a `title` of 500 `é` counts 1,000.
#[test]
fn the_bytes_are_stored_bytes() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let title = "é".repeat(500);
    assert_eq!(title.len(), 1_000);
    write(&db, vec![note("e1", &alice(), &[("title", text(&title))])]);
    let e1 = bytes_of(&db, "e1");
    assert!(e1 > 1_000, "{e1}");
    // Between the bytes with the title as 500 characters and as 1,000 bytes.
    let read = db.find_records_within(&Authority::Full, &notes(), None, &[], 50, bound(e1 - 1)).unwrap();
    assert!(read.rows.is_empty(), "{:?}", ids(&read.rows));
    assert_eq!(read.stop, Some(ByteStop { next: RowId::from(test_id("e1").as_str()), next_bytes: e1 }));
    let read = db.find_records_within(&Authority::Full, &notes(), None, &[], 50, bound(e1)).unwrap();
    assert_eq!(ids(&read.rows), sorted(&["e1"]));
    assert_eq!(read.stop, None);
}

/// Y5 (S36): a member's read. Bob's private note between two readable notes is not read, not counted and not named; a
/// field that the field read rule hides is counted (the bound is the bytes of the full rows) but not returned.
#[test]
fn find_within_keeps_the_rules() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let wide = "b".repeat(1_000);
    write(
        &db,
        vec![
            note("r1", &alice(), &[]),
            note("r2", &bob(), &[("private", Value::Bool(true)), ("title", text(&wide)), ("secret", text("hidden"))]),
            note("r3", &bob(), &[("secret", text("sb"))]),
        ],
    );
    let visible = bytes_of(&db, "r1") + bytes_of(&db, "r3");
    let read = db.find_records_within(&as_alice(), &notes(), None, &[], 50, bound(visible)).unwrap();
    assert_eq!(ids(&read.rows), sorted(&["r1", "r3"]));
    assert_eq!(read.stop, None);
    let r3 = read.rows.iter().find(|row| row["id"] == text(&test_id("r3"))).expect("alice reads bob's public note");
    assert!(!r3.contains_key("secret") && !r3.contains_key("vault"), "{r3:?}");
    // Twin: one byte less stops at r3, and the stop names r3, never r2.
    let read = db.find_records_within(&as_alice(), &notes(), None, &[], 50, bound(visible - 1)).unwrap();
    assert_eq!(ids(&read.rows), sorted(&["r1"]));
    assert_eq!(read.stop.map(|stop| stop.next), Some(RowId::from(test_id("r3").as_str())));
}

/// Y8: a `limit` of 0 or above `MAX_FIND_ROWS` is `invalid_order`; twin: 1 and `MAX_FIND_ROWS` pass.
#[test]
fn a_limit_out_of_range_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    wide_notes(&db);
    for limit in [0, MAX_FIND_ROWS + 1] {
        for authority in [Authority::Full, as_alice()] {
            let read = db.find_records_within(&authority, &notes(), None, &[], limit, bound(u64::MAX));
            let refused = QueryError::InvalidOrder(OrderError::LimitOutOfRange { max: MAX_FIND_ROWS });
            assert_eq!(read.as_ref().err(), Some(&refused), "{limit}: {:?}", read.as_ref().map(|read| ids(&read.rows)));
            assert_eq!(refused.code(), "invalid_order");
        }
    }
    let read = db.find_records_within(&Authority::Full, &notes(), None, &[], 1, bound(u64::MAX)).unwrap();
    assert_eq!(ids(&read.rows), sorted(&["w1"]));
    let read = db.find_records_within(&Authority::Full, &notes(), None, &[], MAX_FIND_ROWS, bound(u64::MAX)).unwrap();
    assert_eq!(ids(&read.rows), sorted(&["w1", "w2", "w3"]));
}
