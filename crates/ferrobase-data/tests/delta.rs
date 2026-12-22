//! The delta of a reconnect (spec section 8): `Database::query_delta` and `Database::query_window_delta`.
//!
//! The property: for any history and any `since = N` at or above the horizon, when the database answers
//! with a delta, the rows that a client held at N for the subscription, with the delta applied (upsert
//! `rows`, remove `deletes`), equal a fresh snapshot of the subscription at the delta's `seq`. The delta
//! has no row that the user may not read now and no field that the user may not read.
use crate::support;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
};

use ferrobase_data::{
    Clock, CollectionName, Database, Delta, Direction, Expr, MAX_DELTA_ENTRIES, MAX_SNAPSHOT_ROWS, Nulls, Op, Options, OrderTerm,
    PackageName, QueryError, Resume, ResumeRefusal, Row, RowId, RowLimits, Scalar, Schema, User, Value, Window, WindowEnd, test_id,
};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, TestRunner},
};

const ALL: &str = r#""create": {}, "update": {}, "delete": {}"#;

/// `items`: readable when not private or owned by the user; `secret` is readable by the row's owner.
/// `deps` is dependent: readable when an `items` row with the id in `item` exists. `closed` has no read rule.
fn schema_json() -> String {
    format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "items": {{
                "fields": {{
                    "title": {{ "type": "text", "required": false }},
                    "rank": {{ "type": "int", "required": false }},
                    "owner": {{ "type": "text", "required": true }},
                    "private": {{ "type": "bool", "required": true }},
                    "secret": {{ "type": "int", "required": false, "read": {{ "owner": {{ "_eq": {{ "_user": "id" }} }} }} }}
                }},
                "indexes": [],
                "rules": {{
                    "read": {{ "_or": [{{ "private": {{ "_eq": false }} }}, {{ "owner": {{ "_eq": {{ "_user": "id" }} }} }}] }},
                    {ALL}
                }}
            }},
            "deps": {{
                "fields": {{ "item": {{ "type": "text", "required": true }} }},
                "indexes": [],
                "rules": {{
                    "read": {{ "_exists": {{ "_collection": "items", "_on": {{ "id": {{ "_field": "item" }} }} }} }},
                    {ALL}
                }}
            }},
            "closed": {{
                "fields": {{ "title": {{ "type": "text", "required": false }} }},
                "indexes": [],
                "rules": {{ "read": null, {ALL} }}
            }}
        }}
    }}"#
    )
}

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), &schema_json()).unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

fn items() -> CollectionName {
    name("items")
}

fn user(id: &str) -> User {
    ferrobase_data::test_user(id, "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

#[derive(Default)]
struct TestClock(Arc<AtomicI64>);

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    /// No test of this file runs the job runner, so nothing waits on this clock: a wait never ends.
    fn sleep_until(&self, _at_ms: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(std::future::pending())
    }
}

fn open_with(dir: &Path, options: Options) -> Database {
    let db = Database::open(&dir.join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn open(dir: &Path) -> Database {
    open_with(dir, Options::default())
}

/// A test clock that starts at `start` ms, shared with the database.
fn open_clocked(dir: &Path, start: i64) -> (Database, Arc<AtomicI64>) {
    let time = Arc::new(AtomicI64::new(start));
    let db = open_with(dir, Options { clock: Arc::new(TestClock(time.clone())), ..Options::default() });
    (db, time)
}

fn item(id: &str, title: Option<&str>, owner: &str, private: bool, secret: Option<i64>) -> Op {
    let row: Row = [
        ("id", text(id)),
        ("title", title.map_or(Value::Null, text)),
        ("owner", text(owner)),
        ("private", Value::Bool(private)),
        ("secret", secret.map_or(Value::Null, Value::Int)),
    ]
    .into_iter()
    .map(|(field, value)| (field.to_string(), value))
    .collect();
    Op::Insert { collection: items(), row }
}

fn set(id: &str, fields: &[(&str, Value)]) -> Op {
    Op::Update { collection: items(), id: id.into(), set: fields.iter().map(|(field, value)| (field.to_string(), value.clone())).collect() }
}

fn delete(id: &str) -> Op {
    Op::Delete { collection: items(), id: id.into() }
}

fn delta(resume: Resume) -> Delta {
    match resume {
        Resume::Delta(delta) => delta,
        Resume::Refused(refusal) => panic!("refused: {refusal:?}"),
    }
}

fn ids(rows: &[Row]) -> Vec<String> {
    rows.iter().map(id_of).collect()
}

fn id_of(row: &Row) -> String {
    match row.get("id") {
        Some(Value::Text(id)) => id.clone(),
        other => panic!("a row with the id {other:?}"),
    }
}

fn deleted(delta: &Delta) -> Vec<String> {
    delta.deletes.iter().map(|id| id.as_str().to_string()).collect()
}

fn asc_last(field: &str) -> OrderTerm {
    OrderTerm { field: field.into(), direction: Direction::Asc, nulls: Nulls::Last }
}

// ---- The rules of the delta ----

#[test]
fn the_constant_is_10000() {
    assert_eq!(MAX_DELTA_ENTRIES, 10_000);
}

#[test]
fn a_delta_holds_the_changed_rows_that_match_and_deletes_for_the_changed_rows_that_do_not_and_for_tombstones() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    db.write(
        &alice,
        vec![
            item(&test_id("a"), Some("x"), &test_id("alice"), false, Some(1)),
            item(&test_id("b"), Some("y"), &test_id("bob"), false, None),
            item(&test_id("c"), None, &test_id("bob"), false, None),
        ],
    )
    .unwrap();
    let n = db.seq().unwrap();
    // After N: a changes, b becomes private (alice cannot read it now), c is deleted, d is new, e is new and private to bob.
    db.write(
        &alice,
        vec![set(&test_id("a"), &[("title", text("x2"))]), set(&test_id("b"), &[("private", Value::Bool(true))]), delete(&test_id("c"))],
    )
    .unwrap();
    db.write(
        &alice,
        vec![
            item(&test_id("d"), Some("z"), &test_id("alice"), false, None),
            item(&test_id("e"), Some("hidden"), &test_id("bob"), true, Some(9)),
        ],
    )
    .unwrap();
    let delta = delta(db.query_delta(&alice, &items(), None, n).unwrap());
    assert_eq!(delta.seq, db.seq().unwrap());
    assert_eq!(ids(&delta.rows), [test_id("a"), test_id("d")], "the changed rows that match, in id order");
    assert_eq!(deleted(&delta), [test_id("b"), test_id("c"), test_id("e")], "the changed rows that do not match now, and the tombstone");
    let snapshot = db.query(&alice, &items(), None).unwrap();
    let expected: Vec<Row> = snapshot.rows.into_iter().filter(|row| [test_id("a"), test_id("d")].contains(&id_of(row))).collect();
    assert_eq!(delta.rows, expected, "each row is projected as in a snapshot");
}

#[test]
fn a_row_that_the_user_cannot_read_is_a_delete_with_its_id_only_and_a_hidden_field_is_absent() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let (alice, bob) = (user(&test_id("alice")), user(&test_id("bob")));
    db.write(&bob, vec![item(&test_id("b1"), Some("public"), &test_id("bob"), false, Some(42))]).unwrap();
    let n = db.seq().unwrap();
    db.write(
        &bob,
        vec![item(&test_id("b2"), Some("private"), &test_id("bob"), true, Some(7)), set(&test_id("b1"), &[("secret", Value::Int(43))])],
    )
    .unwrap();
    let delta = delta(db.query_delta(&alice, &items(), None, n).unwrap());
    assert_eq!(deleted(&delta), [test_id("b2")]);
    assert_eq!(ids(&delta.rows), [test_id("b1")], "a write of a hidden field sends the row again");
    assert!(!delta.rows[0].contains_key("secret"), "the hidden field is absent: {:?}", delta.rows[0]);
    let own = delta_of(&db, &bob, n);
    assert_eq!(own.rows[0]["secret"], Value::Int(43), "the owner reads it");
    assert_eq!(own.rows[1]["secret"], Value::Int(7));
}

fn delta_of(db: &Database, who: &User, since: u64) -> Delta {
    delta(db.query_delta(who, &items(), None, since).unwrap())
}

#[test]
fn a_deleted_and_made_again_id_is_in_rows_and_not_in_deletes() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    db.write(&alice, vec![item(&test_id("x"), Some("1"), &test_id("alice"), false, None)]).unwrap();
    let n = db.seq().unwrap();
    db.write(&alice, vec![delete(&test_id("x"))]).unwrap();
    db.write(&alice, vec![item(&test_id("x"), Some("2"), &test_id("alice"), false, None)]).unwrap();
    // And a delete then an insert of one id in one batch.
    db.write(&alice, vec![item(&test_id("y"), Some("1"), &test_id("alice"), false, None)]).unwrap();
    let m = db.seq().unwrap();
    db.write(&alice, vec![delete(&test_id("y")), item(&test_id("y"), Some("2"), &test_id("alice"), false, None)]).unwrap();
    let from_n = delta_of(&db, &alice, n);
    assert_eq!(ids(&from_n.rows), [test_id("x"), test_id("y")]);
    assert!(from_n.deletes.is_empty(), "{:?}", from_n.deletes);
    assert_eq!(from_n.rows[0]["title"], text("2"));
    let from_m = delta_of(&db, &alice, m);
    assert_eq!((ids(&from_m.rows), deleted(&from_m)), (vec![test_id("y")], Vec::<String>::new()));
}

#[test]
fn a_filter_and_a_window_make_a_row_that_leaves_them_a_delete_and_a_row_that_enters_them_a_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    db.write(
        &alice,
        vec![
            item(&test_id("a"), Some("a"), &test_id("alice"), false, None),
            item(&test_id("b"), Some("b"), &test_id("alice"), false, None),
            item(&test_id("d"), Some("d"), &test_id("alice"), false, None),
        ],
    )
    .unwrap();
    let n = db.seq().unwrap();
    // a moves out of the window (to "e"), d moves in (to "c"), b changes inside.
    db.write(
        &alice,
        vec![
            set(&test_id("a"), &[("title", text("e"))]),
            set(&test_id("d"), &[("title", text("c"))]),
            set(&test_id("b"), &[("rank", Value::Int(1))]),
        ],
    )
    .unwrap();
    let window = Window { order: vec![asc_last("title")], end: WindowEnd::Until(Scalar::Text("c".into())) };
    let windowed = delta(db.query_window_delta(&alice, &items(), None, &window, n).unwrap());
    assert_eq!((ids(&windowed.rows), deleted(&windowed)), (vec![test_id("b"), test_id("d")], vec![test_id("a")]));
    // A filter: title is not "e".
    let filter: Expr = serde_json::from_str(r#"{"title": {"_neq": "e"}}"#).unwrap();
    let filtered = delta(db.query_delta(&alice, &items(), Some(&filter), n).unwrap());
    assert_eq!((ids(&filtered.rows), deleted(&filtered)), (vec![test_id("b"), test_id("d")], vec![test_id("a")]));
    // An open window is the filter alone.
    let open = Window { order: vec![asc_last("title")], end: WindowEnd::Open };
    let all = delta(db.query_window_delta(&alice, &items(), None, &open, n).unwrap());
    assert_eq!((ids(&all.rows), deleted(&all)), (vec![test_id("a"), test_id("b"), test_id("d")], Vec::<String>::new()));
}

/// The `__visible` column of a changed row is NULL when its condition is unknown: the row does not match, so
/// it is an id in `deletes` and no field of it is sent (spec 3.2).
#[test]
fn a_changed_row_whose_condition_is_unknown_is_not_visible() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    db.write(
        &alice,
        vec![
            item(&test_id("a"), Some("y"), &test_id("alice"), false, None),
            item(&test_id("b"), Some("y"), &test_id("alice"), false, None),
        ],
    )
    .unwrap();
    let n = db.seq().unwrap();
    db.write(&alice, vec![set(&test_id("a"), &[("title", Value::Null)]), set(&test_id("b"), &[("rank", Value::Int(1))])]).unwrap();
    let not_x = Expr::Not(Box::new(Expr::Eq(Box::new(Expr::Field("title".into())), Box::new(Expr::Value(Scalar::Text("x".into()))))));
    let changed = delta(db.query_delta(&alice, &items(), Some(&not_x), n).unwrap());
    assert_eq!(ids(&changed.rows), [test_id("b")], "the row whose title is null does not match");
    assert_eq!(deleted(&changed), [test_id("a")], "its id is in the deletes");
}

#[test]
fn a_window_on_a_bool_first_term_takes_a_delta_with_its_range() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    db.write(
        &alice,
        vec![item(&test_id("a"), None, &test_id("alice"), false, None), item(&test_id("b"), None, &test_id("alice"), true, None)],
    )
    .unwrap();
    let n = db.seq().unwrap();
    db.write(&alice, vec![set(&test_id("a"), &[("private", Value::Bool(true))]), set(&test_id("b"), &[("private", Value::Bool(false))])])
        .unwrap();
    let window = Window { order: vec![asc_last("private")], end: WindowEnd::Until(Scalar::Bool(false)) };
    let windowed = delta(db.query_window_delta(&alice, &items(), None, &window, n).unwrap());
    assert_eq!((ids(&windowed.rows), deleted(&windowed)), (vec![test_id("b")], vec![test_id("a")]));
}

#[test]
fn a_collection_without_a_read_rule_gives_only_deletes() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    db.write(&alice, vec![Op::Insert { collection: name("closed"), row: [("id".to_string(), text(&test_id("k")))].into_iter().collect() }])
        .unwrap();
    let delta = delta(db.query_delta(&alice, &name("closed"), None, 0).unwrap());
    assert_eq!((delta.rows.len(), deleted(&delta)), (0, vec![test_id("k")]));
}

#[test]
fn a_since_equal_to_the_current_number_gives_an_empty_delta_at_that_number() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    db.write(&alice, vec![item(&test_id("a"), None, &test_id("alice"), false, None)]).unwrap(); // seq 1
    db.write(&alice, vec![delete(&test_id("a"))]).unwrap(); // seq 2
    let delta = delta_of(&db, &alice, 2);
    assert_eq!((delta.rows.len(), delta.deletes.len(), delta.seq), (0, 0, 2));
}

#[test]
fn a_filter_or_a_window_that_the_checks_refuse_is_an_error_and_not_a_refusal() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    let bad: Expr = serde_json::from_str(r#"{"nope": {"_eq": 1}}"#).unwrap();
    assert!(matches!(db.query_delta(&alice, &items(), Some(&bad), 0), Err(QueryError::InvalidExpression(_))));
    let wrong = Window { order: vec![asc_last("title")], end: WindowEnd::Until(Scalar::Int(3)) };
    assert!(matches!(db.query_window_delta(&alice, &items(), None, &wrong, 0), Err(QueryError::InvalidOrder(_))));
    assert!(matches!(db.query_delta(&alice, &name("nope"), None, 0), Err(QueryError::UnknownCollection(_))));
}

// ---- The refusals: each gives a snapshot on the wire ----

const DAY_MS: i64 = 24 * 3600 * 1000;

#[test]
fn a_since_below_the_horizon_after_a_trim_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, time) = open_clocked(dir.path(), 10 * DAY_MS);
    let alice = user(&test_id("alice"));
    db.write(
        &alice,
        vec![item(&test_id("a"), None, &test_id("alice"), false, None), item(&test_id("b"), None, &test_id("alice"), false, None)],
    )
    .unwrap();
    db.write(&alice, vec![delete(&test_id("a"))]).unwrap(); // seq 2: a tombstone at day 10
    time.store(20 * DAY_MS, Ordering::SeqCst);
    assert_eq!(db.trim_now().unwrap().horizon, 2);
    assert_eq!(db.query_delta(&alice, &items(), None, 1).unwrap(), Resume::Refused(ResumeRefusal::BelowHorizon));
    assert_eq!(db.query_delta(&alice, &items(), None, 0).unwrap(), Resume::Refused(ResumeRefusal::BelowHorizon));
    let at_horizon = delta(db.query_delta(&alice, &items(), None, 2).unwrap());
    assert_eq!((at_horizon.rows.len(), at_horizon.deletes.len(), at_horizon.seq), (0, 0, 2));
}

#[test]
fn a_since_above_the_current_number_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    db.write(&alice, vec![item(&test_id("a"), None, &test_id("alice"), false, None)]).unwrap();
    assert_eq!(db.query_delta(&alice, &items(), None, 2).unwrap(), Resume::Refused(ResumeRefusal::AboveSeq));
    assert_eq!(db.query_delta(&alice, &items(), None, u64::MAX).unwrap(), Resume::Refused(ResumeRefusal::AboveSeq));
    assert!(matches!(db.query_delta(&alice, &items(), None, 1).unwrap(), Resume::Delta(_)));
}

#[test]
fn a_collection_whose_read_rule_has_exists_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    assert_eq!(db.query_delta(&user(&test_id("alice")), &name("deps"), None, 0).unwrap(), Resume::Refused(ResumeRefusal::Dependent));
    let window = Window { order: vec![asc_last("item")], end: WindowEnd::Open };
    assert_eq!(
        db.query_window_delta(&user(&test_id("alice")), &name("deps"), None, &window, 0).unwrap(),
        Resume::Refused(ResumeRefusal::Dependent)
    );
}

fn many(from: usize, count: usize) -> Vec<Op> {
    (from..from + count).map(|i| item(&test_id(&format!("m{i:05}")), None, &test_id("alice"), false, None)).collect()
}

/// `Options::row_limits` sets the limits of a database: a test server's are small. The default is the spec's.
#[test]
fn the_row_limits_of_the_options_bound_the_delta_and_the_snapshot() {
    assert_eq!(RowLimits::default(), RowLimits { snapshot_rows: MAX_SNAPSHOT_ROWS, delta_entries: MAX_DELTA_ENTRIES });
    let dir = ferrobase_testlog::private_tempdir();
    let db = open_with(dir.path(), Options { row_limits: RowLimits { snapshot_rows: 4, delta_entries: 2 }, ..Options::default() });
    assert_eq!(db.row_limits(), RowLimits { snapshot_rows: 4, delta_entries: 2 });
    let alice = user(&test_id("alice"));
    db.write(&alice, many(0, 2)).unwrap(); // seq 1
    assert_eq!(delta_of(&db, &alice, 0).rows.len(), 2);
    db.write(&alice, many(2, 2)).unwrap(); // seq 2
    assert_eq!(db.query_delta(&alice, &items(), None, 0).unwrap(), Resume::Refused(ResumeRefusal::TooLarge));
    assert_eq!(db.query(&alice, &items(), None).unwrap().rows.len(), 4);
    db.write(&alice, many(4, 1)).unwrap(); // seq 3
    assert_eq!(db.query(&alice, &items(), None).unwrap_err(), QueryError::TooManyRows { limit: 4 });
    let ordered = db.query_ordered(&alice, &items(), None, &[asc_last("id")], &ferrobase_data::Extent::All);
    assert_eq!(ordered.unwrap_err(), QueryError::TooManyRows { limit: 4 });
}

/// Final review of 4e, M5: a row limit is from 1 to the limit of the spec. `RowLimits::new` refuses 0 and a value above
/// 10 000 with `row_limits_invalid`, and so does `Database::open` for the same values in `Options`. The twin: 1 and
/// 10 000 are accepted.
#[test]
fn a_row_limit_is_from_1_to_the_limit_of_the_spec() {
    for (snapshot_rows, delta_entries) in [(0, 5), (5, 0), (MAX_SNAPSHOT_ROWS + 1, 5), (5, MAX_DELTA_ENTRIES + 1), (usize::MAX, usize::MAX)]
    {
        let error = RowLimits::new(snapshot_rows, delta_entries).unwrap_err();
        assert!(error.to_string().starts_with("row_limits_invalid: "), "{error}");
        let dir = ferrobase_testlog::private_tempdir();
        let options = Options { row_limits: RowLimits { snapshot_rows, delta_entries }, ..Options::default() };
        let opened = Database::open(&dir.path().join("data"), schema(), options);
        let error = opened.err().unwrap_or_else(|| panic!("({snapshot_rows}, {delta_entries}) opened"));
        assert!(error.to_string().starts_with("row_limits_invalid: "), "{error}");
        assert!(!dir.path().join("data").exists(), "a refused open makes no data directory");
    }
    assert_eq!(RowLimits::new(1, 1).unwrap(), RowLimits { snapshot_rows: 1, delta_entries: 1 });
    assert_eq!(RowLimits::new(MAX_SNAPSHOT_ROWS, MAX_DELTA_ENTRIES).unwrap(), RowLimits::default());
}

/// The reads ask for one row more than the limit: the largest limit reads every row.
#[test]
fn the_largest_row_limits_read_every_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let db =
        open_with(dir.path(), Options { row_limits: RowLimits::new(MAX_SNAPSHOT_ROWS, MAX_DELTA_ENTRIES).unwrap(), ..Options::default() });
    let alice = user(&test_id("alice"));
    db.write(&alice, many(0, 3)).unwrap(); // seq 1
    db.write(&alice, vec![delete(&test_id("m00000"))]).unwrap(); // seq 2
    assert_eq!(db.query(&alice, &items(), None).unwrap().rows.len(), 2);
    let ordered = db.query_ordered(&alice, &items(), None, &[asc_last("id")], &ferrobase_data::Extent::All);
    assert_eq!(ordered.unwrap().rows.len(), 2);
    let delta = delta_of(&db, &alice, 0);
    assert_eq!((delta.rows.len(), delta.deletes.len()), (2, 1));
}

#[test]
fn a_delta_of_more_than_10000_entries_is_refused_and_10000_is_not() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    db.write(&alice, many(0, MAX_DELTA_ENTRIES)).unwrap(); // seq 1
    assert_eq!(delta_of(&db, &alice, 0).rows.len(), MAX_DELTA_ENTRIES);
    db.write(&alice, vec![delete(&test_id("m00000"))]).unwrap(); // seq 2: 9 999 rows and 1 tombstone
    let full = delta_of(&db, &alice, 0);
    assert_eq!((full.rows.len(), full.deletes.len()), (MAX_DELTA_ENTRIES - 1, 1));
    db.write(&alice, many(MAX_DELTA_ENTRIES, 1)).unwrap(); // seq 3: 10 000 rows and 1 tombstone
    assert_eq!(db.query_delta(&alice, &items(), None, 0).unwrap(), Resume::Refused(ResumeRefusal::TooLarge));
    let recent = delta_of(&db, &alice, 1);
    assert_eq!((recent.rows.len(), recent.deletes.len()), (1, 1));
    // Tombstones alone: 10 001 of them.
    db.write(&alice, (1..MAX_DELTA_ENTRIES + 1).map(|i| delete(&test_id(&format!("m{i:05}")))).collect()).unwrap(); // seq 4
    assert_eq!(
        db.query_delta(&alice, &items(), None, 3).unwrap(),
        Resume::Delta(Delta { rows: Vec::new(), deletes: deletes_of(1, MAX_DELTA_ENTRIES), seq: 4, nodes: Vec::new() })
    );
    db.write(&alice, vec![item(&test_id("z"), None, &test_id("alice"), false, None)]).unwrap(); // seq 5
    db.write(&alice, vec![delete(&test_id("z"))]).unwrap(); // seq 6: one more tombstone
    assert_eq!(db.query_delta(&alice, &items(), None, 3).unwrap(), Resume::Refused(ResumeRefusal::TooLarge));
}

fn deletes_of(from: usize, count: usize) -> Vec<RowId> {
    (from..from + count).map(|i| RowId::from(test_id(&format!("m{i:05}")))).collect()
}

// ---- One read transaction ----

/// Commit k (1..) inserts `n{k}` and deletes `n{k-1}`. So the state at seq s holds `n{s}` alone, and a
/// delta from 0 at seq s has the row `n{s}` and the deletes `n1` to `n{s-1}`.
#[test]
fn the_rows_the_deletes_and_the_seq_of_a_delta_come_from_one_read_transaction_while_a_writer_commits() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let alice = user(&test_id("alice"));
    let key = |k: u64| test_id(&format!("n{k:05}"));
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let writer = ferrobase_spawn::spawn_scoped(scope, || {
            let mut k = 0;
            while !stop.load(Ordering::Relaxed) && k < 3_000 {
                k += 1;
                let mut ops = vec![item(&key(k), Some(&k.to_string()), &test_id("alice"), false, None)];
                if k > 1 {
                    ops.push(delete(&key(k - 1)));
                }
                db.write(&alice, ops).unwrap();
            }
            k
        });
        let mut checked = 0;
        let mut seen = BTreeSet::new();
        while !writer.is_finished() {
            let delta = delta(db.query_delta(&alice, &items(), None, 0).unwrap());
            let s = delta.seq;
            seen.insert(s);
            if s == 0 {
                assert!(delta.rows.is_empty() && delta.deletes.is_empty());
                continue;
            }
            assert_eq!(ids(&delta.rows), [key(s)], "seq {s}");
            assert_eq!(delta.rows[0]["title"], text(&s.to_string()));
            let expected: Vec<String> = (1..s).map(key).collect();
            assert_eq!(deleted(&delta), expected, "seq {s}");
            checked += 1;
        }
        stop.store(true, Ordering::Relaxed);
        let commits = writer.join().unwrap();
        assert!(checked > 0 && seen.len() > 1, "the test read {checked} deltas at {} numbers of {commits} commits", seen.len());
    });
}

// ---- The property ----

const TITLES: [&str; 4] = ["a", "b", "c", "d"];
/// The names of the owners; their ids are `test_id` of the names.
const OWNERS: [&str; 2] = ["alice", "bob"];
const IDS: usize = 8;

#[derive(Debug, Clone)]
enum Change {
    Insert { id: usize, title: Option<usize>, owner: usize, private: bool, secret: Option<i64> },
    Title { id: usize, title: Option<usize> },
    Private { id: usize, private: bool },
    Owner { id: usize, owner: usize },
    Secret { id: usize, secret: Option<i64> },
    Delete { id: usize },
}

fn change() -> impl Strategy<Value = Change> {
    let title = proptest::option::of(0..TITLES.len());
    let secret = proptest::option::of(0i64..4);
    prop_oneof![
        (0..IDS, title.clone(), 0..OWNERS.len(), any::<bool>(), secret.clone())
            .prop_map(|(id, title, owner, private, secret)| Change::Insert { id, title, owner, private, secret }),
        (0..IDS, title).prop_map(|(id, title)| Change::Title { id, title }),
        (0..IDS, any::<bool>()).prop_map(|(id, private)| Change::Private { id, private }),
        (0..IDS, 0..OWNERS.len()).prop_map(|(id, owner)| Change::Owner { id, owner }),
        (0..IDS, secret).prop_map(|(id, secret)| Change::Secret { id, secret }),
        (0..IDS).prop_map(|id| Change::Delete { id }),
    ]
}

fn op(change: &Change) -> Op {
    let id = |id: &usize| test_id(&format!("p{id}"));
    let title = |title: &Option<usize>| title.map_or(Value::Null, |t| text(TITLES[t]));
    match change {
        Change::Insert { id: i, title: t, owner, private, secret } => {
            item(&id(i), t.map(|t| TITLES[t]), &test_id(OWNERS[*owner]), *private, *secret)
        }
        Change::Title { id: i, title: t } => set(&id(i), &[("title", title(t))]),
        Change::Private { id: i, private } => set(&id(i), &[("private", Value::Bool(*private))]),
        Change::Owner { id: i, owner } => set(&id(i), &[("owner", text(&test_id(OWNERS[*owner])))]),
        Change::Secret { id: i, secret } => set(&id(i), &[("secret", secret.map_or(Value::Null, Value::Int))]),
        Change::Delete { id: i } => delete(&id(i)),
    }
}

/// A subscription of `items`: a filter, and a window (an order with an end value) or none.
#[derive(Debug, Clone)]
struct Subscription {
    filter: Option<serde_json::Value>,
    window: Option<Window>,
}

fn subscription() -> impl Strategy<Value = Subscription> {
    let filter = prop_oneof![
        Just(None),
        Just(Some(serde_json::json!({"title": {"_neq": "b"}}))),
        Just(Some(serde_json::json!({"private": {"_eq": false}}))),
        // A filter on the hidden field: it sees null where the field is hidden.
        Just(Some(serde_json::json!({"secret": {"_neq": 1}}))),
    ];
    let end = prop_oneof![
        Just(WindowEnd::Open),
        Just(WindowEnd::Until(Scalar::Null)),
        (0..TITLES.len()).prop_map(|t| WindowEnd::Until(Scalar::Text(TITLES[t].into()))),
    ];
    let secret_end =
        prop_oneof![Just(WindowEnd::Open), Just(WindowEnd::Until(Scalar::Null)), (0i64..4).prop_map(|v| WindowEnd::Until(Scalar::Int(v)))];
    let direction = prop_oneof![Just(Direction::Asc), Just(Direction::Desc)];
    let nulls = prop_oneof![Just(Nulls::First), Just(Nulls::Last)];
    let window = prop_oneof![
        Just(None),
        (end, direction.clone(), nulls.clone())
            .prop_map(|(end, direction, nulls)| Some(Window { order: vec![OrderTerm { field: "title".into(), direction, nulls }], end })),
        // A window on the hidden field: its range reads the masked value.
        (secret_end, direction, nulls)
            .prop_map(|(end, direction, nulls)| Some(Window { order: vec![OrderTerm { field: "secret".into(), direction, nulls }], end })),
    ];
    (filter, window).prop_map(|(filter, window)| Subscription { filter, window })
}

#[derive(Debug, Clone)]
struct Case {
    before: Vec<Vec<Change>>,
    subscriptions: Vec<Subscription>,
    after: Vec<Vec<Change>>,
}

fn batch() -> impl Strategy<Value = Vec<Change>> {
    proptest::collection::vec(change(), 1..4)
}

fn case() -> impl Strategy<Value = Case> {
    (proptest::collection::vec(batch(), 0..6), proptest::collection::vec(subscription(), 1..4), proptest::collection::vec(batch(), 0..8))
        .prop_map(|(before, subscriptions, after)| Case { before, subscriptions, after })
}

/// The rows of the subscription for `who` now, by id.
fn snapshot(db: &Database, who: &User, subscription: &Subscription) -> (BTreeMap<String, Row>, u64) {
    let filter: Option<Expr> = subscription.filter.clone().map(|filter| serde_json::from_value(filter).unwrap());
    let snapshot = match &subscription.window {
        None => db.query(who, &items(), filter.as_ref()).unwrap(),
        Some(window) => db.query_window(who, &items(), filter.as_ref(), window).unwrap(),
    };
    (snapshot.rows.into_iter().map(|row| (id_of(&row), row)).collect(), snapshot.seq)
}

fn resume(db: &Database, who: &User, subscription: &Subscription, since: u64) -> Resume {
    let filter: Option<Expr> = subscription.filter.clone().map(|filter| serde_json::from_value(filter).unwrap());
    match &subscription.window {
        None => db.query_delta(who, &items(), filter.as_ref(), since).unwrap(),
        Some(window) => db.query_window_delta(who, &items(), filter.as_ref(), window, since).unwrap(),
    }
}

fn run(case: &Case) -> Result<(), TestCaseError> {
    let dir = ferrobase_testlog::private_tempdir();
    let db = open(dir.path());
    let writer = user(&test_id("alice"));
    for batch in &case.before {
        // A batch that fails (an update of a missing row, an insert of a held id) changes nothing.
        let _ = db.write(&writer, batch.iter().map(op).collect());
    }
    let users = [user(&test_id("alice")), user(&test_id("bob"))];
    let mut held = Vec::new();
    for who in &users {
        for subscription in &case.subscriptions {
            held.push((who, subscription, snapshot(&db, who, subscription)));
        }
    }
    for batch in &case.after {
        let _ = db.write(&writer, batch.iter().map(op).collect());
    }
    for (who, subscription, (mut rows, n)) in held {
        let Resume::Delta(delta) = resume(&db, who, subscription, n) else {
            return Err(TestCaseError::fail(format!("a refusal for a since {n} at or above the horizon")));
        };
        let upserts: BTreeSet<String> = delta.rows.iter().map(id_of).collect();
        let removed: BTreeSet<String> = delta.deletes.iter().map(|id| id.as_str().to_string()).collect();
        prop_assert!(
            upserts.is_disjoint(&removed),
            "an id is a row and a delete: {:?}",
            upserts.intersection(&removed).collect::<Vec<_>>()
        );
        for row in delta.rows {
            rows.insert(id_of(&row), row);
        }
        for id in &removed {
            rows.remove(id);
        }
        let (expected, seq) = snapshot(&db, who, subscription);
        prop_assert_eq!(delta.seq, seq);
        // Equal rows also mean: no row that the user may not read now, and no field that the user may not read.
        prop_assert_eq!(rows, expected, "{:?}, {:?}, since {}", who.id, subscription, n);
    }
    Ok(())
}

#[test]
fn the_rows_at_n_with_the_delta_applied_equal_a_snapshot_at_the_delta_seq() {
    let config = Config {
        cases: 500,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    TestRunner::new(config).run(&case(), |case| run(&case)).unwrap();
}

// ---- The order of the bound values of the delta statement ----

/// `shelf`: readable in the zone `north` (a row rule on a constant); `note` is readable by the role `editor`
/// (a field read rule on `user.role`, which makes a derived source with its own bound values).
fn shelf_schema() -> Schema {
    let schema = format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "shelf": {{
                "fields": {{
                    "zone": {{ "type": "text", "required": true }},
                    "kind": {{ "type": "text", "required": true }},
                    "rank": {{ "type": "int", "required": true }},
                    "note": {{ "type": "text", "required": false, "read": {{ "_user": {{ "role": {{ "_eq": "editor" }} }} }} }}
                }},
                "indexes": [],
                "rules": {{ "read": {{ "zone": {{ "_eq": "north" }} }}, {ALL} }}
            }}
        }}
    }}"#
    );
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), &schema).unwrap()
}

fn shelf_row(id: &str, zone: &str, kind: &str, rank: i64, note: &str) -> Op {
    let row: Row = [("id", text(id)), ("zone", text(zone)), ("kind", text(kind)), ("rank", Value::Int(rank)), ("note", text(note))]
        .into_iter()
        .map(|(field, value)| (field.to_string(), value))
        .collect();
    Op::Insert { collection: name("shelf"), row }
}

/// Every value that the statement binds is different from the others, so a swap of two bound positions
/// (the row rule, the field rule's role, the filter, the window range, `since`, the limit) changes the answer.
#[test]
fn every_bound_value_of_the_delta_statement_is_in_its_place() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = Database::open(&dir.path().join("data"), shelf_schema(), Options::default()).unwrap();
    let ddl = support::ddl(&shelf_schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let editor = ferrobase_data::test_user(test_id("eve"), "editor");
    // Three commits before `since` (seq 1 to 3): they must not be in the delta.
    for name in ["old1", "old2", "old3"] {
        db.write(&editor, vec![shelf_row(&test_id(name), "north", "book", 10, "vellum")]).unwrap();
    }
    let since = db.seq().unwrap();
    assert_eq!(since, 3);
    let rows = [
        shelf_row(&test_id("a"), "north", "book", 10, "vellum"), // matches everything
        shelf_row(&test_id("b"), "south", "book", 10, "vellum"), // the row rule fails
        shelf_row(&test_id("c"), "north", "map", 10, "vellum"),  // the filter's first part fails
        shelf_row(&test_id("d"), "north", "book", 50, "vellum"), // the window's range fails
        shelf_row(&test_id("e"), "north", "book", 10, "paper"),  // the filter's second part (on the field with a read rule) fails
        shelf_row(&test_id("f"), "north", "book", 20, "vellum"), // matches everything
    ];
    for row in rows {
        db.write(&editor, vec![row]).unwrap();
    }
    let filter: Expr = serde_json::from_str(r#"{"_and": [{"kind": {"_eq": "book"}}, {"note": {"_eq": "vellum"}}]}"#).unwrap();
    let window = Window { order: vec![asc_last("rank")], end: WindowEnd::Until(Scalar::Int(30)) };
    let collection = name("shelf");
    let windowed = delta(db.query_window_delta(&editor, &collection, Some(&filter), &window, since).unwrap());
    assert_eq!(ids(&windowed.rows), [test_id("a"), test_id("f")]);
    assert_eq!(deleted(&windowed), [test_id("b"), test_id("c"), test_id("d"), test_id("e")]);
    assert_eq!(windowed.rows[0]["note"], text("vellum"), "the editor reads the note");
    // Without the window: the range no longer cuts `d`. Without the filter: `c` and `e` come back.
    let unwindowed = delta(db.query_delta(&editor, &collection, Some(&filter), since).unwrap());
    assert_eq!(
        (ids(&unwindowed.rows), deleted(&unwindowed)),
        (vec![test_id("a"), test_id("d"), test_id("f")], vec![test_id("b"), test_id("c"), test_id("e")])
    );
    let unfiltered = delta(db.query_window_delta(&editor, &collection, None, &window, since).unwrap());
    assert_eq!(
        (ids(&unfiltered.rows), deleted(&unfiltered)),
        (vec![test_id("a"), test_id("c"), test_id("e"), test_id("f")], vec![test_id("b"), test_id("d")])
    );
    // Another role cannot read the note: a filter that names it is refused, not answered.
    let reader = ferrobase_data::test_user(test_id("ray"), "reader");
    assert!(matches!(db.query_window_delta(&reader, &collection, Some(&filter), &window, since), Err(QueryError::InvalidExpression(_))));
}

// ---- Cascades and set-null from a known N ----

/// `parents`; `kids` cascade on the delete of their parent; `links` set their parent to null.
fn family_schema() -> Schema {
    let schema = format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "parents": {{ "fields": {{ "label": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {{ "read": {{}}, {ALL} }} }},
            "kids": {{
                "fields": {{ "parent": {{ "type": "relation", "target": "parents", "onDelete": "cascade", "required": true }} }},
                "indexes": [],
                "rules": {{ "read": {{}}, {ALL} }}
            }},
            "links": {{
                "fields": {{ "parent": {{ "type": "relation", "target": "parents", "onDelete": "setNull", "required": false }} }},
                "indexes": [],
                "rules": {{ "read": {{}}, {ALL} }}
            }}
        }}
    }}"#
    );
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), &schema).unwrap()
}

fn family_op(collection: &str, id: &str, fields: &[(&str, Value)]) -> Op {
    let mut row: Row = fields.iter().map(|(field, value)| (field.to_string(), value.clone())).collect();
    row.insert("id".into(), text(id));
    Op::Insert { collection: name(collection), row }
}

#[test]
fn a_delete_that_cascades_gives_tombstones_and_a_set_null_gives_changed_rows() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = Database::open(&dir.path().join("data"), family_schema(), Options::default()).unwrap();
    let ddl = support::ddl(&family_schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let alice = user(&test_id("alice"));
    db.write(
        &alice,
        vec![
            family_op("parents", &test_id("p"), &[]),
            family_op("parents", &test_id("q"), &[]),
            family_op("kids", &test_id("k1"), &[("parent", text(&test_id("p")))]),
            family_op("kids", &test_id("k2"), &[("parent", text(&test_id("p")))]),
            family_op("kids", &test_id("k3"), &[("parent", text(&test_id("q")))]),
            family_op("links", &test_id("l1"), &[("parent", text(&test_id("p")))]),
            family_op("links", &test_id("l2"), &[("parent", text(&test_id("q")))]),
        ],
    )
    .unwrap();
    let n = db.seq().unwrap();
    db.write(&alice, vec![Op::Delete { collection: name("parents"), id: test_id("p").into() }]).unwrap();
    let of = |collection: &str| delta(db.query_delta(&alice, &name(collection), None, n).unwrap());
    let kids = of("kids");
    assert_eq!(
        (ids(&kids.rows), deleted(&kids)),
        (Vec::<String>::new(), vec![test_id("k1"), test_id("k2")]),
        "the cascade gives tombstones"
    );
    let links = of("links");
    assert_eq!(ids(&links.rows), [test_id("l1")], "the set-null row is a changed row");
    assert_eq!(links.rows[0]["parent"], Value::Null);
    assert!(links.deletes.is_empty(), "{:?}", links.deletes);
    let parents = of("parents");
    assert_eq!((ids(&parents.rows), deleted(&parents)), (Vec::<String>::new(), vec![test_id("p")]));
    // The rows of the other parent did not change.
    assert!(!ids(&of("kids").rows).contains(&test_id("k3")));
}
