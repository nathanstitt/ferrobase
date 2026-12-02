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
    cmp::Ordering,
    collections::BTreeMap,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering as Atomic},
};

use ferrobase_data::{
    AggregateFn, AggregateQuery, CollectionName, Database, Expr, Group, MAX_DATE, MAX_GROUP_FIELDS, MAX_GROUPS, MAX_INT, MAX_MEASURES,
    Measure, Options, PackageName, QueryError, Row, Scalar, Schema, User, Value,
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

/// The fields that a group can name.
const GROUPABLE: [&str; 8] = ["id", "t", "n", "b", "d", "e", "p", "owner"];

/// The fields that `min` and `max` can name.
const ORDERED: [&str; 9] = ["id", "t", "n", "r", "b", "d", "e", "p", "owner"];

/// The fields that `count` can name.
const COUNTABLE: [&str; 9] = ["id", "t", "n", "r", "b", "d", "e", "p", "owner"];

/// Ids: case, a composed and a decomposed é, a character below U+FFFF and one above it.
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

const PARENTS: [&str; 3] = ["p1", "p2", "P1"];

const USERS: [&str; 3] = ["alice", "bob", "carol"];

/// The relative tolerance of a real `sum` and `avg` (spec section 8.4).
const TOLERANCE: f64 = 1e-9;

fn things() -> CollectionName {
    CollectionName::parse("app/things").unwrap()
}

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("app").unwrap(), SCHEMA).unwrap()
}

fn user(id: &str) -> User {
    User { id: id.into(), role: "member".into() }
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
        "p" => text(&PARENTS).boxed(),
        "owner" => return text(&USERS[..2]).boxed(),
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
        .prop_map(|(ids, cells)| Data { rows: ids.into_iter().map(str::to_string).zip(cells).collect() })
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

// ---- The model ----

/// The value of `field` in a projected row: a missing field is null.
fn value(row: &Row, field: &str) -> Scalar {
    row.get(field).map_or(Scalar::Null, |value| Scalar::try_from(value).unwrap())
}

/// The order of two values of one field, null first: text by bytes (Rust's `str` order), numbers by
/// value, false before true.
fn compare_values(a: &Scalar, b: &Scalar) -> Ordering {
    match (a, b) {
        (Scalar::Null, Scalar::Null) => Ordering::Equal,
        (Scalar::Null, _) => Ordering::Less,
        (_, Scalar::Null) => Ordering::Greater,
        (Scalar::Text(x), Scalar::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Scalar::Int(x), Scalar::Int(y)) => x.cmp(y),
        (Scalar::Real(x), Scalar::Real(y)) => x.partial_cmp(y).unwrap(),
        (Scalar::Bool(x), Scalar::Bool(y)) => x.cmp(y),
        other => panic!("values of two kinds in one field: {other:?}"),
    }
}

/// A sum of reals with Neumaier's compensation.
fn compensated_sum(values: &[f64]) -> f64 {
    let (mut sum, mut compensation) = (0.0_f64, 0.0_f64);
    for &x in values {
        let t = sum + x;
        compensation += if sum.abs() >= x.abs() { (sum - t) + x } else { (x - t) + sum };
        sum = t;
    }
    sum + compensation
}

/// One measure's value in the model, and for a real `sum` or `avg` the scale of its tolerance (the sum of
/// the magnitudes of its terms, divided by the count for an `avg`). `Err` holds an int sum outside ±MAX_INT.
fn model_measure(measure: &Measure, rows: &[&Row]) -> Result<(Scalar, Option<f64>), ()> {
    let Some(field) = &measure.field else {
        return Ok((Scalar::Int(i64::try_from(rows.len()).unwrap()), None));
    };
    let values: Vec<Scalar> = rows.iter().map(|row| value(row, field)).filter(|value| *value != Scalar::Null).collect();
    let count = i64::try_from(values.len()).unwrap();
    let real = field == "r";
    Ok(match measure.function {
        AggregateFn::Count => (Scalar::Int(count), None),
        _ if values.is_empty() => (Scalar::Null, None),
        AggregateFn::Sum | AggregateFn::Avg if real => {
            let reals: Vec<f64> = values.iter().map(|v| if let Scalar::Real(x) = v { *x } else { panic!("{v:?}") }).collect();
            let sum = compensated_sum(&reals);
            let scale = reals.iter().map(|x| x.abs()).sum::<f64>();
            #[expect(clippy::cast_precision_loss, reason = "at most 24 rows")]
            let n = count as f64;
            if measure.function == AggregateFn::Sum { (Scalar::Real(sum), Some(scale)) } else { (Scalar::Real(sum / n), Some(scale / n)) }
        }
        AggregateFn::Sum | AggregateFn::Avg => {
            let sum: i128 = values.iter().map(|v| if let Scalar::Int(x) = v { i128::from(*x) } else { panic!("{v:?}") }).sum();
            if measure.function == AggregateFn::Sum {
                if sum.abs() > i128::from(MAX_INT) {
                    return Err(());
                }
                (Scalar::Int(i64::try_from(sum).unwrap()), None)
            } else {
                // The exact sum, divided once.
                #[expect(clippy::cast_precision_loss, reason = "the model rounds the exact sum once, as SQLite's CAST does")]
                let mean = sum as f64 / count as f64;
                (Scalar::Real(mean), None)
            }
        }
        AggregateFn::Min => (values.iter().min_by(|a, b| compare_values(a, b)).cloned().unwrap(), None),
        AggregateFn::Max => (values.iter().max_by(|a, b| compare_values(a, b)).cloned().unwrap(), None),
    })
}

/// A model group: its key, and each measure's value and tolerance scale.
type ModelGroup = (Vec<Scalar>, BTreeMap<String, (Scalar, Option<f64>)>);

/// The model's answer: the groups, or the error.
fn model(rows: &[Row], query: &AggregateQuery) -> Result<Vec<ModelGroup>, QueryError> {
    let mut grouped: Vec<(Vec<Scalar>, Vec<&Row>)> = Vec::new();
    if query.group_by.is_empty() {
        grouped.push((Vec::new(), rows.iter().collect()));
    } else {
        for row in rows {
            let key: Vec<Scalar> = query.group_by.iter().map(|field| value(row, field)).collect();
            match grouped.iter_mut().find(|(other, _)| *other == key) {
                Some((_, members)) => members.push(row),
                None => grouped.push((key, vec![row])),
            }
        }
    }
    grouped.sort_by(|(a, _), (b, _)| a.iter().zip(b).map(|(x, y)| compare_values(x, y)).find(|o| o.is_ne()).unwrap_or(Ordering::Equal));
    if grouped.len() > MAX_GROUPS {
        return Err(QueryError::TooManyGroups { limit: MAX_GROUPS });
    }
    let mut out = Vec::new();
    for (key, members) in &grouped {
        let mut values = BTreeMap::new();
        for measure in &query.measures {
            let Ok(value) = model_measure(measure, members) else {
                return Err(QueryError::AggregateOverflow { measure: measure.name.clone() });
            };
            values.insert(measure.name.clone(), value);
        }
        out.push((key.clone(), values));
    }
    Ok(out)
}

/// The server's groups equal the model's: keys exactly, values exactly except a real `sum` or `avg`.
fn same(actual: &[Group], expected: &[ModelGroup]) -> Result<(), TestCaseError> {
    let keys = |groups: &[Group]| groups.iter().map(|group| group.key.clone()).collect::<Vec<_>>();
    prop_assert_eq!(keys(actual), expected.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>());
    for (group, (_, values)) in actual.iter().zip(expected) {
        prop_assert_eq!(group.values.keys().collect::<Vec<_>>(), values.keys().collect::<Vec<_>>());
        for (name, (want, scale)) in values {
            let got = &group.values[name];
            match (got, want, scale) {
                (Scalar::Real(x), Scalar::Real(y), Some(scale)) => {
                    prop_assert!(
                        (x - y).abs() <= TOLERANCE * scale,
                        "{} of group {:?}: {} against {} (scale {})",
                        name,
                        group.key,
                        x,
                        y,
                        scale
                    );
                }
                _ => prop_assert_eq!(got, want, "{} of group {:?}", name, group.key),
            }
        }
    }
    Ok(())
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
        if cells[owner] != Scalar::Text("alice".into()) {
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
        conn.execute_batch("INSERT INTO app_parents (id) VALUES ('p1'), ('p2'), ('P1');").unwrap();
    })
    .unwrap();
    db
}

#[test]
fn the_sql_aggregate_equals_the_in_memory_model() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let config = Config { cases: 2000, source_file: Some(file!()), ..Config::default() };
    let mut runner = TestRunner::new(config);
    let coverage = Coverage::default();
    runner.run(&case(), |case| check(&db, &case, &coverage)).unwrap();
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
        row(&[("id", Value::Text("a".into())), ("t", Value::Text("é".into())), ("n", Value::Int(MAX_INT)), ("b", Value::Bool(true))]),
        row(&[("id", Value::Text("b".into())), ("t", Value::Text("z".into())), ("n", Value::Int(-1)), ("b", Value::Bool(false))]),
        row(&[("id", Value::Text("c".into())), ("t", Value::Text("B".into()))]),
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
