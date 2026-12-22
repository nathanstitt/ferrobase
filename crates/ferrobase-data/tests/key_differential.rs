//! The differential of key reads (spec sections 9 and 12): random schemas, users, rows and value sets.
//!
//! For each case, a schema is made from random choices: the read rule of `items` (everyone, nobody, the
//! owner, or "public or the owner"), a field read rule on `secret` or none, and the key field (`id` or the
//! indexed relation `team`). Then, for each user:
//!
//! 1. `query_keys` equals the model: the rows of `Database::query` (the read rule and the field read rules,
//!    proved by the tests of parts 1a, 1b and 2a) whose key field is one of the values, in id order.
//! 2. After random commits, `query_keys_delta` from the `seq` of the first answer, applied to that answer
//!    (upsert `rows`, remove `deletes`), equals a fresh `query_keys` at the delta's `seq`.
//!
//! A second test runs the cases on a fixed seed and asserts that each shape occurs: answers and deltas
//! with rows, deltas with deletes, and an id that was deleted and made again in the set.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
};

use ferrobase_data::{CollectionName, Database, KeyField, Op, Options, PackageName, Resume, Row, RowId, Schema, User, Value, test_id};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestRunner},
};

use crate::support;

const USERS: [&str; 3] = ["alice", "bob", "carol"];
const OWNERS: [&str; 2] = ["alice", "bob"];
const TEAMS: [&str; 3] = ["t0", "t1", "t2"];
const IDS: usize = 8;

const ALL: &str = r#""create": {}, "update": {}, "delete": {}"#;

/// The read rules of `items` that a case can have.
const READ_RULES: [&str; 4] = [
    "{}",
    "null",
    r#"{ "owner": { "_eq": { "_user": "id" } } }"#,
    r#"{ "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] }"#,
];

#[derive(Debug, Clone)]
struct Shape {
    read_rule: usize,
    secret_rule: bool,
    /// The key field: `id` when false, `team` when true.
    by_team: bool,
}

fn shape() -> impl Strategy<Value = Shape> {
    (0..READ_RULES.len(), any::<bool>(), any::<bool>()).prop_map(|(read_rule, secret_rule, by_team)| Shape {
        read_rule,
        secret_rule,
        by_team,
    })
}

fn schema(shape: &Shape) -> Schema {
    let secret = if shape.secret_rule { r#", "read": { "owner": { "_eq": { "_user": "id" } } }"# } else { "" };
    let json = format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "teams": {{
                "fields": {{ "name": {{ "type": "text", "required": false }} }},
                "indexes": [],
                "rules": {{ "read": {{}}, {ALL} }}
            }},
            "items": {{
                "fields": {{
                    "owner": {{ "type": "text", "required": true }},
                    "private": {{ "type": "bool", "required": true }},
                    "secret": {{ "type": "int", "required": false{secret} }},
                    "team": {{ "type": "relation", "target": "teams", "onDelete": "setNull", "required": false }}
                }},
                "indexes": [{{ "fields": ["team"], "unique": false }}],
                "rules": {{ "read": {}, {ALL} }}
            }}
        }}
    }}"#,
        READ_RULES[shape.read_rule]
    );
    let mut schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), &json).unwrap();
    schema.validate().unwrap();
    schema
}

fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{short}")).unwrap()
}

fn user(short: &str) -> User {
    ferrobase_data::test_user(test_id(short), "member")
}

fn item_id(index: usize) -> String {
    test_id(&format!("i{index}"))
}

#[derive(Debug, Clone)]
enum Change {
    Insert { id: usize, owner: usize, private: bool, secret: Option<i64>, team: Option<usize> },
    Team { id: usize, team: Option<usize> },
    Private { id: usize, private: bool },
    Owner { id: usize, owner: usize },
    Secret { id: usize, secret: Option<i64> },
    Delete { id: usize },
}

fn change() -> impl Strategy<Value = Change> {
    let team = proptest::option::of(0..TEAMS.len());
    let secret = proptest::option::of(0i64..3);
    // Inserts and deletes weigh more, so that an id is often deleted and made again.
    prop_oneof![
        3 => (0..IDS, 0..OWNERS.len(), any::<bool>(), secret.clone(), team.clone())
            .prop_map(|(id, owner, private, secret, team)| Change::Insert { id, owner, private, secret, team }),
        2 => (0..IDS, team).prop_map(|(id, team)| Change::Team { id, team }),
        1 => (0..IDS, any::<bool>()).prop_map(|(id, private)| Change::Private { id, private }),
        1 => (0..IDS, 0..OWNERS.len()).prop_map(|(id, owner)| Change::Owner { id, owner }),
        1 => (0..IDS, secret).prop_map(|(id, secret)| Change::Secret { id, secret }),
        2 => (0..IDS).prop_map(|id| Change::Delete { id }),
    ]
}

fn op(change: &Change) -> Op {
    let team = |team: &Option<usize>| team.map_or(Value::Null, |team| Value::Text(test_id(TEAMS[team])));
    let secret = |secret: &Option<i64>| secret.map_or(Value::Null, Value::Int);
    let set = |id: &usize, field: &str, value: Value| Op::Update {
        collection: name("items"),
        id: RowId::from(item_id(*id)),
        set: [(field.to_string(), value)].into_iter().collect(),
    };
    match change {
        Change::Insert { id, owner, private, secret: s, team: t } => Op::Insert {
            collection: name("items"),
            row: [
                ("id", Value::Text(item_id(*id))),
                ("owner", Value::Text(test_id(OWNERS[*owner]))),
                ("private", Value::Bool(*private)),
                ("secret", secret(s)),
                ("team", team(t)),
            ]
            .into_iter()
            .map(|(field, value)| (field.to_string(), value))
            .collect(),
        },
        Change::Team { id, team: t } => set(id, "team", team(t)),
        Change::Private { id, private } => set(id, "private", Value::Bool(*private)),
        Change::Owner { id, owner } => set(id, "owner", Value::Text(test_id(OWNERS[*owner]))),
        Change::Secret { id, secret: s } => set(id, "secret", secret(s)),
        Change::Delete { id } => Op::Delete { collection: name("items"), id: RowId::from(item_id(*id)) },
    }
}

/// One item of the first state: owner, private, secret, team.
type Item = (usize, bool, Option<i64>, Option<usize>);

#[derive(Debug, Clone)]
struct Case {
    shape: Shape,
    /// The items of the first state, by index; `None`: no item of that id.
    before: Vec<Option<Item>>,
    /// Indexes into the candidate values (`candidates`).
    values: Vec<usize>,
    /// The commits after the first answers, one change each.
    after: Vec<Change>,
}

/// The values that a set can hold: every team and item id, an id with no row, and text that is not an id.
fn candidates() -> Vec<RowId> {
    let mut values: Vec<RowId> = TEAMS.iter().map(|team| RowId::from(test_id(team))).collect();
    values.extend((0..IDS).map(|index| RowId::from(item_id(index))));
    values.push(RowId::from(test_id("nothing")));
    values.push(RowId::from("' OR 1=1 --"));
    values
}

fn item() -> impl Strategy<Value = Option<Item>> {
    proptest::option::of((0..OWNERS.len(), any::<bool>(), proptest::option::of(0i64..3), proptest::option::of(0..TEAMS.len())))
}

fn case() -> impl Strategy<Value = Case> {
    (
        shape(),
        proptest::collection::vec(item(), IDS),
        proptest::collection::vec(0..candidates().len(), 0..10),
        proptest::collection::vec(change(), 0..24),
    )
        .prop_map(|(shape, before, values, after)| Case { shape, before, values, after })
}

/// What the cases covered.
#[derive(Default)]
struct Coverage {
    answers_with_rows: AtomicUsize,
    deltas_with_rows: AtomicUsize,
    deltas_with_deletes: AtomicUsize,
    made_again: AtomicUsize,
    /// A row of the first answer that is not in the fresh answer, while it still exists with the same key
    /// value: the read rule's result changed.
    rule_left: AtomicUsize,
}

/// The key value of the item `id` as stored now, read on the writer with no rule; `None` when the row is gone.
fn stored_key(db: &Database, field: &'static str, id: &str) -> Option<Option<String>> {
    let id = id.to_string();
    let text = match field {
        "id" => "SELECT \"id\" FROM \"demo_items\" WHERE \"id\" = ?1",
        "team" => "SELECT \"team\" FROM \"demo_items\" WHERE \"id\" = ?1",
        other => panic!("no key statement for {other}"),
    };
    db.with_writer(move |conn| {
        use rusqlite::OptionalExtension;
        conn.query_row(text, [id], |row| row.get::<_, Option<String>>(0)).optional().unwrap()
    })
    .unwrap()
}

fn id_of(row: &Row) -> String {
    match row.get("id") {
        Some(Value::Text(id)) => id.clone(),
        other => panic!("a row without a text id: {other:?}"),
    }
}

/// The model: the rows of `query` whose key field is one of `values`.
fn model(db: &Database, who: &User, field: &str, values: &[RowId]) -> Vec<Row> {
    let set: BTreeSet<&str> = values.iter().map(RowId::as_str).collect();
    let rows = db.query(who, &name("items"), None).unwrap().rows;
    rows.into_iter().filter(|row| matches!(row.get(field), Some(Value::Text(value)) if set.contains(value.as_str()))).collect()
}

fn run(case: &Case, coverage: &Coverage) -> Result<(), TestCaseError> {
    let count = |counter: &AtomicUsize, hit: bool| counter.fetch_add(usize::from(hit), Ordering::Relaxed);
    let dir = ferrobase_testlog::private_tempdir();
    let schema = schema(&case.shape);
    let db = Database::open(&dir.path().join("data"), schema.clone(), Options::default()).unwrap();
    let ddl = support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let writer = user("alice");
    let teams: Vec<Op> = TEAMS
        .iter()
        .map(|team| Op::Insert { collection: name("teams"), row: [("id".to_string(), Value::Text(test_id(team)))].into_iter().collect() })
        .collect();
    db.write(&writer, teams).unwrap();
    let first: Vec<Op> = case
        .before
        .iter()
        .enumerate()
        .filter_map(|(id, item)| item.map(|(owner, private, secret, team)| op(&Change::Insert { id, owner, private, secret, team })))
        .collect();
    db.write(&writer, first).unwrap();
    let field = if case.shape.by_team { "team" } else { "id" };
    let key: KeyField = db.schema().key_field(&name("items"), field).unwrap();
    let all = candidates();
    let values: Vec<RowId> = case.values.iter().map(|index| all[*index].clone()).collect();
    let mut held = Vec::new();
    for who in USERS.map(user) {
        let answer = db.query_keys(&who, &key, &values).unwrap();
        prop_assert_eq!(&answer.rows, &model(&db, &who, field, &values), "{}: the key read", who.id.as_str());
        prop_assert_eq!(answer.seq, db.seq().unwrap());
        count(&coverage.answers_with_rows, !answer.rows.is_empty());
        held.push((who, answer));
    }
    // The ids that a commit deleted and a later commit made again.
    let (mut deleted, mut again) = (BTreeSet::new(), BTreeSet::new());
    for change in &case.after {
        // A change that fails (an update of a missing row, an insert of a held id) changes nothing.
        let applied = db.write(&writer, vec![op(change)]).is_ok();
        match change {
            Change::Delete { id } if applied => {
                deleted.insert(item_id(*id));
            }
            Change::Insert { id, .. } if applied && deleted.contains(&item_id(*id)) => {
                again.insert(item_id(*id));
            }
            _ => {}
        }
    }
    for (who, answer) in held {
        let Resume::Delta(delta) = db.query_keys_delta(&who, &key, &values, answer.seq).unwrap() else {
            return Err(TestCaseError::fail(format!("a refusal for a since {} at or above the horizon", answer.seq)));
        };
        count(&coverage.deltas_with_rows, !delta.rows.is_empty());
        count(&coverage.deltas_with_deletes, !delta.deletes.is_empty());
        count(&coverage.made_again, delta.rows.iter().any(|row| again.contains(&id_of(row))));
        let upserts: BTreeSet<String> = delta.rows.iter().map(id_of).collect();
        let removed: BTreeSet<String> = delta.deletes.iter().map(|id| id.as_str().to_string()).collect();
        prop_assert!(upserts.is_disjoint(&removed), "an id is a row and a delete");
        let first_keys: Vec<(String, Option<String>)> = answer
            .rows
            .iter()
            .map(|row| {
                let key = match row.get(field) {
                    Some(Value::Text(value)) => Some(value.clone()),
                    _ => None,
                };
                (id_of(row), key)
            })
            .collect();
        let mut rows: BTreeMap<String, Row> = answer.rows.into_iter().map(|row| (id_of(&row), row)).collect();
        for row in delta.rows {
            rows.insert(id_of(&row), row);
        }
        for id in &removed {
            rows.remove(id);
        }
        let fresh = db.query_keys(&who, &key, &values).unwrap();
        prop_assert_eq!(delta.seq, fresh.seq);
        prop_assert_eq!(&fresh.rows, &model(&db, &who, field, &values), "{}: the key read after the commits", who.id.as_str());
        let expected: BTreeMap<String, Row> = fresh.rows.into_iter().map(|row| (id_of(&row), row)).collect();
        let rule_left =
            first_keys.iter().any(|(id, key)| !expected.contains_key(id) && stored_key(&db, field, id).is_some_and(|now| &now == key));
        count(&coverage.rule_left, rule_left);
        prop_assert_eq!(rows, expected, "{}: the delta applied", who.id.as_str());
    }
    Ok(())
}

const CASES: u32 = 300;

#[test]
fn a_key_read_equals_the_model_and_its_delta_applied_equals_a_fresh_key_read() {
    let config = Config {
        cases: CASES,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    let coverage = Coverage::default();
    TestRunner::new(config).run(&case(), |case| run(&case, &coverage)).unwrap();
}

/// Each shape occurs in the generated cases. A fixed seed, so that a count of zero is a defect of the strategy
/// and never a chance of one run.
#[test]
fn the_strategy_reaches_every_shape_on_a_fixed_seed() {
    let config = Config { cases: CASES, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
    let mut runner =
        TestRunner::new_with_rng(config, proptest::test_runner::TestRng::deterministic_rng(proptest::test_runner::RngAlgorithm::ChaCha));
    let coverage = Coverage::default();
    runner.run(&case(), |case| run(&case, &coverage)).unwrap();
    let load = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
    let counts = [
        ("answers with rows", load(&coverage.answers_with_rows)),
        ("deltas with rows", load(&coverage.deltas_with_rows)),
        ("deltas with deletes", load(&coverage.deltas_with_deletes)),
        ("ids deleted and made again in a delta", load(&coverage.made_again)),
        ("rows that left the answer by the read rule with the same key value", load(&coverage.rule_left)),
    ];
    println!("coverage: {counts:?}");
    assert!(counts.iter().all(|(_, count)| *count > 0), "a shape never occurred: {counts:?}");
}
