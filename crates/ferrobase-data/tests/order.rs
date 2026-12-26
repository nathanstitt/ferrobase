//! Ordered windows in the data layer (spec section 6): order terms, the range of a window's end
//! value (`window_range`), the checks of an order (`check_order`), the ordered query
//! (`Database::query_ordered`) and the one snapshot limit of every collection (`MAX_SNAPSHOT_ROWS`).
use std::{cmp::Ordering, path::Path};

use ferrobase_data::{
    CollectionName, Database, Direction, Expr, ExprError, Extent, MAX_LIMIT, MAX_ORDER_TERMS, MAX_SNAPSHOT_ROWS, Nulls, Op, Options,
    OrderError, OrderTerm, OrderedSnapshot, PackageName, QueryError, Row, Scalar, Schema, User, Value, Window, WindowEnd, compare_rows,
    effective_filter, test_id, window_range,
};
use serde_json::json;

/// Server code may leave `nulls` out of an order term (it sorts null first); the wire form of a term, which the `sub` frame
/// parses, still requires it. A bad term is still `invalid`.
#[test]
fn server_code_defaults_nulls_to_first_and_the_wire_form_requires_it() {
    let terms = ferrobase_data::server_code_order(
        &json!([{"field": "title", "direction": "desc"}, {"field": "id", "direction": "asc", "nulls": "last"}]),
    )
    .unwrap();
    assert_eq!(terms.iter().map(|term| term.nulls).collect::<Vec<_>>(), [Nulls::First, Nulls::Last]);
    assert!(serde_json::from_value::<OrderTerm>(json!({"field": "title", "direction": "asc"})).is_err(), "the wire form needs nulls");
    assert!(ferrobase_data::server_code_order(&json!([{"field": "title"}])).is_err(), "direction stays required");
    assert!(ferrobase_data::server_code_order(&json!([{"field": "title", "direction": "asc", "nulls": "middle"}])).is_err());
}

use crate::support;

/// `items`: one field of each orderable kind, a json field, `secret` (readable by the row's owner: a
/// rule that reads the row; required, so it is null only where it is hidden) and `grade` (readable by
/// an admin only: hidden from a member in every row). `notes` is dependent: a member of its project
/// reads it.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "parents": {
            "fields": {},
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "items": {
            "fields": {
                "title": { "type": "text", "required": false },
                "rank": { "type": "int", "required": false },
                "score": { "type": "real", "required": false },
                "done": { "type": "bool", "required": false },
                "due": { "type": "date", "required": false },
                "state": { "type": "enum", "values": ["a", "b", "c"], "required": false },
                "parent": { "type": "relation", "target": "parents", "onDelete": "restrict", "required": false },
                "data": { "type": "json", "required": false },
                "owner": { "type": "text", "required": true },
                "secret": { "type": "int", "required": true, "read": { "owner": { "_eq": { "_user": "id" } } } },
                "grade": { "type": "int", "required": false, "read": { "_user": { "role": { "_eq": "admin" } } } }
            },
            "indexes": [{ "fields": ["title"], "unique": false }],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "members": {
            "fields": { "project": { "type": "text", "required": true }, "user": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": {}, "delete": {} }
        },
        "notes": {
            "fields": { "project": { "type": "text", "required": true }, "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "project": { "_field": "project" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{short}")).unwrap()
}

fn items() -> CollectionName {
    name("items")
}

fn user(id: &str, role: &str) -> User {
    ferrobase_data::test_user(id, role)
}

fn alice() -> User {
    user(&test_id("alice"), "member")
}

fn bob() -> User {
    user(&test_id("bob"), "member")
}

fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn row(pairs: &[(&str, Value)]) -> Row {
    pairs.iter().map(|(key, value)| (key.to_string(), value.clone())).collect()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn title_or_null(title: Option<&str>) -> Value {
    title.map_or(Value::Null, text)
}

/// An item with a title, a rank, its owner and its secret.
fn item(id: &str, title: Option<&str>, rank: i64, owner: &str, secret: i64) -> Op {
    let row = row(&[
        ("id", text(id)),
        ("title", title_or_null(title)),
        ("rank", Value::Int(rank)),
        ("owner", text(owner)),
        ("secret", Value::Int(secret)),
    ]);
    Op::Insert { collection: items(), row }
}

fn term(field: &str, direction: Direction, nulls: Nulls) -> OrderTerm {
    OrderTerm { field: field.into(), direction, nulls }
}

fn asc_last(field: &str) -> OrderTerm {
    term(field, Direction::Asc, Nulls::Last)
}

fn ids(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match &row["id"] {
            Value::Text(id) => id.clone(),
            other => panic!("an id is text, not {other:?}"),
        })
        .collect()
}

/// The filter of a test, read from its text as the server reads a frame.
fn expr(json: serde_json::Value) -> Expr {
    ferrobase_data::condition_from_str(&json.to_string()).unwrap()
}

fn ordered(db: &Database, who: &User, order: &[OrderTerm], extent: &Extent) -> OrderedSnapshot {
    db.query_ordered(who, &items(), None, order, extent).unwrap()
}

// ---- Constants and the JSON form ----

#[test]
fn the_constants_have_the_values_of_the_spec() {
    assert_eq!((MAX_ORDER_TERMS, MAX_LIMIT, MAX_SNAPSHOT_ROWS), (3, 1_000, 10_000));
}

#[test]
fn an_order_term_reads_its_json_form_and_refuses_an_unknown_key() {
    let parsed: OrderTerm = serde_json::from_value(json!({ "field": "title", "direction": "desc", "nulls": "first" })).unwrap();
    assert_eq!(parsed, term("title", Direction::Desc, Nulls::First));
    assert_eq!(serde_json::to_value(&parsed).unwrap(), json!({ "field": "title", "direction": "desc", "nulls": "first" }));
    assert!(serde_json::from_value::<OrderTerm>(json!({ "field": "title", "direction": "asc", "nulls": "last", "x": 1 })).is_err());
    assert!(serde_json::from_value::<OrderTerm>(json!({ "field": "title", "direction": "ASC", "nulls": "last" })).is_err());
    assert!(serde_json::from_value::<OrderTerm>(json!({ "field": "title", "direction": "asc" })).is_err());
}

// ---- window_range: the table of spec section 6 ----

/// The rows with f = null, below (1), equal (2) and above (3) the end value 2.
fn range_rows() -> [Row; 4] {
    [Value::Null, Value::Int(1), Value::Int(2), Value::Int(3)].map(|value| row(&[("f", value)]))
}

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.into()))
}

fn literal(value: Scalar) -> Box<Expr> {
    Box::new(Expr::Value(value))
}

#[test]
fn window_range_is_the_table_of_the_spec_and_selects_the_rows_at_or_before_the_end() {
    let v = || Scalar::Int(2);
    let is_null = || Expr::IsNull(field("f"));
    let cells: [(Direction, Nulls, Scalar, Expr, [bool; 4]); 8] = [
        (Direction::Asc, Nulls::First, v(), Expr::Or(vec![is_null(), Expr::Lte(field("f"), literal(v()))]), [true, true, true, false]),
        (Direction::Asc, Nulls::First, Scalar::Null, is_null(), [true, false, false, false]),
        (Direction::Asc, Nulls::Last, v(), Expr::Lte(field("f"), literal(v())), [false, true, true, false]),
        (Direction::Asc, Nulls::Last, Scalar::Null, Expr::And(vec![]), [true, true, true, true]),
        (Direction::Desc, Nulls::First, v(), Expr::Or(vec![is_null(), Expr::Gte(field("f"), literal(v()))]), [true, false, true, true]),
        (Direction::Desc, Nulls::First, Scalar::Null, is_null(), [true, false, false, false]),
        (Direction::Desc, Nulls::Last, v(), Expr::Gte(field("f"), literal(v())), [false, false, true, true]),
        (Direction::Desc, Nulls::Last, Scalar::Null, Expr::And(vec![]), [true, true, true, true]),
    ];
    for (direction, nulls, end, shape, expected) in cells {
        let range = window_range(&term("f", direction, nulls), &end);
        assert_eq!(range, shape, "{direction:?} {nulls:?} {end:?}");
        let got = range_rows().map(|row| range.eval(&row, &alice()));
        assert_eq!(got, expected, "{direction:?} {nulls:?} {end:?}: rows null, below, equal, above");
    }
}

#[test]
fn effective_filter_adds_the_range_of_the_first_term_to_the_filter() {
    let order = [asc_last("f"), term("g", Direction::Desc, Nulls::First)];
    let filter = expr(json!({ "g": { "_eq": 1 } }));
    let end = WindowEnd::Until(Scalar::Int(2));
    assert_eq!(effective_filter(None, &order, &WindowEnd::Open), None);
    assert_eq!(effective_filter(Some(&filter), &order, &WindowEnd::Open), Some(filter.clone()));
    assert_eq!(effective_filter(None, &order, &end), Some(window_range(&order[0], &Scalar::Int(2))));
    assert_eq!(
        effective_filter(Some(&filter), &order, &end),
        Some(Expr::And(vec![filter.clone(), window_range(&order[0], &Scalar::Int(2))]))
    );
    assert_eq!(effective_filter(Some(&filter), &[], &end), Some(filter), "no term: no range");
}

// ---- check_order ----

#[test]
fn check_order_refuses_each_problem_with_its_error() {
    let schema = schema();
    let items = &schema.collections[&items()];
    let (member, admin) = (alice(), user(&test_id("root"), "admin"));
    let all = Extent::All;
    assert_eq!(items.check_order(&[], &all, &member), Err(OrderError::NoTerms));
    let four = vec![asc_last("title"), asc_last("rank"), asc_last("score"), asc_last("id")];
    assert_eq!(items.check_order(&four, &all, &member), Err(OrderError::TooManyTerms { limit: 3 }));
    assert_eq!(items.check_order(&four[..3], &all, &member), Ok(()));
    assert_eq!(items.check_order(&[asc_last("nope")], &all, &member), Err(OrderError::UnknownField { field: "nope".into() }));
    assert_eq!(items.check_order(&[asc_last("data")], &all, &member), Err(OrderError::NotOrderable { field: "data".into() }));
    assert_eq!(
        items.check_order(&[asc_last("rank"), asc_last("grade")], &all, &member),
        Err(OrderError::HiddenField { field: "grade".into() })
    );
    assert_eq!(items.check_order(&[asc_last("grade")], &all, &admin), Ok(()), "an admin can read grade");
    assert_eq!(items.check_order(&[asc_last("secret")], &all, &member), Ok(()), "hidden in some rows only");
    for limit in [0, MAX_LIMIT + 1] {
        assert_eq!(items.check_order(&[asc_last("title")], &Extent::Limit(limit), &member), Err(OrderError::Limit { limit, max: 1_000 }));
    }
    for limit in [1, MAX_LIMIT] {
        assert_eq!(items.check_order(&[asc_last("title")], &Extent::Limit(limit), &member), Ok(()));
    }
    let until = |field: &str, value: Scalar| items.check_order(&[asc_last(field)], &Extent::Until(value), &member);
    assert_eq!(until("rank", Scalar::Text("1".into())), Err(OrderError::UntilKind { field: "rank".into() }));
    assert_eq!(until("title", Scalar::Int(1)), Err(OrderError::UntilKind { field: "title".into() }));
    assert_eq!(until("done", Scalar::Int(1)), Err(OrderError::UntilKind { field: "done".into() }));
    assert_eq!(until("rank", Scalar::Real(1.5)), Err(OrderError::UntilKind { field: "rank".into() }));
    assert_eq!(until("owner", Scalar::Null), Err(OrderError::UntilKind { field: "owner".into() }), "owner cannot hold null");
    assert_eq!(until("id", Scalar::Null), Err(OrderError::UntilKind { field: "id".into() }));
    assert_eq!(until("rank", Scalar::Null), Ok(()), "a field that can hold null");
    assert_eq!(until("secret", Scalar::Null), Ok(()), "a required field with a read rule reads as null where it is hidden");
    // Each orderable kind with a value of its kind.
    for (field, value) in [
        ("id", Scalar::Text(test_id("i1"))),
        ("title", Scalar::Text("x".into())),
        ("rank", Scalar::Int(-3)),
        ("score", Scalar::Real(0.5)),
        ("score", Scalar::Int(2)),
        ("done", Scalar::Bool(true)),
        ("due", Scalar::Int(0)),
        ("state", Scalar::Text("b".into())),
        ("parent", Scalar::Text(test_id("p1"))),
    ] {
        assert_eq!(until(field, value.clone()), Ok(()), "{field} {value:?}");
    }
}

#[test]
fn an_invalid_order_is_the_query_error_invalid_order() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let error = db.query_ordered(&alice(), &items(), None, &[asc_last("data")], &Extent::All).unwrap_err();
    assert_eq!(error, QueryError::InvalidOrder(OrderError::NotOrderable { field: "data".into() }));
    assert_eq!(error.code(), "invalid_order");
    assert!(error.to_string().contains("data"), "{error}");
    let error = db.query_ordered(&alice(), &items(), None, &[asc_last("title")], &Extent::Limit(1_001)).unwrap_err();
    assert_eq!(error.code(), "invalid_order");
}

// ---- query_ordered on fixed rows ----

/// i1 "a", i2 "b", i3 "c", i4 "c", i5 "d", i6 null. Ranks: i1 1, i2 2, i3 5, i4 3, i5 4, i6 0.
fn sample(db: &Database) {
    db.write(
        &alice(),
        vec![
            item(&test_id("i4"), Some("c"), 3, &test_id("bob"), 40),
            item(&test_id("i1"), Some("a"), 1, &test_id("alice"), 10),
            item(&test_id("i6"), None, 0, &test_id("bob"), 60),
            item(&test_id("i3"), Some("c"), 5, &test_id("alice"), 30),
            item(&test_id("i5"), Some("d"), 4, &test_id("alice"), 50),
            item(&test_id("i2"), Some("b"), 2, &test_id("bob"), 20),
        ],
    )
    .unwrap();
}

#[test]
fn a_limit_with_a_tie_at_its_end_returns_the_whole_tie_and_the_end_value() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let window = ordered(&db, &alice(), &[asc_last("title")], &Extent::Limit(3));
    assert_eq!(ids(&window.rows), [test_id("i1"), test_id("i2"), test_id("i3"), test_id("i4")], "the tie of the 3rd row's value, by id");
    assert_eq!(window.end, WindowEnd::Until(Scalar::Text("c".into())));
    assert_eq!(window.seq, 1);
    // Until(v) gives the same window as the limit that made v.
    let again = ordered(&db, &alice(), &[asc_last("title")], &Extent::Until(Scalar::Text("c".into())));
    assert_eq!(again, window);
    // A second term orders inside the tie.
    let by_rank = ordered(&db, &alice(), &[asc_last("title"), term("rank", Direction::Desc, Nulls::Last)], &Extent::Limit(3));
    assert_eq!(ids(&by_rank.rows), [test_id("i1"), test_id("i2"), test_id("i3"), test_id("i4")], "i3 has rank 5, i4 rank 3");
    let by_rank = ordered(&db, &alice(), &[asc_last("title"), asc_last("rank")], &Extent::Limit(3));
    assert_eq!(ids(&by_rank.rows), [test_id("i1"), test_id("i2"), test_id("i4"), test_id("i3")]);
}

#[test]
fn fewer_rows_than_the_limit_give_an_open_window_and_all_gives_every_row_in_order() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let window = ordered(&db, &alice(), &[asc_last("title")], &Extent::Limit(7));
    assert_eq!(ids(&window.rows), [test_id("i1"), test_id("i2"), test_id("i3"), test_id("i4"), test_id("i5"), test_id("i6")]);
    assert_eq!(window.end, WindowEnd::Open);
    let all = ordered(&db, &alice(), &[asc_last("title")], &Extent::All);
    assert_eq!(all, window);
    // The 6th row is the last: a limit of 6 has an end, the null of i6, and holds every row.
    let six = ordered(&db, &alice(), &[asc_last("title")], &Extent::Limit(6));
    assert_eq!((ids(&six.rows).len(), six.end), (6, WindowEnd::Until(Scalar::Null)));
    // The rows are the rows of `query`, in another order.
    let mut plain = db.query(&alice(), &items(), None).unwrap().rows;
    let mut rows = all.rows.clone();
    rows.sort_by_key(|row| ids(std::slice::from_ref(row)));
    plain.sort_by_key(|row| ids(std::slice::from_ref(row)));
    assert_eq!(rows, plain);
}

#[test]
fn descending_and_nulls_first_and_last_order_the_window() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let cases = [
        (term("title", Direction::Asc, Nulls::First), 2, vec![test_id("i6"), test_id("i1")], WindowEnd::Until(Scalar::Text("a".into()))),
        (term("title", Direction::Asc, Nulls::First), 1, vec![test_id("i6")], WindowEnd::Until(Scalar::Null)),
        (term("title", Direction::Desc, Nulls::First), 2, vec![test_id("i6"), test_id("i5")], WindowEnd::Until(Scalar::Text("d".into()))),
        (
            term("title", Direction::Desc, Nulls::Last),
            2,
            vec![test_id("i5"), test_id("i3"), test_id("i4")],
            WindowEnd::Until(Scalar::Text("c".into())),
        ),
        (
            term("title", Direction::Desc, Nulls::Last),
            6,
            vec![test_id("i5"), test_id("i3"), test_id("i4"), test_id("i2"), test_id("i1"), test_id("i6")],
            WindowEnd::Until(Scalar::Null),
        ),
        (term("rank", Direction::Desc, Nulls::Last), 2, vec![test_id("i3"), test_id("i5")], WindowEnd::Until(Scalar::Int(4))),
    ];
    for (order, limit, expected, end) in cases {
        let window = ordered(&db, &alice(), std::slice::from_ref(&order), &Extent::Limit(limit));
        assert_eq!(ids(&window.rows), expected, "{order:?} limit {limit}");
        assert_eq!(window.end, end, "{order:?} limit {limit}");
        let again = ordered(&db, &alice(), std::slice::from_ref(&order), &Extent::Until(scalar_of(&end)));
        assert_eq!(again.rows, window.rows, "{order:?}: until gives the window of the limit");
    }
}

/// Spec 7.4, proof 7: 9 rows, 3 with a null title. For each order, each window is a prefix of the
/// full order with its whole tie at the end, and the window of a null end holds exactly the null rows.
#[test]
fn windows_over_a_sort_field_with_nulls_are_prefixes_of_the_order() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let titles = [None, None, None, Some("a"), Some("a"), Some("b"), Some("c"), Some("c"), Some("d")];
    let ops =
        titles.iter().enumerate().map(|(index, title)| item(&test_id(&format!("w{index}")), *title, 0, &test_id("alice"), 0)).collect();
    db.write(&alice(), ops).unwrap();
    let null_ids = [test_id("w0"), test_id("w1"), test_id("w2")];
    let title_of = |row: &Row| row.get("title").cloned().unwrap_or(Value::Null);
    for direction in [Direction::Asc, Direction::Desc] {
        for nulls in [Nulls::First, Nulls::Last] {
            let order = [term("title", direction, nulls)];
            let all = ordered(&db, &alice(), &order, &Extent::All);
            assert_eq!(all.rows.len(), 9, "{order:?}: the full order holds the 9 rows");
            let assert_prefix = |window: &OrderedSnapshot, what: &str| {
                let length = window.rows.len();
                assert!(length > 0 && length <= all.rows.len(), "{order:?} {what}: {length} rows");
                assert_eq!(window.rows, all.rows[..length], "{order:?} {what}: a prefix of the full order");
                if let Some(next) = all.rows.get(length) {
                    let last = &window.rows[length - 1];
                    assert_ne!(title_of(next), title_of(last), "{order:?} {what}: the whole tie of the end value");
                }
            };
            let first = ordered(&db, &alice(), &order, &Extent::Limit(2));
            assert_prefix(&first, "limit 2");
            let again = ordered(&db, &alice(), &order, &Extent::Until(scalar_of(&first.end)));
            assert_prefix(&again, "until the end of limit 2");
            assert_eq!(again.rows, first.rows, "{order:?}: until gives the window of the limit");
            if nulls == Nulls::First {
                assert_eq!(first.end, WindowEnd::Until(Scalar::Null), "{order:?}: the end of limit 2 is null");
                let mut got = ids(&first.rows);
                got.sort();
                assert_eq!(got, null_ids, "{order:?}: a null end holds exactly the null rows");
            }
            for limit in [4, 6, 8] {
                assert_prefix(&ordered(&db, &alice(), &order, &Extent::Limit(limit)), &format!("limit {limit}"));
            }
            let last = ordered(&db, &alice(), &order, &Extent::Limit(10));
            assert_eq!(last.rows, all.rows, "{order:?}: limit 10 holds the 9 rows");
        }
    }
}

fn scalar_of(end: &WindowEnd) -> Scalar {
    match end {
        WindowEnd::Until(value) => value.clone(),
        WindowEnd::Open => panic!("an open window"),
    }
}

#[test]
fn a_filter_and_an_order_work_together() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let filter = expr(json!({ "owner": { "_neq": test_id("bob") } }));
    let window = db.query_ordered(&alice(), &items(), Some(&filter), &[asc_last("title")], &Extent::Limit(2)).unwrap();
    assert_eq!(ids(&window.rows), [test_id("i1"), test_id("i3")]);
    assert_eq!(window.end, WindowEnd::Until(Scalar::Text("c".into())));
    let bad = expr(json!({ "nope": { "_eq": 1 } }));
    let error = db.query_ordered(&alice(), &items(), Some(&bad), &[asc_last("title")], &Extent::All).unwrap_err();
    assert_eq!(error.code(), "invalid_expression");
}

// ---- Hidden fields ----

#[test]
fn a_hidden_field_sorts_as_null_for_the_user_who_cannot_read_it() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let order = [asc_last("secret")];
    // alice reads the secrets of i1 (10), i3 (30), i5 (50); bob's rows sort as null, after them, by id.
    let window = ordered(&db, &alice(), &order, &Extent::All);
    assert_eq!(ids(&window.rows), [test_id("i1"), test_id("i3"), test_id("i5"), test_id("i2"), test_id("i4"), test_id("i6")]);
    assert!(!window.rows[3].contains_key("secret"), "the row is projected");
    let window = ordered(&db, &bob(), &order, &Extent::All);
    assert_eq!(ids(&window.rows), [test_id("i2"), test_id("i4"), test_id("i6"), test_id("i1"), test_id("i3"), test_id("i5")]);
    // An end value in the hidden part is null, never the hidden value.
    let window = ordered(&db, &bob(), &order, &Extent::Limit(4));
    assert_eq!(window.end, WindowEnd::Until(Scalar::Null));
    assert_eq!(ids(&window.rows), [test_id("i2"), test_id("i4"), test_id("i6"), test_id("i1"), test_id("i3"), test_id("i5")]);
    // The range of a hidden field reads the masked value too.
    let window = ordered(&db, &bob(), &order, &Extent::Until(Scalar::Int(45)));
    assert_eq!(ids(&window.rows), [test_id("i2"), test_id("i4")], "i1, i3, i5 are null for bob, after every value");
    let window = ordered(&db, &bob(), &[term("secret", Direction::Asc, Nulls::First)], &Extent::Limit(1));
    assert_eq!((ids(&window.rows), window.end), (vec![test_id("i1"), test_id("i3"), test_id("i5")], WindowEnd::Until(Scalar::Null)));
}

#[test]
fn the_order_of_a_user_does_not_depend_on_the_values_hidden_from_that_user() {
    let first = ferrobase_testlog::private_tempdir();
    let second = ferrobase_testlog::private_tempdir();
    let (db, other) = (open(first.path()), open(second.path()));
    sample(&db);
    // The same rows, with other secrets in bob's rows (hidden from alice), in reverse order.
    other
        .write(
            &alice(),
            vec![
                item(&test_id("i4"), Some("c"), 3, &test_id("bob"), 1),
                item(&test_id("i1"), Some("a"), 1, &test_id("alice"), 10),
                item(&test_id("i6"), None, 0, &test_id("bob"), 99),
                item(&test_id("i3"), Some("c"), 5, &test_id("alice"), 30),
                item(&test_id("i5"), Some("d"), 4, &test_id("alice"), 50),
                item(&test_id("i2"), Some("b"), 2, &test_id("bob"), 70),
            ],
        )
        .unwrap();
    for order in [[asc_last("secret")], [term("secret", Direction::Desc, Nulls::First)]] {
        for extent in [Extent::All, Extent::Limit(2), Extent::Limit(4), Extent::Until(Scalar::Null)] {
            assert_eq!(ordered(&db, &alice(), &order, &extent), ordered(&other, &alice(), &order, &extent), "{order:?} {extent:?}");
        }
    }
}

#[test]
fn a_field_hidden_in_every_row_cannot_order_and_an_admin_orders_by_it() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    let error = db.query_ordered(&alice(), &items(), None, &[asc_last("grade")], &Extent::All).unwrap_err();
    assert_eq!(error, QueryError::InvalidOrder(OrderError::HiddenField { field: "grade".into() }));
    assert!(db.query_ordered(&user(&test_id("root"), "admin"), &items(), None, &[asc_last("grade")], &Extent::All).is_ok());
}

// ---- A dependent collection ----

#[test]
fn a_dependent_collection_gives_the_rows_that_its_rule_allows_in_order() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let member = |id: &str, project: &str, who: &str| Op::Insert {
        collection: name("members"),
        row: row(&[("id", text(id)), ("project", text(project)), ("user", text(who))]),
    };
    let note = |id: &str, project: &str, title: &str| Op::Insert {
        collection: name("notes"),
        row: row(&[("id", text(id)), ("project", text(project)), ("title", text(title))]),
    };
    db.write(
        &alice(),
        vec![
            member(&test_id("m1"), &test_id("p1"), &test_id("alice")),
            note(&test_id("n1"), &test_id("p1"), "d"),
            note(&test_id("n2"), &test_id("p2"), "a"),
            note(&test_id("n3"), &test_id("p1"), "b"),
            note(&test_id("n4"), &test_id("p1"), "b"),
            note(&test_id("n5"), &test_id("p2"), "c"),
            note(&test_id("n6"), &test_id("p1"), "e"),
        ],
    )
    .unwrap();
    let window = db.query_ordered(&alice(), &name("notes"), None, &[asc_last("title")], &Extent::Limit(1)).unwrap();
    assert_eq!(ids(&window.rows), [test_id("n3"), test_id("n4")]);
    assert_eq!(window.end, WindowEnd::Until(Scalar::Text("b".into())));
    let window =
        db.query_ordered(&alice(), &name("notes"), None, &[term("title", Direction::Desc, Nulls::Last)], &Extent::Limit(2)).unwrap();
    assert_eq!(ids(&window.rows), [test_id("n6"), test_id("n1")]);
    let window = db.query_ordered(&bob(), &name("notes"), None, &[asc_last("title")], &Extent::All).unwrap();
    assert_eq!((window.rows.len(), window.end), (0, WindowEnd::Open));
}

// ---- The snapshot limit ----

/// `count` items with the title `title`, written in one batch.
fn many(db: &Database, count: usize, title: &str) {
    let ops = (0..count).map(|i| item(&test_id(&format!("m{i:05}")), Some(title), 0, &test_id("alice"), 0)).collect();
    db.write(&alice(), ops).unwrap();
}

#[test]
fn every_snapshot_holds_at_most_ten_thousand_rows() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    many(&db, MAX_SNAPSHOT_ROWS, "t");
    assert_eq!(db.query(&alice(), &items(), None).unwrap().rows.len(), MAX_SNAPSHOT_ROWS);
    assert_eq!(ordered(&db, &alice(), &[asc_last("id")], &Extent::All).rows.len(), MAX_SNAPSHOT_ROWS);
    db.write(&alice(), vec![item(&test_id("x"), Some("u"), 0, &test_id("alice"), 0)]).unwrap();
    let too_many = QueryError::TooManyRows { limit: 10_000 };
    assert_eq!(db.query(&alice(), &items(), None).unwrap_err(), too_many, "a plain collection has the limit too");
    assert_eq!(db.query(&alice(), &items(), None).unwrap_err().code(), "too_many_rows");
    assert_eq!(db.query_ordered(&alice(), &items(), None, &[asc_last("id")], &Extent::All).unwrap_err(), too_many);
    // A limited window reads what it needs.
    let window = ordered(&db, &alice(), &[term("title", Direction::Desc, Nulls::Last)], &Extent::Limit(1));
    assert_eq!((ids(&window.rows), window.end), (vec![test_id("x")], WindowEnd::Until(Scalar::Text("u".into()))));
    // A tie of exactly the limit passes; a tie at the end that passes the limit is refused.
    assert_eq!(ordered(&db, &alice(), &[asc_last("title")], &Extent::Limit(1)).rows.len(), MAX_SNAPSHOT_ROWS);
    db.write(&alice(), vec![item(&test_id("m10000"), Some("t"), 0, &test_id("alice"), 0)]).unwrap();
    let error = db.query_ordered(&alice(), &items(), None, &[asc_last("title")], &Extent::Limit(1)).unwrap_err();
    assert_eq!(error, too_many);
    // query_ids has no limit: its ids bound it.
    let all: Vec<ferrobase_data::RowId> =
        (0..=MAX_SNAPSHOT_ROWS).map(|i| test_id(&format!("m{i:05}")).into()).chain([test_id("x").into()]).collect();
    assert_eq!(db.query_ids(&alice(), &items(), None, &all).unwrap().rows.len(), MAX_SNAPSHOT_ROWS + 2);
}

// ---- Sizes ----

#[test]
fn a_filter_that_the_range_would_take_past_the_node_limit_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    // 1 + 85 * 3 = 256 nodes: the largest filter. The range adds up to 8 nodes.
    let one = || json!({ "rank": { "_neq": 99 } });
    let filter = |count: usize| expr(json!({ "_and": (0..count).map(|_| one()).collect::<Vec<_>>() }));
    assert_eq!(db.query(&alice(), &items(), Some(&filter(85))).unwrap().rows.len(), 6);
    let error = db.query_ordered(&alice(), &items(), Some(&filter(85)), &[asc_last("title")], &Extent::Limit(2)).unwrap_err();
    assert_eq!(error, QueryError::InvalidExpression(ExprError::TooLarge));
    let window = db.query_ordered(&alice(), &items(), Some(&filter(82)), &[asc_last("title")], &Extent::Limit(2)).unwrap();
    assert_eq!(ids(&window.rows), [test_id("i1"), test_id("i2")]);
    // An open extent adds no range: a filter at the node limit passes, as in `query`.
    let all = db.query_ordered(&alice(), &items(), Some(&filter(85)), &[asc_last("title")], &Extent::All).unwrap();
    assert_eq!(all.rows.len(), 6);
    let error = db.query_ordered(&alice(), &items(), Some(&filter(85)), &[asc_last("title")], &Extent::Until(Scalar::Text("b".into())));
    assert_eq!(error.unwrap_err(), QueryError::InvalidExpression(ExprError::TooLarge));
    // A live window: the range of an end value counts, an open window has none.
    let until = Window { order: vec![asc_last("title")], end: WindowEnd::Until(Scalar::Text("b".into())) };
    assert_eq!(
        db.query_window(&alice(), &items(), Some(&filter(85)), &until).unwrap_err(),
        QueryError::InvalidExpression(ExprError::TooLarge)
    );
    let open = Window { order: vec![asc_last("title")], end: WindowEnd::Open };
    assert_eq!(db.query_window(&alice(), &items(), Some(&filter(85)), &open).unwrap().rows.len(), 6);
}

// ---- The comparator against literal orders ----

/// `compare_rows` and the SQL of `query_ordered` against orders written out by hand, not against each
/// other: text by UTF-8 bytes (`"" < "B" < "a" < "b" < "e\u{301}" < "z" < "é"`), enum and relation
/// values as text, numbers, booleans and dates, each with null first and last.
#[test]
fn the_comparator_and_the_sql_give_the_literal_orders() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let parent = |id: &str| Op::Insert { collection: name("parents"), row: row(&[("id", text(id))]) };
    db.write(&alice(), vec![parent(&test_id("P")), parent(&test_id("p")), parent(&test_id("p1")), parent(&test_id("q"))]).unwrap();
    let texts = ["", "B", "a", "b", "e\u{301}", "z", "\u{e9}"];
    // Each case: the field, and its values in their literal ascending order (null comes in by the term).
    let cases: Vec<(&str, Vec<Value>)> = vec![
        ("title", texts.iter().map(|t| text(t)).collect()),
        ("state", ["a", "b", "c"].map(text).to_vec()),
        ("parent", ["P", "p", "p1", "q"].map(|name| text(&test_id(name))).to_vec()),
        ("rank", [-5, 0, 3, 40].map(Value::Int).to_vec()),
        ("score", [-1e300, -0.5, 0.25, 1e300].map(Value::Real).to_vec()),
        ("done", vec![Value::Bool(false), Value::Bool(true)]),
        ("due", [-86_400_000, 0, 1_700_000_000_000].map(Value::Int).to_vec()),
    ];
    for (field, values) in cases {
        // Ids in reverse of the value order, so that the id tie-break cannot give the right answer.
        let id = |index: usize| test_id(&format!("{field}{:02}", 50 - index));
        let null = test_id(&format!("{field}99"));
        let item_row = |id: &str, value: Value| {
            row(&[("id", text(id)), (field, value), ("owner", text(&test_id("alice"))), ("secret", Value::Int(0))])
        };
        let mut rows: Vec<Row> = values.iter().enumerate().map(|(index, value)| item_row(&id(index), value.clone())).collect();
        rows.push(item_row(&null, Value::Null));
        let ascending: Vec<String> = (0..values.len()).map(id).collect();
        db.write(&alice(), rows.iter().map(|row| Op::Insert { collection: items(), row: row.clone() }).collect()).unwrap();
        let only = expr(json!({ "id": { "_in": rows.iter().map(|row| json!(row["id"])).collect::<Vec<_>>() } }));
        for (direction, nulls) in
            [(Direction::Asc, Nulls::First), (Direction::Asc, Nulls::Last), (Direction::Desc, Nulls::First), (Direction::Desc, Nulls::Last)]
        {
            let mut expected = ascending.clone();
            if direction == Direction::Desc {
                expected.reverse();
            }
            match nulls {
                Nulls::First => expected.insert(0, null.clone()),
                Nulls::Last => expected.push(null.clone()),
            }
            let order = [term(field, direction, nulls)];
            let mut sorted = rows.clone();
            sorted.reverse();
            sorted.sort_by(|a, b| compare_rows(&order, a, b));
            assert_eq!(ids(&sorted), expected, "compare_rows {field} {direction:?} {nulls:?}");
            let window = db.query_ordered(&alice(), &items(), Some(&only), &order, &Extent::All).unwrap();
            assert_eq!(ids(&window.rows), expected, "SQL {field} {direction:?} {nulls:?}");
        }
    }
}

// ---- The in-memory order, and the one known difference from JavaScript ----

#[test]
fn compare_rows_orders_nulls_by_the_term_in_both_directions_and_ties_by_id() {
    let r = |id: &str, f: Value| row(&[("id", text(id)), ("f", f)]);
    let (null, one, two) = (r(&test_id("b"), Value::Null), r(&test_id("c"), Value::Int(1)), r(&test_id("a"), Value::Int(2)));
    let cmp = |order: &OrderTerm, a: &Row, b: &Row| compare_rows(std::slice::from_ref(order), a, b);
    assert_eq!(cmp(&term("f", Direction::Asc, Nulls::First), &null, &one), Ordering::Less);
    assert_eq!(cmp(&term("f", Direction::Desc, Nulls::First), &null, &one), Ordering::Less);
    assert_eq!(cmp(&term("f", Direction::Asc, Nulls::Last), &null, &one), Ordering::Greater);
    assert_eq!(cmp(&term("f", Direction::Desc, Nulls::Last), &null, &one), Ordering::Greater);
    assert_eq!(cmp(&term("f", Direction::Asc, Nulls::Last), &one, &two), Ordering::Less);
    assert_eq!(cmp(&term("f", Direction::Desc, Nulls::Last), &one, &two), Ordering::Greater);
    // A missing field (a projected row's hidden field) is null; a tie goes to the id, ascending.
    let missing = row(&[("id", text(&test_id("a")))]);
    assert_eq!(cmp(&term("f", Direction::Asc, Nulls::First), &missing, &null), Ordering::Less);
    assert_eq!(cmp(&term("f", Direction::Desc, Nulls::First), &missing, &null), Ordering::Less, "the id tie-break is always ascending");
    assert_eq!(compare_rows(&[], &two, &null), Ordering::Less);
    // -0.0 and 0.0 tie; true is after false.
    let (neg, pos) = (r(&test_id("a"), Value::Real(-0.0)), r(&test_id("b"), Value::Real(0.0)));
    assert_eq!(cmp(&term("f", Direction::Desc, Nulls::Last), &pos, &neg), Ordering::Greater, "a tie, then the id");
    assert_eq!(cmp(&asc_last("f"), &r(&test_id("a"), Value::Bool(true)), &r(&test_id("b"), Value::Bool(false))), Ordering::Greater);
}

/// KNOWN AND ACCEPTED (open decision 1 of the spec): the server orders text by UTF-8 bytes (code
/// points); JavaScript's `<` (TanStack DB's `lexical`) by UTF-16 code units. They differ for a
/// character from U+E000 to U+FFFF against one above U+FFFF. This test pins the server's order, in
/// SQL and in memory, so that nobody "fixes" one side alone.
#[test]
fn text_orders_by_code_point_which_differs_from_utf16_above_u_ffff() {
    let (private_use, emoji) = ("\u{FFFD}", "\u{1F600}");
    assert_eq!(private_use.as_bytes().cmp(emoji.as_bytes()), Ordering::Less, "code point order");
    assert_eq!(private_use.encode_utf16().cmp(emoji.encode_utf16()), Ordering::Greater, "JavaScript's order");
    let a = row(&[("id", text(&test_id("1"))), ("title", text(private_use))]);
    let b = row(&[("id", text(&test_id("2"))), ("title", text(emoji))]);
    assert_eq!(compare_rows(&[asc_last("title")], &a, &b), Ordering::Less);
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    db.write(
        &alice(),
        vec![item(&test_id("e"), Some(emoji), 0, &test_id("alice"), 0), item(&test_id("p"), Some(private_use), 0, &test_id("alice"), 0)],
    )
    .unwrap();
    assert_eq!(ids(&ordered(&db, &alice(), &[asc_last("title")], &Extent::All).rows), [test_id("p"), test_id("e")]);
}

// ---- Duplicate terms ----

#[test]
fn check_order_refuses_a_term_that_names_a_field_twice() {
    let schema = schema();
    let items = &schema.collections[&items()];
    let twice = [asc_last("title"), term("title", Direction::Desc, Nulls::First)];
    assert_eq!(items.check_order(&twice, &Extent::All, &alice()), Err(OrderError::DuplicateField { field: "title".into() }));
    let id_twice = [asc_last("rank"), asc_last("id"), asc_last("id")];
    assert_eq!(items.check_order(&id_twice, &Extent::All, &alice()), Err(OrderError::DuplicateField { field: "id".into() }));
}

// ---- The window of the change feed: the range apart from the client filter ----

/// Items with a bool, an enum and a relation value, to put the range on fields whose client filters
/// allow `eq` and `ne` only.
fn kinds(db: &Database) {
    let parent = |id: &str| Op::Insert { collection: name("parents"), row: row(&[("id", text(id))]) };
    db.write(&alice(), vec![parent(&test_id("p1")), parent(&test_id("p2"))]).unwrap();
    let kind = |id: &str, done: Value, state: Value, parent: Value, owner: &str, secret: i64| Op::Insert {
        collection: items(),
        row: row(&[
            ("id", text(id)),
            ("done", done),
            ("state", state),
            ("parent", parent),
            ("owner", text(owner)),
            ("secret", Value::Int(secret)),
        ]),
    };
    db.write(
        &alice(),
        vec![
            kind(&test_id("k1"), Value::Bool(false), text("a"), text(&test_id("p1")), &test_id("alice"), 5),
            kind(&test_id("k2"), Value::Bool(true), text("b"), text(&test_id("p2")), &test_id("bob"), 1),
            kind(&test_id("k3"), Value::Null, text("c"), Value::Null, &test_id("alice"), 9),
            kind(&test_id("k4"), Value::Bool(false), Value::Null, text(&test_id("p2")), &test_id("bob"), 7),
        ],
    )
    .unwrap();
}

fn sorted_ids(rows: &[Row]) -> Vec<String> {
    let mut found = ids(rows);
    found.sort();
    found
}

#[test]
fn a_window_query_puts_a_range_on_a_bool_an_enum_and_a_relation_where_a_client_filter_cannot() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    kinds(&db);
    let filter = expr(json!({ "owner": { "_neq": test_id("nobody") } }));
    let cases = [
        (term("done", Direction::Asc, Nulls::Last), Scalar::Bool(false)),
        (term("done", Direction::Desc, Nulls::First), Scalar::Bool(true)),
        (term("state", Direction::Asc, Nulls::First), Scalar::Text("b".into())),
        (term("parent", Direction::Desc, Nulls::Last), Scalar::Text(test_id("p2"))),
        (term("parent", Direction::Asc, Nulls::First), Scalar::Null),
    ];
    for (first, end) in cases {
        let order = vec![first.clone(), asc_last("rank")];
        let window = Window { order: order.clone(), end: WindowEnd::Until(end.clone()) };
        let expected = db.query_ordered(&alice(), &items(), Some(&filter), &order, &Extent::Until(end.clone())).unwrap();
        assert!(!expected.rows.is_empty() && expected.rows.len() < 4, "the case selects some rows: {first:?} {end:?}");
        let got = db.query_window(&alice(), &items(), Some(&filter), &window).unwrap();
        assert_eq!(sorted_ids(&got.rows), sorted_ids(&expected.rows), "{first:?} {end:?}");
        assert_eq!(got.seq, expected.seq);
        let all: Vec<ferrobase_data::RowId> = ["k1", "k2", "k3", "k4", "k9"].map(|name| test_id(name).into()).to_vec();
        let by_ids = db.query_window_ids(&alice(), &items(), Some(&filter), &window, &all).unwrap();
        assert_eq!(sorted_ids(&by_ids.rows), sorted_ids(&expected.rows), "ids {first:?} {end:?}");
        let some: Vec<ferrobase_data::RowId> = vec![test_id("k1").into(), test_id("k2").into()];
        let by_some = db.query_window_ids(&alice(), &items(), Some(&filter), &window, &some).unwrap();
        let wanted: Vec<String> =
            sorted_ids(&expected.rows).into_iter().filter(|id| *id == test_id("k1") || *id == test_id("k2")).collect();
        assert_eq!(sorted_ids(&by_some.rows), wanted, "some ids {first:?} {end:?}");
        // The same range as a client filter is refused: the operator check holds for the client.
        let as_client = effective_filter(Some(&filter), &order, &WindowEnd::Until(end.clone())).unwrap();
        if !matches!(end, Scalar::Null) {
            assert_eq!(db.query(&alice(), &items(), Some(&as_client)).unwrap_err().code(), "invalid_expression", "{first:?}");
        }
    }
}

#[test]
fn a_window_query_checks_the_client_filter_the_order_and_the_end_value() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    kinds(&db);
    let window = |field: &str, end: WindowEnd| Window { order: vec![asc_last(field)], end };
    let bool_order = expr(json!({ "done": { "_lte": true } }));
    let open = window("done", WindowEnd::Open);
    let error = db.query_window(&alice(), &items(), Some(&bool_order), &open).unwrap_err();
    assert_eq!(error.code(), "invalid_expression", "a client filter keeps its operator check");
    let one: Vec<ferrobase_data::RowId> = vec![test_id("k1").into()];
    assert_eq!(db.query_window_ids(&alice(), &items(), Some(&bool_order), &open, &one).unwrap_err().code(), "invalid_expression");
    for (field, end) in [("done", Scalar::Int(1)), ("rank", Scalar::Text("1".into())), ("owner", Scalar::Null)] {
        let error = db.query_window(&alice(), &items(), None, &window(field, WindowEnd::Until(end.clone()))).unwrap_err();
        assert_eq!(error, QueryError::InvalidOrder(OrderError::UntilKind { field: field.into() }), "{field} {end:?}");
        let error = db.query_window_ids(&alice(), &items(), None, &window(field, WindowEnd::Until(end)), &one).unwrap_err();
        assert_eq!(error.code(), "invalid_order");
    }
    let hidden = db.query_window(&alice(), &items(), None, &window("grade", WindowEnd::Open)).unwrap_err();
    assert_eq!(hidden, QueryError::InvalidOrder(OrderError::HiddenField { field: "grade".into() }));
    let none = Window { order: Vec::new(), end: WindowEnd::Open };
    assert_eq!(db.query_window(&alice(), &items(), None, &none).unwrap_err(), QueryError::InvalidOrder(OrderError::NoTerms));
}

#[test]
fn a_window_query_on_a_hidden_first_term_reads_the_masked_value_for_each_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    sample(&db);
    for who in [alice(), bob()] {
        for (first, end) in [
            (asc_last("secret"), Scalar::Int(45)),
            (asc_last("secret"), Scalar::Null),
            (term("secret", Direction::Asc, Nulls::First), Scalar::Null),
            (term("secret", Direction::Desc, Nulls::First), Scalar::Int(20)),
        ] {
            let order = vec![first];
            let window = Window { order: order.clone(), end: WindowEnd::Until(end.clone()) };
            let expected = db.query_ordered(&who, &items(), None, &order, &Extent::Until(end.clone())).unwrap();
            let got = db.query_window(&who, &items(), None, &window).unwrap();
            assert_eq!(sorted_ids(&got.rows), sorted_ids(&expected.rows), "{} {order:?} {end:?}", who.id);
        }
    }
}

#[test]
fn a_window_query_on_a_dependent_collection_follows_its_rule() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let member = Op::Insert {
        collection: name("members"),
        row: row(&[("id", text(&test_id("m1"))), ("project", text(&test_id("p1"))), ("user", text(&test_id("alice")))]),
    };
    let note = |id: &str, project: &str, title: &str| Op::Insert {
        collection: name("notes"),
        row: row(&[("id", text(id)), ("project", text(project)), ("title", text(title))]),
    };
    db.write(
        &alice(),
        vec![
            member,
            note(&test_id("n1"), &test_id("p1"), "a"),
            note(&test_id("n2"), &test_id("p2"), "a"),
            note(&test_id("n3"), &test_id("p1"), "c"),
            note(&test_id("n4"), &test_id("p1"), "b"),
        ],
    )
    .unwrap();
    let window = Window { order: vec![asc_last("title")], end: WindowEnd::Until(Scalar::Text("b".into())) };
    assert_eq!(sorted_ids(&db.query_window(&alice(), &name("notes"), None, &window).unwrap().rows), [test_id("n1"), test_id("n4")]);
    assert!(db.query_window(&bob(), &name("notes"), None, &window).unwrap().rows.is_empty());
}
