//! The order differential (spec section 15): SQLite's ordered window and the in-memory model agree.
//!
//! Random rows of a collection with every orderable kind, nulls, ties, non-ASCII text, extreme numbers
//! and one field with a read rule (`h`, readable by the row's owner); a read rule that hides some rows;
//! random users, filters, order terms (1 to 3, each direction and nulls) and limits. For each user:
//!
//! 1. `query_ordered` with `All` equals the rows that the model lets the user see (the read rule and
//!    the masked filter, evaluated in memory), projected, and sorted with [`compare_rows`].
//! 2. `query_ordered` with `Limit(L)` equals the model's window: the first L rows, and the tie of the
//!    L-th row's first-term value; its end value is that value, or the window is open when fewer than
//!    L rows match. The window is a complete prefix of the sorted rows and holds at least L rows when
//!    L rows match.
//! 3. `query_ordered` with `Until(end)` gives the same window, and the in-memory evaluation of the
//!    effective filter (`filter AND window_range(term, end)`, masked) selects exactly its rows.
//! 4. The order and the end value for a user do not change when the values of `h` that the user
//!    cannot read change.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use ferrobase_data::{
    Collection, CollectionName, Database, Direction, Expr, Extent, MAX_DATE, MAX_INT, MAX_ORDER_TERMS, Nulls, Options, OrderTerm,
    OrderedSnapshot, PackageName, Row, Scalar, Schema, User, Value, WindowEnd, compare_rows, effective_filter, test_id,
};
use proptest::{
    prelude::*,
    test_runner::{Config, TestCaseError, TestRunner},
};

mod support;

const SCHEMA: &str = r#"{
    "formatVersion": 2,
    "collections": {
        "parents": {
            "fields": {},
            "indexes": [],
            "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
        },
        "things": {
            "fields": {
                "t": { "type": "text", "required": false },
                "n": { "type": "int", "required": false },
                "r": { "type": "real", "required": false },
                "b": { "type": "bool", "required": false },
                "d": { "type": "date", "required": false },
                "e": { "type": "enum", "values": ["a", "B", "draft", "é"], "required": false },
                "p": { "type": "relation", "target": "parents", "onDelete": "restrict", "required": false },
                "owner": { "type": "text", "required": true },
                "h": { "type": "int", "required": false, "read": { "eq": [{ "field": "owner" }, { "user": "id" }] } }
            },
            "indexes": [],
            "rules": {
                "read": { "or": [{ "ne": [{ "field": "e" }, { "value": "draft" }] }, { "eq": [{ "field": "owner" }, { "user": "id" }] }] },
                "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] }
            }
        }
    }
}"#;

/// The columns of `things` besides `id`, in the order of the cells of a row of [`Data`].
const COLUMNS: [&str; 9] = ["t", "n", "r", "b", "d", "e", "p", "owner", "h"];

/// The fields that an order term can name.
const ORDERABLE: [&str; 10] = ["t", "n", "r", "b", "d", "e", "p", "owner", "h", "id"];

/// The names of the ids (each id is `test_id` of its name, so the ids sort as the names do by bytes).
/// An id is upper-case hex text: it holds no case, no é and no character above U+FFFF. The text
/// column `t` ([`TEXTS`]) covers those.
const IDS: [&str; 30] = [
    "a",
    "B",
    "b",
    "é",
    "e\u{301}",
    "\u{FFFD}",
    "\u{1F600}",
    "z1",
    "r00",
    "r01",
    "r02",
    "r03",
    "r04",
    "r05",
    "r06",
    "r07",
    "r08",
    "r09",
    "r10",
    "r11",
    "r12",
    "r13",
    "r14",
    "r15",
    "r16",
    "r17",
    "r18",
    "r19",
    "r20",
    "r21",
];

/// Texts with ties, case, the empty text, non-ASCII text, and the accepted range (U+E000 to U+FFFF
/// against a character above U+FFFF).
const TEXTS: [&str; 12] = ["", "a", "A", "B", "b", "é", "e\u{301}", "\u{E000}", "\u{FFFD}", "\u{1F600}", "z", "zz"];

const ENUM_VALUES: [&str; 4] = ["a", "B", "draft", "é"];

/// The names of the parent ids (each id is `test_id` of its name).
const PARENTS: [&str; 3] = ["p1", "p2", "P1"];

/// The names of the user ids (each id is `test_id` of its name).
const USERS: [&str; 3] = ["alice", "bob", "carol"];

fn rows() -> CollectionName {
    CollectionName::parse("app/things").unwrap()
}

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("app").unwrap(), SCHEMA).unwrap()
}

/// The user whose id is `test_id(name)`.
fn user(name: &str) -> User {
    User { id: test_id(name).into(), role: "member".into() }
}

/// A value of `column`, or null (30 %) where the column can hold it.
fn cell(column: &'static str) -> BoxedStrategy<Scalar> {
    let text = |values: &'static [&'static str]| proptest::sample::select(values).prop_map(|s| Scalar::Text(s.to_string()));
    let value: BoxedStrategy<Scalar> = match column {
        "t" => text(&TEXTS).boxed(),
        "n" => prop_oneof![(-2i64..=2), Just(MAX_INT), Just(-MAX_INT)].prop_map(Scalar::Int).boxed(),
        "r" => prop_oneof![Just(-1.5f64), Just(-0.0), Just(0.0), Just(0.5), Just(2.0), Just(1e300), Just(-1e300), Just(f64::MIN_POSITIVE)]
            .prop_map(Scalar::Real)
            .boxed(),
        "b" => any::<bool>().prop_map(Scalar::Bool).boxed(),
        "d" => prop_oneof![Just(-MAX_DATE), Just(MAX_DATE), Just(0i64), Just(1)].prop_map(Scalar::Int).boxed(),
        "e" => text(&ENUM_VALUES).boxed(),
        "p" => proptest::sample::select(&PARENTS).prop_map(|name| Scalar::Text(test_id(name))).boxed(),
        "owner" => return proptest::sample::select(&USERS[..2]).prop_map(|name| Scalar::Text(test_id(name))).boxed(),
        _ => prop_oneof![(-1i64..=1), Just(MAX_INT)].prop_map(Scalar::Int).boxed(),
    };
    (proptest::bool::weighted(0.3), value).prop_map(|(null, value)| if null { Scalar::Null } else { value }).boxed()
}

/// The rows of one case: an id and the cells of [`COLUMNS`] for each.
#[derive(Debug, Clone)]
struct Data {
    rows: Vec<(String, Vec<Scalar>)>,
}

fn data() -> impl Strategy<Value = Data> {
    (0usize..=24)
        .prop_flat_map(|count| {
            let row = COLUMNS.iter().map(|column| cell(column)).collect::<Vec<_>>();
            (proptest::sample::subsequence(IDS.to_vec(), count), proptest::collection::vec(row, count))
        })
        .prop_map(|(ids, cells)| Data { rows: ids.into_iter().map(test_id).zip(cells).collect() })
}

fn term() -> impl Strategy<Value = OrderTerm> {
    (proptest::sample::select(ORDERABLE.to_vec()), any::<bool>(), any::<bool>()).prop_map(|(field, desc, first)| OrderTerm {
        field: field.to_string(),
        direction: if desc { Direction::Desc } else { Direction::Asc },
        nulls: if first { Nulls::First } else { Nulls::Last },
    })
}

/// A client filter or none: on plain fields, and on the field with a read rule.
fn filter() -> impl Strategy<Value = Option<Expr>> {
    let json = |text: &str| -> Option<Expr> { Some(serde_json::from_str(text).unwrap()) };
    proptest::sample::select(vec![
        None,
        json(r#"{"ne": [{"field": "t"}, {"value": "a"}]}"#),
        json(r#"{"eq": [{"field": "h"}, {"value": null}]}"#),
        json(r#"{"gte": [{"field": "h"}, {"value": 0}]}"#),
        json(r#"{"gte": [{"field": "n"}, {"value": 0}]}"#),
        json(r#"{"in": [{"field": "e"}, [{"value": "a"}, {"value": "B"}, {"value": null}]]}"#),
    ])
}

#[derive(Debug, Clone)]
struct Case {
    data: Data,
    filter: Option<Expr>,
    order: Vec<OrderTerm>,
    limit: usize,
}

fn case() -> impl Strategy<Value = Case> {
    (data(), filter(), proptest::collection::vec(term(), 1..=MAX_ORDER_TERMS), 1usize..=30).prop_map(|(data, filter, terms, limit)| {
        // An order names each field once (`OrderError::DuplicateField`); a later term on the same field
        // would not change the order anyway, so the first one stays.
        let mut order: Vec<OrderTerm> = Vec::new();
        for term in terms {
            if !order.iter().any(|kept| kept.field == term.field) {
                order.push(term);
            }
        }
        Case { data, filter, order, limit }
    })
}

/// Replaces the rows of the table with `data` (raw SQL on the writer; no commit is needed).
fn store(db: &Database, data: &Data) {
    let rows = data.rows.clone();
    db.with_writer(move |conn| {
        let tx = conn.transaction().unwrap();
        tx.execute("DELETE FROM app_things", []).unwrap();
        {
            let mut insert =
                tx.prepare("INSERT INTO app_things (id, t, n, r, b, d, e, p, owner, h) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)").unwrap();
            for (id, cells) in &rows {
                let params: Vec<Scalar> = std::iter::once(Scalar::Text(id.clone())).chain(cells.iter().cloned()).collect();
                insert.execute(rusqlite::params_from_iter(params.iter())).unwrap();
            }
        }
        tx.commit().unwrap();
    })
    .unwrap();
}

/// The full row as the server holds it, with `_version`.
fn full_row(id: &str, cells: &[Scalar]) -> Row {
    let mut row: Row = COLUMNS.iter().zip(cells).map(|(column, value)| (column.to_string(), Value::from(value.clone()))).collect();
    row.insert("id".into(), Value::Text(id.into()));
    row.insert("_version".into(), Value::Int(1));
    row
}

/// The value of the first term in a projected row: a missing (hidden) field is null.
fn first_value(order: &[OrderTerm], row: &Row) -> Scalar {
    row.get(&order[0].field).map_or(Scalar::Null, |value| Scalar::try_from(value).unwrap())
}

/// The model: the rows that `who` may read and that match the masked filter, projected, sorted.
fn model(collection: &Collection, data: &Data, case: &Case, who: &User) -> (Vec<Row>, Vec<Row>) {
    let read = collection.rules.read.as_ref().and_then(|rule| rule.pure()).unwrap();
    let masked = case.filter.as_ref().map(|filter| collection.masked_filter(filter));
    let full: Vec<Row> = data
        .rows
        .iter()
        .map(|(id, cells)| full_row(id, cells))
        .filter(|row| read.eval(row, who) && masked.as_ref().is_none_or(|filter| filter.eval(row, who)))
        .collect();
    let mut sorted: Vec<Row> = full.iter().map(|row| collection.project(row, who)).collect();
    sorted.sort_by(|a, b| compare_rows(&case.order, a, b));
    (full, sorted)
}

fn ids(rows: &[Row]) -> Vec<String> {
    rows.iter().map(|row| format!("{:?}", row["id"])).collect()
}

fn check(db: &Database, collection: &Collection, case: &Case) -> Result<(), TestCaseError> {
    store(db, &case.data);
    for who in USERS.map(user) {
        let (full, sorted) = model(collection, &case.data, case, &who);
        let query = |extent: &Extent| -> OrderedSnapshot {
            db.query_ordered(&who, &rows(), case.filter.as_ref(), &case.order, extent).unwrap_or_else(|e| panic!("{e} {case:?}"))
        };
        // 1. The SQL order is the order of the in-memory comparison.
        let all = query(&Extent::All);
        prop_assert_eq!(ids(&all.rows), ids(&sorted), "all, user {}", who.id.as_str());
        prop_assert_eq!(&all.rows, &sorted);
        prop_assert_eq!(&all.end, &WindowEnd::Open);
        // 2. The window of a limit: the first L rows and the tie of the L-th row's first-term value.
        let window = query(&Extent::Limit(case.limit));
        let (expected, end) = match sorted.get(case.limit - 1) {
            None => (sorted.clone(), WindowEnd::Open),
            Some(last) => {
                let term = std::slice::from_ref(&case.order[0]);
                let at_or_before = |row: &Row| compare_first(term, row, last) != Ordering::Greater;
                (sorted.iter().filter(|row| at_or_before(row)).cloned().collect(), WindowEnd::Until(first_value(&case.order, last)))
            }
        };
        prop_assert_eq!(ids(&window.rows), ids(&expected), "limit {}, user {}", case.limit, who.id.as_str());
        prop_assert_eq!(&window.end, &end);
        prop_assert!(window.rows.len() >= case.limit.min(sorted.len()));
        prop_assert_eq!(&window.rows[..], &sorted[..window.rows.len()], "a complete prefix");
        // 3. The range of the end value selects the window, in SQL and in memory.
        if let WindowEnd::Until(value) = &end {
            let until = query(&Extent::Until(value.clone()));
            prop_assert_eq!(&until, &window);
            let effective = effective_filter(case.filter.as_ref(), &case.order, &end).unwrap();
            let masked = collection.masked_filter(&effective);
            let read = collection.rules.read.as_ref().and_then(|rule| rule.pure()).unwrap();
            let selected: BTreeSet<String> = case
                .data
                .rows
                .iter()
                .map(|(id, cells)| full_row(id, cells))
                .filter(|row| read.eval(row, &who) && masked.eval(row, &who))
                .map(|row| format!("{:?}", row["id"]))
                .collect();
            prop_assert_eq!(selected, ids(&window.rows).into_iter().collect::<BTreeSet<_>>(), "the in-memory range");
        }
        prop_assert!(full.len() == sorted.len());
    }
    // 4. The values of h that alice cannot read do not change her order or her end value.
    let alice = user("alice");
    let before: Vec<OrderedSnapshot> = [Extent::All, Extent::Limit(case.limit)]
        .iter()
        .map(|extent| db.query_ordered(&alice, &rows(), case.filter.as_ref(), &case.order, extent).unwrap())
        .collect();
    let mut other = case.data.clone();
    let column = |name: &str| COLUMNS.iter().position(|column| *column == name).unwrap();
    let (h, owner) = (column("h"), column("owner"));
    let hidden: Vec<usize> = (0..other.rows.len()).filter(|i| other.rows[*i].1[owner] != Scalar::Text(test_id("alice"))).collect();
    let values: Vec<Scalar> = hidden.iter().map(|i| other.rows[*i].1[h].clone()).collect();
    for (position, index) in hidden.iter().enumerate() {
        // Rotated among the hidden rows; a single hidden value changes between null and a value.
        other.rows[*index].1[h] = match values.len() {
            1 if values[0] == Scalar::Null => Scalar::Int(MAX_INT),
            1 => Scalar::Null,
            count => values[(position + 1) % count].clone(),
        };
    }
    store(db, &other);
    for (extent, earlier) in [Extent::All, Extent::Limit(case.limit)].iter().zip(&before) {
        let after = db.query_ordered(&alice, &rows(), case.filter.as_ref(), &case.order, extent).unwrap();
        prop_assert_eq!(&after, earlier, "hidden values changed the result of {:?}", extent);
    }
    Ok(())
}

/// The order of the first term alone, with no id tie-break: the two values in rows with one id.
fn compare_first(term: &[OrderTerm], a: &Row, b: &Row) -> Ordering {
    let alone = |row: &Row| -> Row {
        let mut only: Row = BTreeMap::from([("id".to_string(), Value::Text(String::new()))]);
        only.insert(term[0].field.clone(), Value::from(first_value(term, row)));
        only
    };
    compare_rows(term, &alone(a), &alone(b))
}

fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| {
        conn.execute_batch(&ddl).unwrap();
        for parent in PARENTS {
            conn.execute("INSERT INTO app_parents (id) VALUES (?1)", [test_id(parent)]).unwrap();
        }
    })
    .unwrap();
    db
}

#[test]
fn the_sql_window_equals_the_in_memory_model() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let schema = schema();
    let collection = schema.collections[&rows()].clone();
    let config = Config { cases: 2000, source_file: Some(file!()), ..Config::default() };
    let mut runner = TestRunner::new(config);
    runner.run(&case(), |case| check(&db, &collection, &case)).unwrap();
}
