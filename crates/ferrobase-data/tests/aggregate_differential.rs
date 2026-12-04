//! The aggregate differential (spec section 12): `Database::query_aggregate` equals a model in this file.
//!
//! The model does not use the aggregate code. It reads the rows that the user may read with
//! `Database::query` (the read rule, the masked filter, the projection: the path that parts 1a and 1b
//! proved), then groups them and computes each measure in plain Rust by spec section 8.4: `count` exact;
//! an int `sum` in i128, refused outside ±`MAX_INT`; an int `avg` as the exact sum divided once; a real
//! `sum` and `avg` with a compensated (Neumaier) sum; `min` and `max` by kind (text by bytes, a bool as
//! false before true); nulls ignored; one group `[]` with no `groupBy`; groups in key order, null first.
//!
//! Random rows of a collection with every kind that an aggregate takes, nulls, ties, the empty text,
//! non-ASCII text, negative numbers and ints at ±`MAX_INT` (so that some sums overflow), a field with
//! a read rule (`h`, readable by the row's owner) and a read rule that hides some rows; random users,
//! filters (also on `h`), 0 to 2 group fields and 1 to 8 measures. For each user:
//!
//! 1. `query_aggregate` equals the model: the same groups in the same order, each value exact, except a
//!    real `sum` or `avg`, which agrees within a relative 1e-9 of the sum of the magnitudes of its
//!    terms (SQLite's order of the rows is not defined); or the same `aggregate_overflow`, naming the
//!    same measure (the first one in group order, then measure order).
//! 2. Its `seq` is the `seq` of `query`.
//! 3. For alice, the values of `h` that she cannot read do not change her result.
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering as Atomic},
};

use ferrobase_data::{
    AggregateFn, AggregateQuery, CollectionName, Database, Expr, MAX_AGGREGATE_BYTES, MAX_DATE, MAX_GROUP_FIELDS, MAX_INT, MAX_MEASURES,
    Measure, Options, PackageName, QueryError, Row, Scalar, Schema, User, Value, test_id,
};
use proptest::{
    prelude::*,
    test_runner::{Config, TestCaseError, TestRunner},
};

#[path = "support/aggregate_model.rs"]
mod aggregate_model;
mod support;

use aggregate_model::{model, same};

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

/// The fields that a group can name.
const GROUPABLE: [&str; 8] = ["id", "t", "n", "b", "d", "e", "p", "owner"];

/// The fields that `min` and `max` can name.
const ORDERED: [&str; 9] = ["id", "t", "n", "r", "b", "d", "e", "p", "owner"];

/// The fields that `count` can name.
const COUNTABLE: [&str; 9] = ["id", "t", "n", "r", "b", "d", "e", "p", "owner"];

/// The names of the ids (each id is `test_id` of its name, so the ids sort as the names do by bytes):
/// case, a composed and a decomposed é, a character below U+FFFF and one above it.
const IDS: [&str; 26] = [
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
];

/// Texts with ties, case, the empty text and non-ASCII text.
const TEXTS: [&str; 10] = ["", "a", "A", "B", "b", "é", "e\u{301}", "\u{FFFD}", "\u{1F600}", "z"];

const ENUM_VALUES: [&str; 4] = ["a", "B", "draft", "é"];

/// The names of the parent ids (each id is `test_id` of its name).
const PARENTS: [&str; 3] = ["p1", "p2", "P1"];

/// The names of the user ids (each id is `test_id` of its name).
const USERS: [&str; 3] = ["alice", "bob", "carol"];

fn things() -> CollectionName {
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
        // Mostly small ints, so that sums often fit; ±MAX_INT and MAX_INT - 1, so that some overflow and some cancel.
        "n" => prop_oneof![12 => -3i64..=3, 1 => Just(MAX_INT), 1 => Just(-MAX_INT), 1 => Just(MAX_INT - 1)].prop_map(Scalar::Int).boxed(),
        // Reals of several magnitudes, exact (dyadic) and inexact (0.1, 1/3), and both zeros.
        "r" => prop_oneof![
            Just(-3.5f64),
            Just(-0.25),
            Just(-0.0),
            Just(0.0),
            Just(0.5),
            Just(2.0),
            Just(1e6),
            Just(-1e-3),
            Just(0.1),
            Just(1.0 / 3.0)
        ]
        .prop_map(Scalar::Real)
        .boxed(),
        "b" => any::<bool>().prop_map(Scalar::Bool).boxed(),
        "d" => prop_oneof![Just(-MAX_DATE), Just(MAX_DATE), Just(0i64), Just(1), Just(-1)].prop_map(Scalar::Int).boxed(),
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

/// A measure that the checks accept, without its name: a function and a field of a kind that it takes.
fn function_and_field() -> impl Strategy<Value = (AggregateFn, Option<String>)> {
    let field = |fields: &'static [&'static str]| proptest::sample::select(fields).prop_map(|f| Some(f.to_string()));
    prop_oneof![
        Just((AggregateFn::Count, None)),
        field(&COUNTABLE).prop_map(|f| (AggregateFn::Count, f)),
        field(&["n", "r"]).prop_map(|f| (AggregateFn::Sum, f)),
        field(&["n", "r"]).prop_map(|f| (AggregateFn::Avg, f)),
        field(&ORDERED).prop_map(|f| (AggregateFn::Min, f)),
        field(&ORDERED).prop_map(|f| (AggregateFn::Max, f)),
    ]
}

fn aggregate_query() -> impl Strategy<Value = AggregateQuery> {
    (
        proptest::sample::subsequence(GROUPABLE.to_vec(), 0..=MAX_GROUP_FIELDS),
        proptest::collection::vec(function_and_field(), 1..=MAX_MEASURES),
        any::<bool>(),
    )
        .prop_map(|(group_by, measures, reversed)| {
            let mut group_by: Vec<String> = group_by.into_iter().map(str::to_string).collect();
            // Both orders of two group fields.
            if reversed {
                group_by.reverse();
            }
            let measures = measures
                .into_iter()
                .enumerate()
                .map(|(index, (function, field))| Measure { function, field, name: format!("m{index}") })
                .collect();
            AggregateQuery { group_by, measures }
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
        json(r#"{"or": [{"eq": [{"field": "b"}, {"value": true}]}, {"lt": [{"field": "h"}, {"value": 1}]}]}"#),
    ])
}

#[derive(Debug, Clone)]
struct Case {
    data: Data,
    filter: Option<Expr>,
    query: AggregateQuery,
}

fn case() -> impl Strategy<Value = Case> {
    (data(), filter(), aggregate_query()).prop_map(|(data, filter, query)| Case { data, filter, query })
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

/// What the cases covered, so that the test shows that each outcome occurs.
#[derive(Default)]
struct Coverage {
    /// Results of two group fields with more than one group.
    grouped: AtomicUsize,
    /// Real sums and averages compared with the tolerance.
    reals: AtomicUsize,
    /// `aggregate_overflow` on both sides.
    overflows: AtomicUsize,
    /// Users of one case with different results.
    differing_users: AtomicUsize,
}

fn check(db: &Database, case: &Case, coverage: &Coverage) -> Result<(), TestCaseError> {
    store(db, &case.data);
    let mut results = Vec::new();
    for who in USERS.map(user) {
        let rows = db.query(&who, &things(), case.filter.as_ref()).unwrap();
        let expected = model(&rows.rows, &case.query);
        let actual = db.query_aggregate(&who, &things(), case.filter.as_ref(), &case.query);
        match (&actual, &expected) {
            (Ok(actual), Ok(expected)) => {
                same(&actual.groups, expected)?;
                prop_assert_eq!(actual.seq, rows.seq);
                if case.query.group_by.len() == 2 && actual.groups.len() > 1 {
                    coverage.grouped.fetch_add(1, Atomic::Relaxed);
                }
                if expected.iter().any(|(_, values)| values.values().any(|(value, scale)| scale.is_some() && *value != Scalar::Null)) {
                    coverage.reals.fetch_add(1, Atomic::Relaxed);
                }
            }
            (Err(actual), Err(expected)) => {
                prop_assert_eq!(actual, expected);
                coverage.overflows.fetch_add(1, Atomic::Relaxed);
            }
            _ => prop_assert!(false, "user {}: server {:?}, model {:?}", who.id.as_str(), actual, expected),
        }
        results.push(actual);
    }
    if results.windows(2).any(|pair| pair[0] != pair[1]) {
        coverage.differing_users.fetch_add(1, Atomic::Relaxed);
    }
    // The values of h that alice cannot read do not change her result.
    let alice = user("alice");
    let before = db.query_aggregate(&alice, &things(), case.filter.as_ref(), &case.query);
    let mut other = case.data.clone();
    let column = |name: &str| COLUMNS.iter().position(|column| *column == name).unwrap();
    let (h, owner) = (column("h"), column("owner"));
    for (_, cells) in &mut other.rows {
        if cells[owner] != Scalar::Text(test_id("alice")) {
            cells[h] = if cells[h] == Scalar::Null { Scalar::Int(MAX_INT) } else { Scalar::Null };
        }
    }
    store(db, &other);
    let after = db.query_aggregate(&alice, &things(), case.filter.as_ref(), &case.query);
    prop_assert_eq!(after, before, "hidden values changed alice's aggregate");
    Ok(())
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

/// Runs the 2000 cases with the given runner and returns what they covered.
fn run_cases(mut runner: TestRunner) -> Coverage {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let coverage = Coverage::default();
    runner.run(&case(), |case| check(&db, &case, &coverage)).unwrap();
    coverage
}

const CASES: u32 = 2000;

#[test]
fn the_sql_aggregate_equals_the_in_memory_model() {
    // A random seed: the test asserts the property only. Coverage is asserted on the fixed seed below.
    run_cases(TestRunner::new(Config { cases: CASES, source_file: Some(file!()), ..Config::default() }));
}

/// Each outcome (two groups, real sums, overflow, users that differ) occurs. A fixed seed, so that a count
/// of zero is a defect of the strategy and never a chance of one run.
#[test]
fn the_strategy_reaches_every_outcome_on_a_fixed_seed() {
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    let coverage = run_cases(runner);
    let counts =
        [&coverage.grouped, &coverage.reals, &coverage.overflows, &coverage.differing_users].map(|count| count.load(Atomic::Relaxed));
    println!("coverage: grouped {}, reals {}, overflows {}, differing users {}", counts[0], counts[1], counts[2], counts[3]);
    assert!(counts.iter().all(|count| *count > 0), "an outcome never occurred: {counts:?}");
}

/// The model itself, on fixed rows: so that a defect of the model shows apart from the server.
#[test]
fn the_model_computes_section_8_4() {
    let row = |cells: &[(&str, Value)]| -> Row { cells.iter().map(|(k, v)| (k.to_string(), v.clone())).collect() };
    let rows = vec![
        row(&[("id", Value::Text(test_id("a"))), ("t", Value::Text("é".into())), ("n", Value::Int(MAX_INT)), ("b", Value::Bool(true))]),
        row(&[("id", Value::Text(test_id("b"))), ("t", Value::Text("z".into())), ("n", Value::Int(-1)), ("b", Value::Bool(false))]),
        row(&[("id", Value::Text(test_id("c"))), ("t", Value::Text("B".into()))]),
    ];
    let measures = |list: &[(AggregateFn, Option<&str>)]| -> Vec<Measure> {
        list.iter()
            .enumerate()
            .map(|(i, (function, field))| Measure { function: *function, field: field.map(str::to_string), name: format!("m{i}") })
            .collect()
    };
    let query = AggregateQuery {
        group_by: vec![],
        measures: measures(&[
            (AggregateFn::Count, None),
            (AggregateFn::Count, Some("n")),
            (AggregateFn::Sum, Some("n")),
            (AggregateFn::Min, Some("t")),
            (AggregateFn::Max, Some("t")),
            (AggregateFn::Min, Some("b")),
        ]),
    };
    let groups = model(&rows, &query).unwrap();
    let values: Vec<Scalar> = groups[0].1.values().map(|(value, _)| value.clone()).collect();
    assert_eq!(
        values,
        vec![
            Scalar::Int(3),
            Scalar::Int(2),
            Scalar::Int(MAX_INT - 1),
            Scalar::Text("B".into()),
            Scalar::Text("é".into()),
            Scalar::Bool(false)
        ]
    );
    let overflow = AggregateQuery { group_by: vec![], measures: measures(&[(AggregateFn::Count, None), (AggregateFn::Sum, Some("n"))]) };
    let rows_over = vec![rows[0].clone(), rows[0].clone()];
    assert_eq!(model(&rows_over, &overflow).unwrap_err(), QueryError::AggregateOverflow { measure: "m1".into() });
    let grouped = AggregateQuery { group_by: vec!["t".into()], measures: measures(&[(AggregateFn::Count, None)]) };
    let keys: Vec<Vec<Scalar>> = model(&rows, &grouped).unwrap().into_iter().map(|(key, _)| key).collect();
    assert_eq!(keys, vec![vec![Scalar::Text("B".into())], vec![Scalar::Text("z".into())], vec![Scalar::Text("é".into())]]);
    assert_eq!(model(&[], &grouped).unwrap(), vec![]);
    assert_eq!(model(&[], &query).unwrap().len(), 1);
}

/// Two refusals apply to one request; the server and the model give the same one, in the order of spec section
/// 8.3. The groups by `t` sort the group "!" first, then 12 groups of a 60 000-byte text (over the byte cap with
/// the `max` of `t`).
/// - 1030 rows of "!" hold `MAX_INT` (a column holds at most `MAX_INT`), so their sum leaves i64: SQLite's "integer
///   overflow" comes at the first group, before the bytes of the later groups are counted: `aggregate_overflow`.
/// - 2 rows of "!" hold `MAX_INT` (a sum inside i64, outside ±`MAX_INT`): the byte cap comes first, during the
///   read; the `MAX_INT` check comes after it: `too_many_groups` (the answer is too large).
#[test]
fn when_two_refusals_apply_the_server_and_the_model_give_the_same_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let alice = user("alice");
    let query = AggregateQuery {
        group_by: vec!["t".into()],
        measures: vec![
            Measure { function: AggregateFn::Sum, field: Some("n".into()), name: "m0".into() },
            Measure { function: AggregateFn::Max, field: Some("t".into()), name: "m1".into() },
        ],
    };
    let row = |t: String, n: i64| {
        let mut cells = vec![Scalar::Null; COLUMNS.len()];
        cells[COLUMNS.iter().position(|column| *column == "t").unwrap()] = Scalar::Text(t);
        cells[COLUMNS.iter().position(|column| *column == "n").unwrap()] = Scalar::Int(n);
        cells[COLUMNS.iter().position(|column| *column == "owner").unwrap()] = Scalar::Text(test_id("alice"));
        cells
    };
    for (count, expected) in
        [(1030, QueryError::AggregateOverflow { measure: "m0".into() }), (2, QueryError::AggregateTooLarge { limit: MAX_AGGREGATE_BYTES })]
    {
        let mut rows: Vec<(String, Vec<Scalar>)> =
            (0..count).map(|index| (test_id(&format!("x{index:04}")), row("!".into(), MAX_INT))).collect();
        rows.extend((0..12).map(|index| (test_id(&format!("y{index:02}")), row(format!("{index:02}{}", "z".repeat(60_000)), 1))));
        store(&db, &Data { rows });
        let readable = db.query(&alice, &things(), None).unwrap();
        assert_eq!(db.query_aggregate(&alice, &things(), None, &query).unwrap_err(), expected, "the server, {count} rows of MAX_INT");
        assert_eq!(model(&readable.rows, &query).unwrap_err(), expected, "the model, {count} rows of MAX_INT");
    }
}
