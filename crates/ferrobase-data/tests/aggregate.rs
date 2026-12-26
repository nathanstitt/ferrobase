//! Aggregates of one collection (spec section 8): the checks of a request (`Collection::check_aggregate`),
//! the fixed cases of spec section 12, a filter on a field with a read rule, a dependent collection, and
//! the consistency of the groups with `seq` while a writer commits.
use std::{
    collections::BTreeMap,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use ferrobase_data::{
    AggregateError, AggregateFn, AggregateQuery, AggregateSnapshot, Authority, CollectionName, Database, Expr, Group, MAX_AGGREGATE_BYTES,
    MAX_GROUP_FIELDS, MAX_GROUPS, MAX_INT, MAX_MEASURE_NAME_BYTES, MAX_MEASURES, Measure, Op, Options, PackageName, QueryError, Row,
    Scalar, Schema, User, Value, test_id,
};

use crate::support;

/// `things`: every kind; `h` is readable by the row's owner; `open` has a read rule that is true for every
/// user. A row is readable when `e` is not `draft`, or by its owner. `notes` is dependent: a note is
/// readable by a member of its project.
const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "parents": {
            "fields": {},
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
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
                "j": { "type": "json", "required": false },
                "owner": { "type": "text", "required": true },
                "h": { "type": "int", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } },
                "open": { "type": "int", "required": false, "read": {} }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "e": { "_neq": "draft" } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "projects": {
            "fields": {},
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "members": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": { "user": { "_eq": { "_user": "id" } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "notes": {
            "fields": {
                "project": { "type": "relation", "target": "projects", "onDelete": "cascade", "required": true },
                "size": { "type": "int", "required": true }
            },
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

fn things() -> CollectionName {
    name("things")
}

/// The user whose id is `test_id(name)`.
fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

fn alice() -> User {
    user("alice")
}

fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| {
        conn.execute_batch(&ddl).unwrap();
        for parent in ["p1", "p2"] {
            conn.execute("INSERT INTO demo_parents (id) VALUES (?1)", [test_id(parent)]).unwrap();
        }
    })
    .unwrap();
    db
}

const THINGS_COLUMNS: [&str; 12] = ["id", "t", "n", "r", "b", "d", "e", "p", "j", "owner", "h", "open"];

const INSERT_THING: &str = r#"INSERT INTO "demo_things" ("id", "t", "n", "r", "b", "d", "e", "p", "j", "owner", "h", "open")
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#;

/// Inserts rows into `things` with raw SQL on the writer (no commit, no seq): each row is the name of
/// its id (the id is `test_id` of it) and some cells; `owner` is alice's id unless a cell gives it.
fn insert(db: &Database, rows: Vec<(&str, Vec<(&str, Scalar)>)>) {
    let rows: Vec<(String, Vec<(String, Scalar)>)> =
        rows.into_iter().map(|(id, cells)| (id.to_string(), cells.into_iter().map(|(c, v)| (c.to_string(), v)).collect())).collect();
    db.with_writer(move |conn| {
        let tx = conn.transaction().unwrap();
        for (id, mut cells) in rows {
            if !cells.iter().any(|(column, _)| column == "owner") {
                cells.push(("owner".into(), text(&test_id("alice"))));
            }
            cells.push(("id".into(), Scalar::Text(test_id(&id))));
            assert!(cells.iter().all(|(cell, _)| THINGS_COLUMNS.contains(&cell.as_str())), "a cell that is not a column: {cells:?}");
            // A column that a row does not give is null, as in a table whose fields have no default.
            let values: Vec<Scalar> = THINGS_COLUMNS
                .iter()
                .map(|column| cells.iter().find(|(cell, _)| cell == column).map_or(Scalar::Null, |(_, value)| value.clone()))
                .collect();
            tx.execute(INSERT_THING, rusqlite::params_from_iter(values.iter())).unwrap();
        }
        tx.commit().unwrap();
    })
    .unwrap();
}

fn text(value: &str) -> Scalar {
    Scalar::Text(value.into())
}

fn measure(function: AggregateFn, field: Option<&str>, name: &str) -> Measure {
    Measure { function, field: field.map(str::to_string), name: name.into() }
}

fn count() -> Measure {
    measure(AggregateFn::Count, None, "count")
}

fn query(group_by: &[&str], measures: Vec<Measure>) -> AggregateQuery {
    AggregateQuery { group_by: group_by.iter().map(ToString::to_string).collect(), measures }
}

fn expr(json: &str) -> Expr {
    serde_json::from_str(json).unwrap()
}

fn group(key: Vec<Scalar>, values: Vec<(&str, Scalar)>) -> Group {
    Group { key, values: values.into_iter().map(|(name, value)| (name.to_string(), value)).collect::<BTreeMap<_, _>>() }
}

fn check(query: &AggregateQuery) -> Result<(), AggregateError> {
    schema().collections[&things()].check_aggregate(query)
}

fn aggregate(db: &Database, who: &User, filter: Option<&Expr>, query: &AggregateQuery) -> Result<AggregateSnapshot, QueryError> {
    db.query_aggregate(who, &things(), filter, query)
}

// ---- The checks of a request: one test for each `AggregateError` ----

#[test]
fn a_request_with_no_measure_is_refused() {
    assert!(matches!(check(&query(&[], vec![])), Err(AggregateError::NoMeasures)));
}

#[test]
fn a_request_with_more_than_8_measures_is_refused() {
    let measures = |n: usize| (0..n).map(|i| measure(AggregateFn::Count, None, &format!("m{i}"))).collect::<Vec<_>>();
    assert_eq!(check(&query(&[], measures(MAX_MEASURES))), Ok(()));
    assert!(matches!(check(&query(&[], measures(MAX_MEASURES + 1))), Err(AggregateError::TooManyMeasures { limit: 8 })));
}

#[test]
fn a_request_with_more_than_2_group_fields_is_refused() {
    assert_eq!(MAX_GROUP_FIELDS, 2);
    assert_eq!(check(&query(&["t", "n"], vec![count()])), Ok(()));
    assert!(matches!(check(&query(&["t", "n", "b"], vec![count()])), Err(AggregateError::TooManyGroupFields { limit: 2 })));
}

#[test]
fn an_unknown_field_is_refused_in_a_group_and_in_a_measure() {
    assert_eq!(check(&query(&["nope"], vec![count()])), Err(AggregateError::UnknownField { field: "nope".into() }));
    let refused = check(&query(&[], vec![measure(AggregateFn::Max, Some("nope"), "x")]));
    assert_eq!(refused, Err(AggregateError::UnknownField { field: "nope".into() }));
}

#[test]
fn a_field_with_a_read_rule_is_refused_for_every_user() {
    // `open` has a read rule that is true for every user: still refused. No user is given to the check.
    for field in ["h", "open"] {
        assert_eq!(check(&query(&[field], vec![count()])), Err(AggregateError::HiddenField { field: field.into() }));
        for function in [AggregateFn::Count, AggregateFn::Sum, AggregateFn::Avg, AggregateFn::Min, AggregateFn::Max] {
            let refused = check(&query(&[], vec![measure(function, Some(field), "x")]));
            assert_eq!(refused, Err(AggregateError::HiddenField { field: field.into() }), "{function:?}");
        }
    }
    let error = check(&query(&["h"], vec![count()])).unwrap_err();
    assert_eq!(error.to_string(), "the field \"h\" has a read rule: it cannot be aggregated");
    // The database refuses it for the owner of every row too, with the code `invalid_aggregate`.
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(&db, vec![("x1", vec![("h", Scalar::Int(1)), ("open", Scalar::Int(1))])]);
    for field in ["h", "open"] {
        let refused = aggregate(&db, &alice(), None, &query(&[], vec![measure(AggregateFn::Sum, Some(field), "s")])).unwrap_err();
        assert_eq!(refused, QueryError::InvalidAggregate(AggregateError::HiddenField { field: field.into() }));
        assert_eq!(refused.code(), "invalid_aggregate");
    }
}

#[test]
fn full_authority_groups_and_measures_a_field_with_a_read_rule() {
    // Server code with full authority reads the real values of `h` and `open` of every row (`x2` is a draft of bob's, which
    // the read rule hides from alice); a user is still refused (`a_field_with_a_read_rule_is_refused_for_every_user`).
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(
        &db,
        vec![
            ("x1", vec![("h", Scalar::Int(1)), ("open", Scalar::Int(2))]),
            ("x2", vec![("h", Scalar::Int(1)), ("open", Scalar::Int(3)), ("e", text("draft")), ("owner", text(&test_id("bob")))]),
            ("x3", vec![("h", Scalar::Int(2)), ("open", Scalar::Int(7))]),
        ],
    );
    let sums = query(&["h"], vec![measure(AggregateFn::Sum, Some("open"), "s"), count()]);
    let grouped = db.aggregate_records(&Authority::Full, &things(), None, &sums).map(|snapshot| snapshot.groups);
    assert_eq!(
        grouped,
        Ok(vec![
            group(vec![Scalar::Int(1)], vec![("s", Scalar::Int(5)), ("count", Scalar::Int(2))]),
            group(vec![Scalar::Int(2)], vec![("s", Scalar::Int(7)), ("count", Scalar::Int(1))]),
        ])
    );
    let highest = query(&[], vec![measure(AggregateFn::Max, Some("h"), "m")]);
    let measured = db.aggregate_records(&Authority::Full, &things(), None, &highest).map(|snapshot| snapshot.groups);
    assert_eq!(measured, Ok(vec![group(vec![], vec![("m", Scalar::Int(2))])]));
    // The same request with the authority of a user is refused, as for an `agg` frame.
    let refused = db.aggregate_records(&Authority::User(alice()), &things(), None, &sums).unwrap_err();
    assert_eq!(refused, QueryError::InvalidAggregate(AggregateError::HiddenField { field: "h".into() }));
}

#[test]
fn a_group_field_of_kind_real_or_json_is_refused() {
    for (field, kind) in [("r", "real"), ("j", "json")] {
        assert_eq!(check(&query(&[field], vec![count()])), Err(AggregateError::GroupKind { field: field.into(), kind }));
    }
    for field in ["id", "t", "n", "b", "d", "e", "p", "owner"] {
        assert_eq!(check(&query(&[field], vec![count()])), Ok(()), "{field}");
    }
}

#[test]
fn a_measure_of_a_kind_that_its_function_cannot_take_is_refused() {
    let refused = |function: AggregateFn, field: &str, kind: &'static str| {
        assert_eq!(
            check(&query(&[], vec![measure(function, Some(field), "x")])),
            Err(AggregateError::MeasureKind { function, field: field.into(), kind }),
            "{function:?} {field}"
        );
    };
    for function in [AggregateFn::Sum, AggregateFn::Avg] {
        for (field, kind) in [("t", "text"), ("b", "bool"), ("d", "date"), ("e", "enum"), ("p", "relation"), ("j", "json"), ("id", "text")]
        {
            refused(function, field, kind);
        }
    }
    for function in [AggregateFn::Min, AggregateFn::Max] {
        refused(function, "j", "json");
    }
    // `count` of a field takes any kind; `min` and `max` take every kind but json.
    for field in ["id", "t", "n", "r", "b", "d", "e", "p", "j", "owner"] {
        assert_eq!(check(&query(&[], vec![measure(AggregateFn::Count, Some(field), "x")])), Ok(()), "{field}");
    }
    for field in ["id", "t", "n", "r", "b", "d", "e", "p", "owner"] {
        assert_eq!(check(&query(&[], vec![measure(AggregateFn::Min, Some(field), "x")])), Ok(()), "{field}");
    }
}

#[test]
fn a_function_other_than_count_needs_a_field() {
    for function in [AggregateFn::Sum, AggregateFn::Avg, AggregateFn::Min, AggregateFn::Max] {
        assert_eq!(check(&query(&[], vec![measure(function, None, "x")])), Err(AggregateError::FieldNeeded { function }));
    }
    let error = check(&query(&[], vec![measure(AggregateFn::Sum, None, "x")])).unwrap_err();
    assert_eq!(error.to_string(), "the function \"sum\" needs a field");
}

#[test]
fn a_bad_name_is_refused() {
    let long = format!("a{}", "b".repeat(MAX_MEASURE_NAME_BYTES - 1));
    assert_eq!(check(&query(&[], vec![measure(AggregateFn::Count, None, &long)])), Ok(()));
    let too_long = format!("{long}c");
    for name in ["", "Count", "1a", "_a", "a-b", "a b", "é", "key", too_long.as_str()] {
        assert_eq!(check(&query(&[], vec![measure(AggregateFn::Count, None, name)])), Err(AggregateError::BadName { name: name.into() }));
    }
    for name in ["a", "aB_9", "keys", "count"] {
        assert_eq!(check(&query(&[], vec![measure(AggregateFn::Count, None, name)])), Ok(()), "{name}");
    }
}

#[test]
fn a_name_given_twice_or_a_group_field_name_is_refused() {
    let twice = query(&[], vec![measure(AggregateFn::Count, None, "a"), measure(AggregateFn::Max, Some("n"), "a")]);
    assert_eq!(check(&twice), Err(AggregateError::DuplicateName { name: "a".into() }));
    // A measure cannot have the name of a group field of the request.
    assert_eq!(
        check(&query(&["t"], vec![measure(AggregateFn::Count, None, "t")])),
        Err(AggregateError::DuplicateName { name: "t".into() })
    );
    assert_eq!(check(&query(&[], vec![measure(AggregateFn::Count, None, "t")])), Ok(()));
}

#[test]
fn a_group_field_given_twice_is_refused() {
    assert_eq!(check(&query(&["t", "t"], vec![count()])), Err(AggregateError::DuplicateGroupField { field: "t".into() }));
}

/// A row of an aggregate has the property `key` of its own (the client's collection key), so a group field
/// named `key` is refused with its own message. (A schema has no field named `key` today: it is a SQLite
/// keyword. The refusal does not depend on that rule.)
#[test]
fn a_group_field_named_key_is_refused() {
    assert_eq!(check(&query(&["key"], vec![count()])), Err(AggregateError::KeyGroupField));
    assert_eq!(check(&query(&["t", "key"], vec![count()])), Err(AggregateError::KeyGroupField));
    assert!(AggregateError::KeyGroupField.to_string().contains("\"key\" cannot group rows"));
}

#[test]
fn a_null_field_is_refused_when_a_measure_is_parsed() {
    let parse = |json: &str| serde_json::from_str::<Measure>(json);
    assert!(parse(r#"{"fn": "count", "field": null, "as": "n"}"#).is_err());
    assert!(parse(r#"{"fn": "count", "as": "n", "other": 1}"#).is_err());
    assert!(parse(r#"{"fn": "median", "field": "n", "as": "n"}"#).is_err());
    assert_eq!(parse(r#"{"fn": "count", "as": "n"}"#).unwrap(), measure(AggregateFn::Count, None, "n"));
    assert_eq!(parse(r#"{"fn": "max", "field": "t", "as": "top"}"#).unwrap(), measure(AggregateFn::Max, Some("t"), "top"));
    assert_eq!(
        serde_json::to_value(measure(AggregateFn::Avg, Some("n"), "mean")).unwrap(),
        serde_json::json!({"fn": "avg", "field": "n", "as": "mean"})
    );
}

#[test]
fn an_unknown_collection_and_a_refused_filter_are_errors_of_the_query() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let unknown = db.query_aggregate(&alice(), &name("nope"), None, &query(&[], vec![count()])).unwrap_err();
    assert_eq!(unknown.code(), "unknown_collection");
    let bad = aggregate(&db, &alice(), Some(&expr(r#"{"zz": {"_eq": 1}}"#)), &query(&[], vec![count()])).unwrap_err();
    assert_eq!(bad.code(), "invalid_expression");
}

// ---- Fixed cases (spec section 12) ----

#[test]
fn an_empty_collection_gives_one_group_with_no_group_by_and_none_with_one() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let measures = vec![
        count(),
        measure(AggregateFn::Count, Some("n"), "counted"),
        measure(AggregateFn::Sum, Some("n"), "sum"),
        measure(AggregateFn::Avg, Some("n"), "avg"),
        measure(AggregateFn::Min, Some("t"), "min"),
        measure(AggregateFn::Max, Some("b"), "max"),
    ];
    let ungrouped = aggregate(&db, &alice(), None, &query(&[], measures.clone())).unwrap();
    let expected = group(
        vec![],
        vec![
            ("count", Scalar::Int(0)),
            ("counted", Scalar::Int(0)),
            ("sum", Scalar::Null),
            ("avg", Scalar::Null),
            ("min", Scalar::Null),
            ("max", Scalar::Null),
        ],
    );
    // The parents that `open` stored by raw SQL moved the number up by 1, with no commit.
    assert_eq!(ungrouped, AggregateSnapshot { groups: vec![expected.clone()], seq: 1 });
    let grouped = aggregate(&db, &alice(), None, &query(&["t"], measures.clone())).unwrap();
    assert_eq!(grouped.groups, vec![]);
    // Rows that the user may not read are not rows of the aggregate: bob reads none of alice's drafts.
    insert(&db, vec![("x1", vec![("e", text("draft")), ("n", Scalar::Int(3))])]);
    assert_eq!(aggregate(&db, &user("bob"), None, &query(&[], measures.clone())).unwrap().groups, vec![expected]);
    assert_eq!(aggregate(&db, &user("bob"), None, &query(&["t"], measures)).unwrap().groups, vec![]);
}

#[test]
fn null_group_values_make_one_group_that_comes_first() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(
        &db,
        vec![
            ("x1", vec![("t", text("b"))]),
            ("x2", vec![]),
            ("x3", vec![("t", text("a")), ("n", Scalar::Int(2))]),
            ("x4", vec![("n", Scalar::Int(5))]),
            ("x5", vec![("t", text("b")), ("n", Scalar::Int(5))]),
        ],
    );
    let result = aggregate(&db, &alice(), None, &query(&["t", "n"], vec![count()])).unwrap();
    let keys: Vec<Vec<Scalar>> = result.groups.iter().map(|group| group.key.clone()).collect();
    assert_eq!(
        keys,
        vec![
            vec![Scalar::Null, Scalar::Null],
            vec![Scalar::Null, Scalar::Int(5)],
            vec![text("a"), Scalar::Int(2)],
            vec![text("b"), Scalar::Null],
            vec![text("b"), Scalar::Int(5)],
        ]
    );
    let one = aggregate(&db, &alice(), None, &query(&["t"], vec![count()])).unwrap();
    assert_eq!(
        one.groups,
        vec![
            group(vec![Scalar::Null], vec![("count", Scalar::Int(2))]),
            group(vec![text("a")], vec![("count", Scalar::Int(1))]),
            group(vec![text("b")], vec![("count", Scalar::Int(2))]),
        ]
    );
    // The wire form of a group.
    assert_eq!(serde_json::to_value(&one.groups[1]).unwrap(), serde_json::json!({"key": ["a"], "values": {"count": 1}}));
}

#[test]
fn min_and_max_of_text_and_text_groups_are_by_bytes() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(
        &db,
        vec![
            ("x1", vec![("t", text("B")), ("e", text("B")), ("p", text(&test_id("p2")))]),
            ("x2", vec![("t", text("a")), ("e", text("a")), ("p", text(&test_id("p1")))]),
            ("x3", vec![("t", text("é")), ("e", text("é"))]),
            ("x4", vec![("t", text("z"))]),
            ("x5", vec![("t", text(""))]),
        ],
    );
    let measures = vec![
        measure(AggregateFn::Min, Some("t"), "minT"),
        measure(AggregateFn::Max, Some("t"), "maxT"),
        measure(AggregateFn::Min, Some("e"), "minE"),
        measure(AggregateFn::Max, Some("e"), "maxE"),
        measure(AggregateFn::Min, Some("p"), "minP"),
        measure(AggregateFn::Max, Some("id"), "maxId"),
    ];
    let result = aggregate(&db, &alice(), None, &query(&[], measures)).unwrap();
    assert_eq!(
        result.groups,
        vec![group(
            vec![],
            vec![
                ("minT", text("")),
                ("maxT", text("é")),
                ("minE", text("B")),
                ("maxE", text("é")),
                ("minP", text(&test_id("p1"))),
                ("maxId", text(&test_id("x5"))),
            ]
        )]
    );
    let grouped = aggregate(&db, &alice(), None, &query(&["t"], vec![count()])).unwrap();
    let keys: Vec<Vec<Scalar>> = grouped.groups.iter().map(|group| group.key.clone()).collect();
    assert_eq!(keys, vec![vec![text("")], vec![text("B")], vec![text("a")], vec![text("z")], vec![text("é")]]);
}

#[test]
fn min_and_max_of_a_bool_are_bools_and_bool_groups_order_false_first() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(
        &db,
        vec![
            ("x1", vec![("b", Scalar::Bool(true))]),
            ("x2", vec![("b", Scalar::Bool(false))]),
            ("x3", vec![("b", Scalar::Bool(true))]),
            ("x4", vec![]),
        ],
    );
    let measures = vec![measure(AggregateFn::Min, Some("b"), "min"), measure(AggregateFn::Max, Some("b"), "max")];
    let all = aggregate(&db, &alice(), None, &query(&[], measures.clone())).unwrap();
    assert_eq!(all.groups, vec![group(vec![], vec![("min", Scalar::Bool(false)), ("max", Scalar::Bool(true))])]);
    let only_true = aggregate(&db, &alice(), Some(&expr(r#"{"b": {"_eq": true}}"#)), &query(&[], measures)).unwrap();
    assert_eq!(only_true.groups, vec![group(vec![], vec![("min", Scalar::Bool(true)), ("max", Scalar::Bool(true))])]);
    let grouped = aggregate(&db, &alice(), None, &query(&["b"], vec![count()])).unwrap();
    assert_eq!(
        grouped.groups,
        vec![
            group(vec![Scalar::Null], vec![("count", Scalar::Int(1))]),
            group(vec![Scalar::Bool(false)], vec![("count", Scalar::Int(1))]),
            group(vec![Scalar::Bool(true)], vec![("count", Scalar::Int(2))]),
        ]
    );
}

/// SQLite's `MIN` and `MAX` keep the first of two equal values, so the sign of a zero would depend on the
/// scan order: the aggregate gives `0.0` for a zero `min` or `max` of a real, never `-0.0`.
#[test]
fn a_zero_min_or_max_of_a_real_is_positive_zero() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(&db, vec![("x1", vec![("r", Scalar::Real(-0.0)), ("t", text("a"))]), ("x2", vec![("r", Scalar::Real(0.0)), ("t", text("b"))])]);
    let measures = vec![measure(AggregateFn::Min, Some("r"), "min"), measure(AggregateFn::Max, Some("r"), "max")];
    for grouping in [&[][..], &["t"][..]] {
        let result = aggregate(&db, &alice(), None, &query(grouping, measures.clone())).unwrap();
        for group in &result.groups {
            for name in ["min", "max"] {
                let Scalar::Real(value) = group.values[name] else { panic!("{name} is not a real: {group:?}") };
                assert!(value == 0.0 && value.is_sign_positive(), "{name} of {:?} is {value:?}", group.key);
            }
        }
    }
}

#[test]
fn numbers_follow_section_8_4() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(
        &db,
        vec![
            ("x1", vec![("n", Scalar::Int(1)), ("r", Scalar::Real(0.5)), ("d", Scalar::Int(-5))]),
            ("x2", vec![("n", Scalar::Int(2)), ("r", Scalar::Real(2.0)), ("d", Scalar::Int(7))]),
            ("x3", vec![("n", Scalar::Int(MAX_INT - 3))]),
            ("x4", vec![]),
        ],
    );
    let measures = vec![
        count(),
        measure(AggregateFn::Count, Some("n"), "counted"),
        measure(AggregateFn::Sum, Some("n"), "sum"),
        measure(AggregateFn::Avg, Some("n"), "avg"),
        measure(AggregateFn::Sum, Some("r"), "sumR"),
        measure(AggregateFn::Avg, Some("r"), "avgR"),
        measure(AggregateFn::Min, Some("r"), "minR"),
        measure(AggregateFn::Max, Some("d"), "maxD"),
    ];
    let result = aggregate(&db, &alice(), None, &query(&[], measures)).unwrap();
    // The int avg is the exact sum (MAX_INT) divided once by the count: not an average of rounded values.
    #[expect(clippy::cast_precision_loss, reason = "MAX_INT is exact in an f64")]
    let avg = MAX_INT as f64 / 3.0;
    assert_eq!(
        result.groups,
        vec![group(
            vec![],
            vec![
                ("count", Scalar::Int(4)),
                ("counted", Scalar::Int(3)),
                ("sum", Scalar::Int(MAX_INT)),
                ("avg", Scalar::Real(avg)),
                ("sumR", Scalar::Real(2.5)),
                ("avgR", Scalar::Real(1.25)),
                ("minR", Scalar::Real(0.5)),
                ("maxD", Scalar::Int(7)),
            ]
        )]
    );
}

#[test]
fn an_int_sum_outside_the_safe_range_is_an_overflow_that_names_the_measure() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(&db, vec![("x1", vec![("n", Scalar::Int(MAX_INT)), ("t", text("a"))]), ("x2", vec![("n", Scalar::Int(1)), ("t", text("b"))])]);
    let request = query(&[], vec![count(), measure(AggregateFn::Sum, Some("n"), "total")]);
    let refused = aggregate(&db, &alice(), None, &request).unwrap_err();
    assert_eq!(refused, QueryError::AggregateOverflow { measure: "total".into() });
    assert_eq!(refused.code(), "aggregate_overflow");
    // In groups each sum fits; the avg of the whole does not overflow.
    assert!(aggregate(&db, &alice(), None, &query(&["t"], request.measures.clone())).is_ok());
    assert!(aggregate(&db, &alice(), None, &query(&[], vec![measure(AggregateFn::Avg, Some("n"), "mean")])).is_ok());
    // Below the negative bound too.
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(&db, vec![("x1", vec![("n", Scalar::Int(-MAX_INT))]), ("x2", vec![("n", Scalar::Int(-1))])]);
    assert_eq!(aggregate(&db, &alice(), None, &request).unwrap_err(), QueryError::AggregateOverflow { measure: "total".into() });
}

#[test]
fn sqlite_integer_overflow_is_an_aggregate_overflow() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    // 1025 times MAX_INT passes i64: SQLite raises "integer overflow" for SUM and for the int avg form.
    let rows: Vec<(String, Vec<(&str, Scalar)>)> = (0..1025).map(|i| (format!("x{i:04}"), vec![("n", Scalar::Int(MAX_INT))])).collect();
    insert(&db, rows.iter().map(|(id, cells)| (id.as_str(), cells.clone())).collect());
    let refused = aggregate(&db, &alice(), None, &query(&[], vec![count(), measure(AggregateFn::Sum, Some("n"), "total")])).unwrap_err();
    assert_eq!(refused, QueryError::AggregateOverflow { measure: "total".into() });
    let refused = aggregate(&db, &alice(), None, &query(&[], vec![measure(AggregateFn::Avg, Some("n"), "mean")])).unwrap_err();
    assert_eq!(refused, QueryError::AggregateOverflow { measure: "mean".into() });
    // The other measures of the same rows are not an error.
    let fine = aggregate(&db, &alice(), None, &query(&[], vec![count(), measure(AggregateFn::Max, Some("n"), "top")])).unwrap();
    assert_eq!(fine.groups, vec![group(vec![], vec![("count", Scalar::Int(1025)), ("top", Scalar::Int(MAX_INT))])]);
}

/// An answer larger than `MAX_AGGREGATE_BYTES` (its groups as JSON) is refused with the code of
/// `too_many_groups`: a group for each row with the `max` of a long text. Under the cap it is answered.
#[test]
fn an_answer_over_the_byte_cap_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let long = "x".repeat(60_000);
    let rows: Vec<(String, Vec<(&str, Scalar)>)> =
        (0..20).map(|i| (format!("r{i:02}"), vec![("t", Scalar::Text(format!("{i:02}{long}")))])).collect();
    insert(&db, rows.iter().map(|(id, cells)| (id.as_str(), cells.clone())).collect());
    let request = query(&["id"], vec![measure(AggregateFn::Max, Some("t"), "last")]);
    let refused = aggregate(&db, &alice(), None, &request).unwrap_err();
    assert_eq!(refused, QueryError::AggregateTooLarge { limit: MAX_AGGREGATE_BYTES });
    assert_eq!(refused.code(), "too_many_groups");
    assert!(refused.to_string().contains("too large"), "{refused}");
    // Ten of them (about 600 000 bytes) are under the cap.
    let below_r10 = format!(r#"{{"id": {{"_lt": "{}"}}}}"#, test_id("r10"));
    let fewer = aggregate(&db, &alice(), Some(&expr(&below_r10)), &request).unwrap();
    assert_eq!(fewer.groups.len(), 10);
}

#[test]
fn more_than_max_groups_is_too_many_groups() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let rows: Vec<(String, Vec<(&str, Scalar)>)> =
        (0..=MAX_GROUPS).map(|i| (format!("x{i:04}"), vec![("n", Scalar::Int(i64::try_from(i).unwrap()))])).collect();
    insert(&db, rows.iter().map(|(id, cells)| (id.as_str(), cells.clone())).collect());
    let request = query(&["n"], vec![count()]);
    let refused = aggregate(&db, &alice(), None, &request).unwrap_err();
    assert_eq!(refused, QueryError::TooManyGroups { limit: 1_000 });
    assert_eq!(refused.code(), "too_many_groups");
    let fewer = aggregate(&db, &alice(), Some(&expr(r#"{"n": {"_gt": 0}}"#)), &request).unwrap();
    assert_eq!(fewer.groups.len(), MAX_GROUPS);
    assert_eq!(fewer.groups[0].key, vec![Scalar::Int(1)]);
    assert_eq!(fewer.groups[MAX_GROUPS - 1].key, vec![Scalar::Int(1_000)]);
}

#[test]
fn a_filter_on_a_field_with_a_read_rule_sees_null_where_it_is_hidden() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(
        &db,
        vec![
            // `e` is not null on x1 to x3, so the row rule `e _neq "draft"` is true for each user.
            ("x1", vec![("h", Scalar::Int(5)), ("n", Scalar::Int(1)), ("e", text("a"))]),
            ("x2", vec![("h", Scalar::Int(5)), ("n", Scalar::Int(10)), ("owner", text(&test_id("bob"))), ("e", text("a"))]),
            ("x3", vec![("n", Scalar::Int(100)), ("owner", text(&test_id("bob"))), ("e", text("a"))]),
            ("x4", vec![("h", Scalar::Int(7)), ("n", Scalar::Int(1_000)), ("owner", text(&test_id("bob"))), ("e", text("draft"))]),
            // `e` is null on x5: `e _neq "draft"` is unknown, so only its owner bob reads x5 (spec 3.1, section 4).
            ("x5", vec![("n", Scalar::Int(10_000)), ("owner", text(&test_id("bob")))]),
        ],
    );
    let request = query(&[], vec![count(), measure(AggregateFn::Sum, Some("n"), "sum")]);
    let is_five = expr(r#"{"h": {"_eq": 5}}"#);
    let is_null = expr(r#"{"h": {"_is_null": true}}"#);
    let values = |who: &User, filter: &Expr| aggregate(&db, who, Some(filter), &request).unwrap().groups[0].values.clone();
    let expect = |count: i64, sum: Option<i64>| -> BTreeMap<String, Scalar> {
        [("count".to_string(), Scalar::Int(count)), ("sum".to_string(), sum.map_or(Scalar::Null, Scalar::Int))].into()
    };
    // alice reads h of x1 only (her row); x4 is a draft of bob and x5 a row of bob with no `e`, which she cannot read.
    assert_eq!(values(&alice(), &is_five), expect(1, Some(1)));
    assert_eq!(values(&alice(), &is_null), expect(2, Some(110)));
    // bob reads h of x2, x3, x4 and x5.
    assert_eq!(values(&user("bob"), &is_five), expect(1, Some(10)));
    assert_eq!(values(&user("bob"), &is_null), expect(3, Some(10_101)));
    // carol reads no h, no draft and not x5.
    assert_eq!(values(&user("carol"), &is_five), expect(0, None));
    assert_eq!(values(&user("carol"), &is_null), expect(3, Some(111)));
}

#[test]
fn two_users_aggregate_exactly_the_rows_that_each_may_read() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    insert(
        &db,
        vec![
            ("x1", vec![("e", text("a")), ("n", Scalar::Int(1))]),
            ("x2", vec![("e", text("draft")), ("n", Scalar::Int(2))]),
            ("x3", vec![("e", text("draft")), ("n", Scalar::Int(4)), ("owner", text(&test_id("bob")))]),
            ("x4", vec![("e", text("B")), ("n", Scalar::Int(8)), ("owner", text(&test_id("bob")))]),
        ],
    );
    let request = query(&["owner"], vec![count(), measure(AggregateFn::Sum, Some("n"), "sum")]);
    let alice_groups = aggregate(&db, &alice(), None, &request).unwrap().groups;
    assert_eq!(
        alice_groups,
        vec![
            group(vec![text(&test_id("alice"))], vec![("count", Scalar::Int(2)), ("sum", Scalar::Int(3))]),
            group(vec![text(&test_id("bob"))], vec![("count", Scalar::Int(1)), ("sum", Scalar::Int(8))]),
        ]
    );
    let bob_groups = aggregate(&db, &user("bob"), None, &request).unwrap().groups;
    assert_eq!(
        bob_groups,
        vec![
            group(vec![text(&test_id("alice"))], vec![("count", Scalar::Int(1)), ("sum", Scalar::Int(1))]),
            group(vec![text(&test_id("bob"))], vec![("count", Scalar::Int(2)), ("sum", Scalar::Int(12))]),
        ]
    );
}

// ---- A dependent collection ----

fn notes() -> CollectionName {
    name("notes")
}

fn members() -> CollectionName {
    name("members")
}

fn row(cells: &[(&str, Value)]) -> Row {
    cells.iter().map(|(key, value)| (key.to_string(), value.clone())).collect()
}

fn tv(value: &str) -> Value {
    Value::Text(value.into())
}

#[test]
fn a_dependent_collection_aggregates_only_the_rows_that_its_rule_allows() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let projects = ["pa", "pb", "pc"].map(|id| Op::Insert { collection: name("projects"), row: row(&[("id", tv(&test_id(id)))]) });
    let member = |id: &str, project: &str, who: &str| Op::Insert {
        collection: members(),
        row: row(&[("id", tv(&test_id(id))), ("project", tv(&test_id(project))), ("user", tv(&test_id(who)))]),
    };
    let note = |id: &str, project: &str, size: i64| Op::Insert {
        collection: notes(),
        row: row(&[("id", tv(&test_id(id))), ("project", tv(&test_id(project))), ("size", Value::Int(size))]),
    };
    let mut ops: Vec<Op> = projects.into();
    ops.extend([member("m1", "pa", "alice"), member("m2", "pb", "alice"), member("m3", "pb", "bob")]);
    ops.extend([note("n1", "pa", 1), note("n2", "pa", 2), note("n3", "pb", 4), note("n4", "pc", 8)]);
    let seq = db.write(&alice(), ops).unwrap();
    let request = query(&["project"], vec![count(), measure(AggregateFn::Sum, Some("size"), "size")]);
    let alice_result = db.query_aggregate(&alice(), &notes(), None, &request).unwrap();
    assert_eq!(
        alice_result,
        AggregateSnapshot {
            groups: vec![
                group(vec![text(&test_id("pa"))], vec![("count", Scalar::Int(2)), ("size", Scalar::Int(3))]),
                group(vec![text(&test_id("pb"))], vec![("count", Scalar::Int(1)), ("size", Scalar::Int(4))]),
            ],
            seq,
        }
    );
    let bob_result = db.query_aggregate(&user("bob"), &notes(), None, &query(&[], request.measures.clone())).unwrap();
    assert_eq!(bob_result.groups, vec![group(vec![], vec![("count", Scalar::Int(1)), ("size", Scalar::Int(4))])]);
    let carol_result = db.query_aggregate(&user("carol"), &notes(), None, &request).unwrap();
    assert_eq!(carol_result.groups, vec![]);
}

// ---- Consistency: the groups and seq come from one read transaction ----

#[test]
fn the_groups_are_the_state_at_their_seq_while_a_writer_commits() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = alice();
    db.write(
        &alice,
        vec![
            Op::Insert { collection: name("projects"), row: row(&[("id", tv(&test_id("pa")))]) },
            Op::Insert { collection: name("projects"), row: row(&[("id", tv(&test_id("pb")))]) },
            Op::Insert {
                collection: members(),
                row: row(&[("id", tv(&test_id("m"))), ("project", tv(&test_id("pb"))), ("user", tv(&test_id("alice")))]),
            },
        ],
    )
    .unwrap();
    let base = db.seq().unwrap();
    // Commit base + k adds note k to the project of its parity and moves alice's member row there, so at
    // seq base + s alice reads the notes k <= s of the parity of s: their count and the sum of their sizes (k).
    let project = |k: u64| test_id(if k % 2 == 1 { "pa" } else { "pb" });
    let stop = AtomicBool::new(false);
    let request = query(&[], vec![count(), measure(AggregateFn::Sum, Some("size"), "size")]);
    let by_project = query(&["project"], vec![count()]);
    std::thread::scope(|scope| {
        let writer = ferrobase_spawn::spawn_scoped(scope, || {
            let mut k = 0_u64;
            while !stop.load(Ordering::Relaxed) && k < 5_000 {
                k += 1;
                let size = Value::Int(i64::try_from(k).unwrap());
                let ops = vec![
                    Op::Insert {
                        collection: notes(),
                        row: row(&[("id", tv(&test_id(&format!("n{k:05}")))), ("project", tv(&project(k))), ("size", size)]),
                    },
                    Op::Update { collection: members(), id: test_id("m").into(), set: row(&[("project", tv(&project(k)))]) },
                ];
                assert_eq!(db.write(&alice, ops).unwrap(), base + k);
            }
            k
        });
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..300 {
            let snapshot = db.query_aggregate(&alice, &notes(), None, &request).unwrap();
            let s = snapshot.seq - base;
            let parity: Vec<u64> = (1..=s).filter(|k| k % 2 == s % 2).collect();
            let sum = parity.iter().sum::<u64>();
            let expected_sum = if parity.is_empty() { Scalar::Null } else { Scalar::Int(i64::try_from(sum).unwrap()) };
            let expected = group(vec![], vec![("count", Scalar::Int(i64::try_from(parity.len()).unwrap())), ("size", expected_sum)]);
            assert_eq!(snapshot.groups, vec![expected], "seq {}", snapshot.seq);
            // The grouped form: one group, of the project of the parity, or none before the first note.
            let grouped = db.query_aggregate(&alice, &notes(), None, &by_project).unwrap();
            let s = grouped.seq - base;
            let n = (1..=s).filter(|k| k % 2 == s % 2).count();
            let expected: Vec<Group> =
                if n == 0 { vec![] } else { vec![group(vec![text(&project(s))], vec![("count", Scalar::Int(i64::try_from(n).unwrap()))])] };
            assert_eq!(grouped.groups, expected, "seq {}", grouped.seq);
            seen.insert(snapshot.seq);
            seen.insert(grouped.seq);
        }
        stop.store(true, Ordering::Relaxed);
        let commits = writer.join().unwrap();
        println!("consistency: 600 aggregates saw {} seqs during {commits} commits", seen.len());
    });
}
