//! A page of an ordered read with a start after a row (`Database::query_page`, plan remote-cli-1, Task 2): pages give
//! each row once in the order, the range of a start is strict, a hidden order field sorts as null, the filter and the
//! rules hold, the limit is 1 to 1000, and a start keeps the kind of each value through JSON.
use std::{cmp::Ordering, collections::BTreeSet, os::unix::fs::PermissionsExt, path::Path};

use ferrobase_data::{
    CollectionName, Database, Direction, Expr, Nulls, Op, Options, OrderError, OrderTerm, PackageName, Page, PageAfter, QueryError, Row,
    RowId, Scalar, Schema, User, Value, page_after_range, test_id,
};
use serde_json::json;

use crate::support;

/// `items`: a row is readable by its owner, and by each user when `shared` is true. `rank` is readable by the row's
/// owner only. `parents` is the target of the relation `parent`.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "parents": {
            "fields": {},
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "items": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "shared": { "type": "bool", "required": true },
                "rank": { "type": "int", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } },
                "label": { "type": "text", "required": false },
                "score": { "type": "real", "required": false },
                "done": { "type": "bool", "required": false },
                "due": { "type": "date", "required": false },
                "kind": { "type": "enum", "values": ["a", "B", "c"], "required": false },
                "parent": { "type": "relation", "target": "parents", "onDelete": "restrict", "required": false }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "owner": { "_eq": { "_user": "id" } } }, { "shared": { "_eq": true } }] },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

fn items() -> CollectionName {
    CollectionName::parse("demo/items").unwrap()
}

fn parents() -> CollectionName {
    CollectionName::parse("demo/parents").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn bob() -> User {
    ferrobase_data::test_user(test_id("bob"), "member")
}

/// A temporary directory with mode 0700.
fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

/// An insert of an item of `owner` with the given other fields (a field that is not given is null).
fn item(name: &str, owner: &User, shared: bool, fields: &[(&str, Value)]) -> Op {
    let mut row: Row = [
        ("id".to_string(), Value::Text(test_id(name))),
        ("owner".to_string(), Value::Text(owner.id.to_string())),
        ("shared".to_string(), Value::Bool(shared)),
    ]
    .into_iter()
    .collect();
    row.extend(fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())));
    Op::Insert { collection: items(), row }
}

fn term(field: &str, direction: Direction, nulls: Nulls) -> OrderTerm {
    OrderTerm { field: field.into(), direction, nulls }
}

/// The filter of a test, read from its text as the server reads a frame.
fn expr(json: serde_json::Value) -> Expr {
    ferrobase_data::condition_from_str(&json.to_string()).unwrap()
}

fn id_of(row: &Row) -> String {
    match &row["id"] {
        Value::Text(id) => id.clone(),
        other => panic!("an id that is not text: {other:?}"),
    }
}

fn ids_of(rows: &[Row]) -> Vec<String> {
    rows.iter().map(id_of).collect()
}

/// The start after `row` for `order`, from the row as the user read it: a field that the row lacks is null.
fn after_of(order: &[OrderTerm], row: &Row) -> PageAfter {
    let values = order.iter().map(|term| row.get(&term.field).map_or(Scalar::Null, |value| Scalar::try_from(value).unwrap())).collect();
    PageAfter { values, id: RowId::from(id_of(row)) }
}

/// Each page of the read, from the start to the page whose `more` is false. The start of each page is built from
/// the last row of the page before.
fn pages(db: &Database, user: &User, filter: Option<&Expr>, order: &[OrderTerm], size: usize) -> Vec<Page> {
    let mut out: Vec<Page> = Vec::new();
    let mut after = None;
    loop {
        let page = db.query_page(user, &items(), filter, order, after.as_ref(), size).unwrap();
        after = page.rows.last().map(|row| after_of(order, row));
        let more = page.more;
        out.push(page);
        if !more {
            return out;
        }
        assert!(out.len() <= 100, "the pages end");
    }
}

fn all_rows(pages: &[Page]) -> Vec<Row> {
    pages.iter().flat_map(|page| page.rows.clone()).collect()
}

/// The order of two values of one field, as the test sees it: numbers by value, text by bytes, false before true.
fn value_order(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Real(x), Value::Real(y)) => x.partial_cmp(y).unwrap(),
        (Value::Text(x), Value::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        other => panic!("values of two kinds: {other:?}"),
    }
}

/// The order of two rows by the terms (null where the term's `nulls` puts it, in both directions), then the id.
fn model_order(order: &[OrderTerm], a: &Row, b: &Row) -> Ordering {
    let value = |row: &Row, field: &str| row.get(field).filter(|value| **value != Value::Null).cloned();
    for term in order {
        let null_side = match term.nulls {
            Nulls::First => Ordering::Less,
            Nulls::Last => Ordering::Greater,
        };
        let found = match (value(a, &term.field), value(b, &term.field)) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => null_side,
            (Some(_), None) => null_side.reverse(),
            (Some(x), Some(y)) => match term.direction {
                Direction::Asc => value_order(&x, &y),
                Direction::Desc => value_order(&x, &y).reverse(),
            },
        };
        if found != Ordering::Equal {
            return found;
        }
    }
    id_of(a).as_bytes().cmp(id_of(b).as_bytes())
}

/// P1 (B2): pages of 4 give each of 25 rows once, in the order of `query_ordered` with no extent; each page but the
/// last has `more`.
#[test]
fn pages_give_each_row_once() {
    let dir = private_tempdir();
    let db = open(dir.path());
    let ops: Vec<Op> = (0..25)
        .map(|i: i64| {
            let rank = match i {
                0..10 => Value::Int(7),
                _ if i % 5 == 0 => Value::Null,
                _ => Value::Int(i),
            };
            item(&format!("r{i}"), &alice(), false, &[("rank", rank)])
        })
        .collect();
    db.write(&alice(), ops).unwrap();
    let every: BTreeSet<String> = (0..25).map(|i| test_id(&format!("r{i}"))).collect();
    for order in [vec![term("rank", Direction::Asc, Nulls::Last)], vec![term("rank", Direction::Desc, Nulls::First)]] {
        let pages = pages(&db, &alice(), None, &order, 4);
        let ids = ids_of(&all_rows(&pages));
        let set: BTreeSet<String> = ids.iter().cloned().collect();
        assert_eq!(set, every, "{order:?}");
        assert_eq!(set.len(), ids.len(), "no id twice: {order:?}");
        let (last, others) = pages.split_last().unwrap();
        assert!(!last.more, "{order:?}");
        assert!(others.iter().all(|page| page.more && page.rows.len() == 4), "{order:?}");
        let whole = db.query_ordered(&alice(), &items(), None, &order, &ferrobase_data::Extent::All).unwrap();
        assert_eq!(ids, ids_of(&whole.rows), "the order of the full read: {order:?}");
    }
}

/// The rows of P2: ties and nulls in each of `label`, `rank`, `score` and `done`.
fn tie_rows() -> Vec<Op> {
    let labels = [Value::Null, Value::Text("a".into()), Value::Text("b".into())];
    let ranks = [Value::Null, Value::Int(1), Value::Int(2)];
    let scores = [Value::Null, Value::Real(1.5), Value::Real(2.0)];
    let dones = [Value::Null, Value::Bool(false), Value::Bool(true)];
    (0..14)
        .map(|i: usize| {
            let fields = [
                ("label", labels[i % 3].clone()),
                ("rank", ranks[(i / 2) % 3].clone()),
                ("score", scores[(i / 3) % 3].clone()),
                ("done", dones[(i / 5) % 3].clone()),
            ];
            item(&format!("t{i}"), &alice(), true, &fields)
        })
        .collect()
}

/// P2: for orders of 1, 2 and 3 terms with nulls first and last, a row matches the range of row `i` exactly when it
/// sorts after row `i`, in `Expr::eval` and in the SQL of `query_page`.
#[test]
fn page_after_range_is_strict() {
    use Direction::{Asc, Desc};
    use Nulls::{First, Last};
    let dir = private_tempdir();
    let db = open(dir.path());
    db.write(&alice(), tie_rows()).unwrap();
    let rows = db.query(&alice(), &items(), None).unwrap().rows;
    assert_eq!(rows.len(), 14);
    let orders = [
        vec![term("label", Asc, First)],
        vec![term("label", Desc, Last)],
        vec![term("rank", Asc, Last)],
        vec![term("score", Desc, First)],
        vec![term("done", Asc, First)],
        vec![term("done", Desc, Last)],
        vec![term("label", Asc, Last), term("rank", Desc, First)],
        vec![term("done", Desc, First), term("score", Asc, Last)],
        vec![term("done", Asc, Last), term("rank", Desc, Last), term("label", Asc, First)],
        vec![term("score", Asc, First), term("label", Desc, First), term("rank", Asc, Last)],
    ];
    for order in &orders {
        for start in &rows {
            let after = after_of(order, start);
            let range = page_after_range(order, &after);
            let mut expected: Vec<Row> = rows.iter().filter(|row| model_order(order, row, start) == Ordering::Greater).cloned().collect();
            for row in &rows {
                let later = model_order(order, row, start) == Ordering::Greater;
                assert_eq!(range.eval(row, &alice()), later, "{order:?} after {after:?}: {row:?}");
            }
            expected.sort_by(|a, b| model_order(order, a, b));
            let page = db.query_page(&alice(), &items(), None, order, Some(&after), 1_000).unwrap();
            assert_eq!(ids_of(&page.rows), ids_of(&expected), "{order:?} after {after:?}");
            assert!(!page.more);
        }
    }
}

/// P3: bob reads alice's shared rows with no `rank`; they sort where null sorts, and the start built from such a row
/// (a null value) gives the next rows with no gap and no row twice.
#[test]
fn a_hidden_order_field_sorts_as_null() {
    let dir = private_tempdir();
    let db = open(dir.path());
    // Unmasked, alice's ranks 0 to 2 would sort before bob's 5 and 6, and 8 and 9 after them.
    let mut alice_ops: Vec<Op> =
        [0, 1, 2, 8, 9].into_iter().map(|rank: i64| item(&format!("a{rank}"), &alice(), true, &[("rank", Value::Int(rank))])).collect();
    alice_ops.push(item("an", &alice(), true, &[]));
    db.write(&alice(), alice_ops).unwrap();
    db.write(&bob(), vec![item("b6", &bob(), false, &[("rank", Value::Int(6))]), item("b5", &bob(), false, &[("rank", Value::Int(5))])])
        .unwrap();
    let mut hidden: Vec<String> = ["a0", "a1", "a2", "a8", "a9", "an"].into_iter().map(test_id).collect();
    hidden.sort();
    let (b5, b6) = (test_id("b5"), test_id("b6"));
    let cases = [
        (term("rank", Direction::Asc, Nulls::Last), [vec![b5.clone(), b6.clone()], hidden.clone()].concat()),
        (term("rank", Direction::Desc, Nulls::First), [hidden.clone(), vec![b6.clone(), b5.clone()]].concat()),
        (term("rank", Direction::Asc, Nulls::First), [hidden.clone(), vec![b5.clone(), b6.clone()]].concat()),
    ];
    for (term, expected) in cases {
        let order = [term];
        let rows = all_rows(&pages(&db, &bob(), None, &order, 3));
        assert_eq!(ids_of(&rows), expected, "{order:?}");
        for row in &rows {
            let owned = row["owner"] == Value::Text(bob().id.to_string());
            assert_eq!(row.contains_key("rank"), owned, "{row:?}");
        }
    }
}

/// P4: across all pages, the filter and the read rule give the rows of `query` (as sets, each row projected).
#[test]
fn the_filter_and_the_rules_hold() {
    let dir = private_tempdir();
    let db = open(dir.path());
    let x = || Value::Text("x".into());
    let y = || Value::Text("y".into());
    db.write(
        &alice(),
        vec![
            item("s1", &alice(), true, &[("label", x()), ("rank", Value::Int(1))]),
            item("s2", &alice(), true, &[("label", y()), ("rank", Value::Int(2))]),
            item("s3", &alice(), true, &[("label", x())]),
            item("p1", &alice(), false, &[("label", x()), ("rank", Value::Int(3))]),
            item("p2", &alice(), false, &[("label", y()), ("rank", Value::Int(0))]),
            item("p3", &alice(), false, &[("rank", Value::Int(4))]),
        ],
    )
    .unwrap();
    db.write(&bob(), vec![item("q1", &bob(), false, &[("label", x()), ("rank", Value::Int(2))]), item("q2", &bob(), false, &[])]).unwrap();
    let order = [term("label", Direction::Asc, Nulls::Last), term("rank", Direction::Desc, Nulls::First)];
    let filters = [
        None,
        Some(expr(json!({ "label": { "_eq": "x" } }))),
        Some(expr(json!({ "rank": { "_gt": 1 } }))),
        Some(expr(json!({ "_or": [{ "rank": { "_is_null": true } }, { "label": { "_eq": "y" } }] }))),
    ];
    for user in [alice(), bob()] {
        for filter in &filters {
            let mut rows = all_rows(&pages(&db, &user, filter.as_ref(), &order, 2));
            rows.sort_by_key(id_of);
            let expected = db.query(&user, &items(), filter.as_ref()).unwrap().rows;
            assert_eq!(rows, expected, "{} {filter:?}", user.id);
        }
    }
    // The rule cuts: bob does not get alice's private rows, and alice does.
    let ids = |user: &User| -> BTreeSet<String> { ids_of(&all_rows(&pages(&db, user, None, &order, 2))).into_iter().collect() };
    assert!(!ids(&bob()).contains(&test_id("p1")));
    assert!(ids(&alice()).contains(&test_id("p1")));
}

/// P5: a `limit` of 0 or 1001 is `invalid_order`; 1 and 1000 pass.
#[test]
fn a_limit_out_of_range_is_refused() {
    let dir = private_tempdir();
    let db = open(dir.path());
    db.write(&alice(), vec![item("l1", &alice(), false, &[]), item("l2", &alice(), false, &[])]).unwrap();
    let order = [term("rank", Direction::Asc, Nulls::Last)];
    for limit in [0, 1_001] {
        let result = db.query_page(&alice(), &items(), None, &order, None, limit);
        assert!(matches!(&result, Err(error) if error.code() == "invalid_order"), "{limit}: {result:?}");
    }
    let one = db.query_page(&alice(), &items(), None, &order, None, 1).unwrap();
    assert_eq!((one.rows.len(), one.more), (1, true));
    let most = db.query_page(&alice(), &items(), None, &order, None, 1_000).unwrap();
    assert_eq!((most.rows.len(), most.more), (2, false));
}

/// A start with not one value for each term, or a value of a kind that the field cannot hold, is `invalid_order`; a
/// start of the right kinds, also null for a field with a read rule, passes.
#[test]
fn a_start_that_does_not_fit_the_order_is_refused() {
    let dir = private_tempdir();
    let db = open(dir.path());
    db.write(&alice(), vec![item("f1", &alice(), false, &[("rank", Value::Int(1))]), item("f2", &alice(), false, &[])]).unwrap();
    let order = [term("rank", Direction::Asc, Nulls::Last)];
    let start = |values: Vec<Scalar>| PageAfter { values, id: RowId::from(test_id("f1")) };
    let two = [term("rank", Direction::Asc, Nulls::Last), term("label", Direction::Asc, Nulls::Last)];
    let rank_kind = || OrderError::AfterKind { field: "rank".into() };
    let cases = [
        (&order[..], vec![], OrderError::AfterCount { terms: 1, values: 0 }),
        (&order[..], vec![Scalar::Text("1".into())], rank_kind()),
        (&order[..], vec![Scalar::Int(1), Scalar::Int(2)], OrderError::AfterCount { terms: 1, values: 2 }),
        (&order[..], vec![Scalar::Real(1.5)], rank_kind()),
        (&two[..], vec![Scalar::Int(1), Scalar::Int(2)], OrderError::AfterKind { field: "label".into() }),
    ];
    for (order, values, expected) in cases {
        let result = db.query_page(&alice(), &items(), None, order, Some(&start(values.clone())), 10);
        assert!(matches!(&result, Err(QueryError::InvalidOrder(error)) if *error == expected), "{values:?}: {result:?}");
        assert!(matches!(&result, Err(error) if error.code() == "invalid_order"), "{values:?}: {result:?}");
    }
    let page = db.query_page(&alice(), &items(), None, &two, Some(&start(vec![Scalar::Int(1), Scalar::Null])), 10).unwrap();
    assert_eq!(ids_of(&page.rows), [test_id("f2")]);
    let page = db.query_page(&alice(), &items(), None, &order, Some(&start(vec![Scalar::Int(1)])), 10).unwrap();
    assert_eq!(ids_of(&page.rows), [test_id("f2")]);
    let page = db.query_page(&alice(), &items(), None, &order, Some(&start(vec![Scalar::Null])), 10).unwrap();
    assert_eq!(ids_of(&page.rows), [test_id("f2")]);
}

/// A filter at the node limit of a tree (256: an `or` of 85 `eq`s, 3 nodes each) passes alone; with the range of a
/// start it passes the limit and is `invalid_expression`.
#[test]
fn a_filter_and_a_start_over_the_node_limit_are_refused() {
    let dir = private_tempdir();
    let db = open(dir.path());
    db.write(&alice(), vec![item("n1", &alice(), false, &[("label", Value::Text("v1".into()))])]).unwrap();
    let options: Vec<serde_json::Value> = (0..85).map(|i| json!({ "label": { "_eq": format!("v{i}") } })).collect();
    let filter = expr(json!({ "_or": options }));
    let order = [term("label", Direction::Asc, Nulls::Last)];
    let page = db.query_page(&alice(), &items(), Some(&filter), &order, None, 10).unwrap();
    assert_eq!(ids_of(&page.rows), [test_id("n1")]);
    let after = after_of(&order, &page.rows[0]);
    let result = db.query_page(&alice(), &items(), Some(&filter), &order, Some(&after), 10);
    assert!(matches!(&result, Err(error) if error.code() == "invalid_expression"), "{result:?}");
    let small = expr(json!({ "label": { "_eq": "v1" } }));
    assert!(db.query_page(&alice(), &items(), Some(&small), &order, Some(&after), 10).unwrap().rows.is_empty());
}

/// The name of a value's kind.
fn kind_of(value: &Scalar) -> &'static str {
    match value {
        Scalar::Null => "null",
        Scalar::Bool(_) => "bool",
        Scalar::Int(_) => "int",
        Scalar::Real(_) => "real",
        Scalar::Text(_) => "text",
    }
}

/// P6 (B3): the start of each orderable kind (int, real, text, bool, date, enum, relation, null) goes through JSON
/// with no change of kind or value, and the start read back gives the same next page.
#[test]
fn scalars_keep_their_kind() {
    let dir = private_tempdir();
    let db = open(dir.path());
    let parent_ops = ["p1", "p2"]
        .into_iter()
        .map(|name| Op::Insert { collection: parents(), row: [("id".to_string(), Value::Text(test_id(name)))].into_iter().collect() });
    db.write(&alice(), parent_ops.collect()).unwrap();
    let text = |value: &str| Value::Text(value.into());
    db.write(
        &alice(),
        vec![
            item(
                "k1",
                &alice(),
                false,
                &[
                    ("rank", Value::Int(-3)),
                    ("score", Value::Real(2.0)),
                    ("label", text("é")),
                    ("done", Value::Bool(true)),
                    ("due", Value::Int(1_700_000_000_000)),
                    ("kind", text("B")),
                    ("parent", Value::Text(test_id("p2"))),
                ],
            ),
            item(
                "k2",
                &alice(),
                false,
                &[
                    ("rank", Value::Int(ferrobase_data::MAX_INT)),
                    ("score", Value::Real(2.5)),
                    ("label", text("a")),
                    ("done", Value::Bool(false)),
                    ("due", Value::Int(0)),
                    ("kind", text("a")),
                    ("parent", Value::Text(test_id("p1"))),
                ],
            ),
            item("k3", &alice(), false, &[("score", Value::Real(-0.25))]),
            item("k4", &alice(), false, &[]),
        ],
    )
    .unwrap();
    let rows = db.query(&alice(), &items(), None).unwrap().rows;
    let every: BTreeSet<String> = ["k1", "k2", "k3", "k4"].into_iter().map(test_id).collect();
    let mut kinds = BTreeSet::new();
    let fields = ["rank", "score", "label", "done", "due", "kind", "parent"];
    let orders = fields.into_iter().flat_map(|field| {
        [term(field, Direction::Asc, Nulls::Last), term(field, Direction::Desc, Nulls::First)].map(|term| (field, [term]))
    });
    for (field, order) in orders {
        let pages = pages(&db, &alice(), None, &order, 1);
        let ids = ids_of(&all_rows(&pages));
        let set: BTreeSet<String> = ids.iter().cloned().collect();
        assert_eq!(set, every, "{order:?}");
        assert_eq!(set.len(), ids.len(), "no id twice: {order:?}");
        let mut expected = rows.clone();
        expected.sort_by(|a, b| model_order(&order, a, b));
        assert_eq!(ids, ids_of(&expected), "the order of the test's sort: {order:?}");
        for page in &pages[..pages.len() - 1] {
            let after = after_of(&order, &page.rows[0]);
            kinds.extend(after.values.iter().map(kind_of));
            let back: PageAfter = serde_json::from_str(&serde_json::to_string(&after).unwrap()).unwrap();
            assert_eq!(back, after, "{field}");
            assert_eq!(back.values.iter().map(kind_of).collect::<Vec<_>>(), after.values.iter().map(kind_of).collect::<Vec<_>>());
            let next = db.query_page(&alice(), &items(), None, &order, Some(&after), 1).unwrap();
            let again = db.query_page(&alice(), &items(), None, &order, Some(&back), 1).unwrap();
            assert_eq!(next, again, "{field}");
        }
    }
    assert_eq!(kinds, ["bool", "int", "null", "real", "text"].into_iter().collect::<BTreeSet<_>>());
}
