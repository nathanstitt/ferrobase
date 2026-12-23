//! The `_seq` column, the tombstones, the horizon and the trim (spec section 7).
use crate::support;

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use ferrobase_data::{
    Authority, Clock, CollectionName, Commit, DEFAULT_TOMBSTONE_RETENTION, DEFAULT_WRITE_KEY_RETENTION, Database, Expr, HookCall,
    HookDeadline, HookInput, HookOutcome, HookReply, HookSession, HookTable, Op, Operation, Options, Origin, PackageName, Resume,
    ResumeRefusal, Row, Schema, SchemaError, TRIM_INTERVAL, TxServer, User, Value, WriteError, test_id,
};

use rusqlite::OptionalExtension;

const ALL: &str = r#"{ "read": {}, "create": {}, "update": {}, "delete": {} }"#;

fn schema_json() -> String {
    format!(
        r#"{{
        "formatVersion": 6,
        "collections": {{
            "parents": {{ "fields": {{ "title": {{ "type": "text", "required": true }} }}, "indexes": [], "rules": {ALL} }},
            "children": {{
                "fields": {{
                    "title": {{ "type": "text", "required": true }},
                    "parent": {{ "type": "relation", "target": "parents", "onDelete": "cascade", "required": true }}
                }},
                "indexes": [], "rules": {ALL}
            }},
            "tags": {{
                "fields": {{
                    "title": {{ "type": "text", "required": true }},
                    "parent": {{ "type": "relation", "target": "parents", "onDelete": "setNull", "required": false }}
                }},
                "indexes": [], "rules": {ALL}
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

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| (field.to_string(), value.clone())).collect()
}

fn insert(collection: &str, fields: &[(&str, Value)]) -> Op {
    Op::Insert { collection: name(collection), row: row(fields) }
}

fn open_with(dir: &Path, options: Options) -> Database {
    let db = Database::open(&dir.join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

/// The median of five runs of `run`, in milliseconds. Each run gets a new database.
fn median_ms(mut run: impl FnMut(&Database) -> f64) -> f64 {
    let mut times: Vec<f64> = (0..5)
        .map(|_| {
            let dir = ferrobase_testlog::private_tempdir();
            run(&open_with(dir.path(), Options::default()))
        })
        .collect();
    times.sort_by(f64::total_cmp);
    times[2]
}

fn timed(work: impl FnOnce()) -> f64 {
    let start = Instant::now();
    work();
    start.elapsed().as_secs_f64() * 1000.0
}

/// The write cost that spec section 16 (risk 6) asks to measure before and after `_seq` and the
/// tombstones. Run it with `cargo test --release -p ferrobase-data --test integration seq:: -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check; run it by hand in a release build"]
fn write_benchmark() {
    let user = alice();
    let parent = |id: &str| insert("parents", &[("id", text(&test_id(id))), ("title", text("p"))]);
    let batch_1000_inserts = median_ms(|db| {
        let ops: Vec<Op> = (0..1000).map(|i| parent(&format!("p{i:05}"))).collect();
        timed(|| {
            db.write(&user, ops).unwrap();
        })
    });
    let inserts_and_updates = median_ms(|db| {
        timed(|| {
            for batch in 0..10 {
                let ops: Vec<Op> = (0..1000).map(|i| parent(&format!("p{batch}-{i:04}"))).collect();
                db.write(&user, ops).unwrap();
            }
            for batch in 0..10 {
                let ops: Vec<Op> = (0..1000)
                    .map(|i| Op::Update {
                        collection: name("parents"),
                        id: test_id(&format!("p{batch}-{i:04}")).into(),
                        set: row(&[("title", text("q"))]),
                    })
                    .collect();
                db.write(&user, ops).unwrap();
            }
        })
    });
    let cascade_1000 = median_ms(|db| {
        let mut ops = vec![parent("root")];
        ops.extend((0..1000).map(|i| {
            insert("children", &[("id", text(&test_id(&format!("c{i:04}")))), ("title", text("c")), ("parent", text(&test_id("root")))])
        }));
        db.write(&user, ops).unwrap();
        timed(|| {
            db.write(&user, vec![Op::Delete { collection: name("parents"), id: test_id("root").into() }]).unwrap();
        })
    });
    println!("one batch of 1000 inserts: {batch_1000_inserts:.1} ms (median of 5)");
    println!("10 000 inserts then 10 000 updates, in batches of 1000: {inserts_and_updates:.1} ms (median of 5)");
    println!("one delete that cascades to 1000 rows: {cascade_1000:.1} ms (median of 5)");
}

/// A clock that a test sets.
#[derive(Clone, Default)]
struct TestClock(Arc<AtomicI64>);

impl TestClock {
    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    /// No test of this file runs the job runner, so nothing waits on this clock: a wait never ends.
    fn sleep_until(&self, _at_ms: i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(std::future::pending())
    }
}

/// A database with a test clock at `start` ms, and the commits that `on_commit` got.
fn open_clocked(dir: &Path, start: i64) -> (Database, TestClock, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let clock = TestClock::default();
    clock.set(start);
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options {
        on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)),
        clock: Arc::new(clock.clone()),
        ..Options::default()
    };
    (open_with(dir, options), clock, commits)
}

/// The `_seq` of each row of `collection`, by id.
fn seqs(db: &Database, collection: &str) -> BTreeMap<String, i64> {
    let sql = match collection {
        "parents" => "SELECT id, _seq FROM \"demo_parents\"",
        "children" => "SELECT id, _seq FROM \"demo_children\"",
        "tags" => "SELECT id, _seq FROM \"demo_tags\"",
        other => panic!("no seq statement for {other}"),
    };
    assert_eq!(name(collection).table(), format!("demo_{collection}"));
    db.with_writer(move |conn| {
        conn.prepare(sql).unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<BTreeMap<_, _>, _>>().unwrap()
    })
    .unwrap()
}

/// The tombstones: (collection, id) to (seq, at).
fn tombstones(db: &Database) -> BTreeMap<(String, String), (i64, i64)> {
    db.with_writer(|conn| {
        conn.prepare("SELECT collection, id, seq, at FROM _tombstones")
            .unwrap()
            .query_map([], |r| Ok(((r.get(0)?, r.get(1)?), (r.get(2)?, r.get(3)?))))
            .unwrap()
            .collect::<Result<BTreeMap<_, _>, _>>()
            .unwrap()
    })
    .unwrap()
}

fn meta(db: &Database, key: &'static str) -> Option<i64> {
    db.with_writer(move |conn| conn.query_row("SELECT value FROM _meta WHERE key = ?1", [key], |r| r.get(0)).ok()).unwrap()
}

// The helpers below take the name of each id: the id is `test_id` of the name.

fn key(collection: &str, id: &str) -> (String, String) {
    (format!("demo/{collection}"), test_id(id))
}

fn parent(id: &str) -> Op {
    parent_titled(id, "p")
}

/// A parent with another title: a delete and an insert of one id in one batch with the same values is no change, and
/// makes no commit.
fn parent_titled(id: &str, title: &str) -> Op {
    insert("parents", &[("id", text(&test_id(id))), ("title", text(title))])
}

fn child(id: &str, parent: &str) -> Op {
    insert("children", &[("id", text(&test_id(id))), ("title", text("c")), ("parent", text(&test_id(parent)))])
}

fn tag(id: &str, parent: &str) -> Op {
    insert("tags", &[("id", text(&test_id(id))), ("title", text("t")), ("parent", text(&test_id(parent)))])
}

fn update(collection: &str, id: &str, title: &str) -> Op {
    Op::Update { collection: name(collection), id: test_id(id).into(), set: row(&[("title", text(title))]) }
}

fn delete(collection: &str, id: &str) -> Op {
    Op::Delete { collection: name(collection), id: test_id(id).into() }
}

#[test]
fn each_insert_update_cascade_and_set_null_row_gets_the_commit_number_and_each_delete_a_tombstone() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, clock, commits) = open_clocked(dir.path(), 1_000);
    let user = alice();
    let first =
        db.write(&user, vec![parent("p1"), parent("p2"), child("c1", "p1"), child("c2", "p2"), tag("t1", "p1"), tag("t2", "p2")]).unwrap();
    for collection in ["parents", "children", "tags"] {
        assert!(
            seqs(&db, collection).values().all(|seq| *seq == i64::try_from(first).unwrap()),
            "{collection}: {:?}",
            seqs(&db, collection)
        );
    }
    clock.set(2_000);
    let second = db.write(&user, vec![update("parents", "p2", "new")]).unwrap();
    assert_eq!(second, first + 1);
    assert_eq!(seqs(&db, "parents"), BTreeMap::from([(test_id("p1"), 1), (test_id("p2"), 2)]));
    clock.set(3_000);
    // p1's delete cascades to c1 and nulls t1.
    let third = db.write(&user, vec![delete("parents", "p1")]).unwrap();
    assert_eq!(third, 3);
    assert_eq!(seqs(&db, "parents"), BTreeMap::from([(test_id("p2"), 2)]));
    assert_eq!(seqs(&db, "children"), BTreeMap::from([(test_id("c2"), 1)]));
    assert_eq!(seqs(&db, "tags"), BTreeMap::from([(test_id("t1"), 3), (test_id("t2"), 1)]), "the set-null row gets the commit's number");
    assert_eq!(tombstones(&db), BTreeMap::from([(key("parents", "p1"), (3, 3_000)), (key("children", "c1"), (3, 3_000))]));
    // The number that rows and tombstones get is the number that the commit publishes and stores.
    let published: Vec<u64> = commits.lock().unwrap().iter().map(|commit| commit.seq).collect();
    assert_eq!(published, vec![1, 2, 3]);
    assert_eq!(meta(&db, "seq"), Some(3));
    assert_eq!(db.seq().unwrap(), 3);
}

#[test]
fn now_ms_is_the_clock_of_the_options() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, clock, _) = open_clocked(dir.path(), 1_765_065_600_000);
    assert_eq!(db.now_ms(), 1_765_065_600_000);
    clock.set(1_765_065_600_000 + 90_000);
    assert_eq!(db.now_ms(), 1_765_065_690_000);
}

#[test]
fn a_failed_batch_leaves_no_seq_change_and_no_tombstone() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, commits) = open_clocked(dir.path(), 1_000);
    let user = alice();
    db.write(&user, vec![parent("p1"), child("c1", "p1"), tag("t1", "p1"), parent("p2")]).unwrap();
    // The delete cascades and nulls, the update stamps, and then the insert of an id that exists fails.
    let failed = db.write(&user, vec![update("parents", "p2", "x"), delete("parents", "p1"), parent("p2")]).unwrap_err();
    assert_eq!(failed.code(), "conflict");
    assert_eq!(seqs(&db, "parents"), BTreeMap::from([(test_id("p1"), 1), (test_id("p2"), 1)]));
    assert_eq!(seqs(&db, "children"), BTreeMap::from([(test_id("c1"), 1)]));
    assert_eq!(seqs(&db, "tags"), BTreeMap::from([(test_id("t1"), 1)]));
    assert!(tombstones(&db).is_empty());
    assert_eq!(meta(&db, "seq"), Some(1));
    // The next commit gets the next number: the failed batch used none.
    assert_eq!(db.write(&user, vec![parent("p3")]).unwrap(), 2);
    assert_eq!(seqs(&db, "parents")[&test_id("p3")], 2);
    assert_eq!(commits.lock().unwrap().len(), 2);
}

#[test]
fn a_delete_then_an_insert_of_one_id_in_one_batch_leaves_the_row_and_a_tombstone() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    let user = alice();
    db.write(&user, vec![parent("p1")]).unwrap();
    let seq = db.write(&user, vec![delete("parents", "p1"), parent_titled("p1", "q")]).unwrap();
    assert_eq!(seqs(&db, "parents"), BTreeMap::from([(test_id("p1"), 2)]));
    assert_eq!(tombstones(&db), BTreeMap::from([(key("parents", "p1"), (2, 1_000))]));
    assert_eq!(seq, 2);
}

#[test]
fn an_insert_then_a_delete_of_one_id_in_one_batch_makes_no_commit() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, commits) = open_clocked(dir.path(), 1_000);
    // No net change: no number, no row, no tombstone, no commit (as an empty batch).
    assert_eq!(db.write(&alice(), vec![parent("p1"), delete("parents", "p1")]).unwrap(), 0);
    assert!(seqs(&db, "parents").is_empty());
    assert!(tombstones(&db).is_empty());
    assert_eq!(meta(&db, "seq"), Some(0));
    assert!(commits.lock().unwrap().is_empty());
}

/// The delta of spec section 8 reads rows with `_seq > N` and tombstones with `seq > N`; when both
/// name one id, the row decides. So a later insert keeps the older tombstone, and a later delete
/// raises it.
#[test]
fn a_delete_and_a_later_insert_of_one_id_keep_the_tombstone_and_a_later_delete_raises_it() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, clock, _commits) = open_clocked(dir.path(), 1_000);
    let user = alice();
    db.write(&user, vec![parent("p1")]).unwrap();
    db.write(&user, vec![delete("parents", "p1")]).unwrap();
    clock.set(5_000);
    db.write(&user, vec![parent("p1")]).unwrap();
    assert_eq!(seqs(&db, "parents"), BTreeMap::from([(test_id("p1"), 3)]));
    assert_eq!(tombstones(&db), BTreeMap::from([(key("parents", "p1"), (2, 1_000))]));
    clock.set(9_000);
    db.write(&user, vec![delete("parents", "p1")]).unwrap();
    assert_eq!(tombstones(&db), BTreeMap::from([(key("parents", "p1"), (4, 9_000))]));
}

// ---- The `_version` of an id that is deleted and inserted again ----

/// The `_version` of each row of `collection`, by id.
fn versions(db: &Database, collection: &str) -> BTreeMap<String, i64> {
    let sql = match collection {
        "parents" => "SELECT id, _version FROM \"demo_parents\"",
        "children" => "SELECT id, _version FROM \"demo_children\"",
        "tags" => "SELECT id, _version FROM \"demo_tags\"",
        other => panic!("no version statement for {other}"),
    };
    assert_eq!(name(collection).table(), format!("demo_{collection}"));
    db.with_writer(move |conn| {
        conn.prepare(sql).unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<BTreeMap<_, _>, _>>().unwrap()
    })
    .unwrap()
}

/// The `_version` of the row `id` of `parents`.
fn version_of(db: &Database, id: &str) -> Option<i64> {
    versions(db, "parents").get(&test_id(id)).copied()
}

/// The `_version` that the tombstone of `id` of `parents` keeps.
fn tombstone_version(db: &Database, id: &str) -> Option<i64> {
    let id = test_id(id);
    db.with_writer(move |conn| {
        conn.query_row("SELECT version FROM _tombstones WHERE collection = 'demo/parents' AND id = ?1", [id], |r| r.get(0))
            .optional()
            .unwrap()
    })
    .unwrap()
}

/// A client applies "the higher `_version` wins" to every row it gets, so the version of an id never goes
/// down while the server remembers the id: the tombstone keeps the version of the deleted row, and an insert
/// of the id starts above it.
#[test]
fn an_id_that_is_deleted_and_inserted_again_continues_its_version() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    let user = alice();
    db.write(&user, vec![parent("p1"), parent("p2")]).unwrap();
    assert_eq!((version_of(&db, "p1"), version_of(&db, "p2")), (Some(1), Some(1)), "a fresh id starts at 1");
    db.write(&user, vec![update("parents", "p1", "a"), update("parents", "p1", "b")]).unwrap();
    assert_eq!(version_of(&db, "p1"), Some(3));
    db.write(&user, vec![delete("parents", "p1")]).unwrap();
    assert_eq!(tombstone_version(&db, "p1"), Some(3), "the tombstone keeps the deleted row's version");
    db.write(&user, vec![parent("p1")]).unwrap();
    assert_eq!(version_of(&db, "p1"), Some(4));
    // Update, delete, insert: the version goes on rising.
    db.write(&user, vec![update("parents", "p1", "c")]).unwrap();
    db.write(&user, vec![delete("parents", "p1")]).unwrap();
    assert_eq!(tombstone_version(&db, "p1"), Some(5));
    db.write(&user, vec![parent("p1")]).unwrap();
    assert_eq!(version_of(&db, "p1"), Some(6));
    assert_eq!(version_of(&db, "p2"), Some(1), "another id is not touched");
}

/// A delete and an insert of one id in one commit, also several in turn and with a cascade: the insert
/// starts above the version of the row that the same commit deleted.
#[test]
fn a_delete_and_an_insert_of_one_id_in_one_commit_continue_its_version() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    let user = alice();
    db.write(&user, vec![parent("p1"), child("c1", "p1")]).unwrap();
    db.write(&user, vec![update("parents", "p1", "a")]).unwrap();
    db.write(&user, vec![delete("parents", "p1"), parent("p1")]).unwrap();
    assert_eq!(version_of(&db, "p1"), Some(3));
    assert_eq!(tombstone_version(&db, "p1"), Some(2));
    // Twice in one commit, after an update in it.
    db.write(
        &user,
        vec![update("parents", "p1", "b"), delete("parents", "p1"), parent("p1"), delete("parents", "p1"), parent_titled("p1", "q")],
    )
    .unwrap();
    assert_eq!(version_of(&db, "p1"), Some(6));
    assert_eq!(tombstone_version(&db, "p1"), Some(5));
    // A row that a cascade of the same commit deleted (c1 went with p1 above; its tombstone holds 1).
    db.write(&user, vec![child("c1", "p1")]).unwrap();
    assert_eq!(versions(&db, "children").get(&test_id("c1")), Some(&2));
    db.write(&user, vec![parent("p2"), child("c2", "p2")]).unwrap();
    db.write(&user, vec![delete("parents", "p2"), parent_titled("p2", "q"), child("c2", "p2")]).unwrap();
    assert_eq!(versions(&db, "children").get(&test_id("c2")), Some(&2), "the cascade's delete counts too");
}

/// The trim removes a tombstone after its retention: then the server no longer knows the id, and an insert
/// of it starts at 1 again. This is the known limit of spec section 20: the horizon then refuses a delta from
/// before the delete.
#[test]
fn after_the_trim_of_its_tombstone_an_id_starts_at_version_1_again() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, clock, _commits) = open_clocked(dir.path(), 10 * DAY_MS);
    let user = alice();
    db.write(&user, vec![parent("p1")]).unwrap();
    db.write(&user, vec![update("parents", "p1", "a")]).unwrap();
    db.write(&user, vec![delete("parents", "p1")]).unwrap();
    clock.set(20 * DAY_MS);
    assert_eq!(db.trim_now().unwrap().tombstones, 1);
    db.write(&user, vec![parent("p1")]).unwrap();
    assert_eq!(version_of(&db, "p1"), Some(1));
}

/// A session whose `before` hooks of the parents and the tags record each record and each old record that they get.
struct RecordingHooks {
    seen: Arc<Mutex<Vec<Row>>>,
    table: HookTable,
}

impl RecordingHooks {
    fn boxed(seen: &Arc<Mutex<Vec<Row>>>) -> Box<dyn HookSession> {
        let mut table = HookTable::default();
        for collection in ["parents", "tags"] {
            for operation in [Operation::Create, Operation::Update, Operation::Delete] {
                table.before.insert((name(collection), operation), vec![0]);
            }
        }
        Box::new(RecordingHooks { seen: seen.clone(), table })
    }
}

impl HookSession for RecordingHooks {
    fn table(&self) -> &HookTable {
        &self.table
    }

    fn call(&mut self, call: HookCall, _tx: &mut dyn TxServer, _deadline: HookDeadline) -> HookOutcome {
        let reply = match call.input {
            HookInput::Before { record, old } => {
                self.seen.lock().unwrap().extend(std::iter::once(record.clone()).chain(old));
                if call.operation == Some(Operation::Delete) { HookReply::Done } else { HookReply::Record(record) }
            }
            _ => HookReply::Done,
        };
        HookOutcome { reply: Ok(reply), cpu: Duration::ZERO }
    }
}

#[test]
fn seq_is_never_in_a_snapshot_row_a_change_row_or_a_hook_input() {
    let dir = ferrobase_testlog::private_tempdir();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { on_commit: Box::new(move |commit: Arc<Commit>| sink.lock().unwrap().push(commit)), ..Options::default() };
    let db = open_with(dir.path(), options);
    let user = alice();
    let write = |ops: Vec<Op>| {
        let origin = Origin { request_id: String::new(), caller: Some(user.clone()), depth: 0, chain: Vec::new(), mark: None };
        db.write_keyed_with(&Authority::User(user.clone()), origin, None, ops, Some(RecordingHooks::boxed(&seen))).unwrap();
    };
    write(vec![parent("p1"), tag("t1", "p1")]);
    write(vec![update("parents", "p1", "x"), update("tags", "t1", "y")]);
    write(vec![delete("parents", "p1")]);
    let snapshot = db.query(&user, &name("tags"), None).unwrap();
    let mut rows: Vec<Row> = snapshot.rows;
    rows.extend(seen.lock().unwrap().iter().cloned());
    for commit in commits.lock().unwrap().iter() {
        for change in &commit.changes {
            rows.extend(change.old.row().cloned());
            rows.extend(change.new.clone());
        }
    }
    assert!(rows.len() > 8, "{rows:?}");
    assert!(rows.iter().all(|row| !row.contains_key("_seq")), "{rows:?}");
}

#[test]
fn a_client_cannot_write_or_filter_by_seq() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    let user = alice();
    db.write(&user, vec![parent("p1")]).unwrap();
    let with_seq = insert("parents", &[("id", text(&test_id("p2"))), ("title", text("p")), ("_seq", Value::Int(99))]);
    let refused = db.write(&user, vec![with_seq]).unwrap_err();
    assert!(matches!(refused, WriteError::InvalidRow { .. }), "{refused}");
    let set_seq = Op::Update { collection: name("parents"), id: test_id("p1").into(), set: row(&[("_seq", Value::Int(99))]) };
    let refused = db.write(&user, vec![set_seq]).unwrap_err();
    assert!(matches!(refused, WriteError::InvalidRow { .. }), "{refused}");
    assert_eq!(seqs(&db, "parents"), BTreeMap::from([(test_id("p1"), 1)]));
    // A key that starts with `_` is not a field: the reader refuses `_seq` as a key of a condition.
    let error = serde_json::from_str::<Expr>(r#"{ "_seq": { "_gt": 0 } }"#).unwrap_err().to_string();
    assert!(error.contains(r#""_seq" is not a key of a condition"#), "{error}");
    let error = serde_json::from_str::<Expr>(r#"{ "title": { "_neq": { "_field": "_seq" } } }"#).unwrap_err().to_string();
    assert!(error.contains(r#"the value of "_field" is not a field name"#), "{error}");
    // A tree built in Rust that names `_seq` passes the reader by; the query's check refuses it.
    let filter = Expr::Gt(Box::new(Expr::Field("_seq".into())), Box::new(Expr::Value(ferrobase_data::Scalar::Int(0))));
    let refused = db.query(&user, &name("parents"), Some(&filter)).unwrap_err();
    assert_eq!(refused.code(), "invalid_expression", "{refused}");
}

#[test]
fn a_schema_field_named_seq_is_refused() {
    let json = schema_json().replace(
        r#""title": { "type": "text", "required": true } }, "indexes": [], "rules""#,
        r#""_seq": { "type": "int", "required": false } }, "indexes": [], "rules""#,
    );
    assert!(json.contains("_seq"));
    let refused = Schema::from_compiled(&PackageName::parse("demo").unwrap(), &json).unwrap_err();
    assert!(matches!(&refused, SchemaError::Invalid { field: Some(field), .. } if field == "_seq"), "{refused}");
}

/// Raw SQL inside a batch (here, triggers that the test makes with `with_writer`) changes rows that
/// the write path does not name: the capture sees them, and the stamping pass gives them the commit's
/// number and their tombstones.
#[test]
fn the_stamping_pass_covers_rows_that_raw_sql_writes_inside_a_batch() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, commits) = open_clocked(dir.path(), 1_000);
    let user = alice();
    db.write(&user, vec![parent("p1"), parent("old"), tag("t1", "p1")]).unwrap();
    db.with_writer(|conn| {
        // A trigger cannot bind values: the ids are literals in its text (the ids guard test checks them against `test_id`).
        conn.execute_batch(
            "CREATE TRIGGER make_tag AFTER INSERT ON demo_parents WHEN NEW.id = '07032000000000000000000000' BEGIN
                 INSERT INTO demo_tags (id, title, parent) VALUES ('07261770000000000000000000', 'r', NEW.id);
                 UPDATE demo_tags SET title = 'touched' WHERE id = '07431000000000000000000000';
                 DELETE FROM demo_parents WHERE id = '06F6C640000000000000000000';
             END;",
        )
    })
    .unwrap()
    .unwrap();
    let seq = db.write(&user, vec![parent("p2")]).unwrap();
    assert_eq!(seq, 2);
    assert_eq!(seqs(&db, "tags"), BTreeMap::from([(test_id("raw"), 2), (test_id("t1"), 2)]));
    assert_eq!(seqs(&db, "parents"), BTreeMap::from([(test_id("p1"), 1), (test_id("p2"), 2)]));
    assert_eq!(tombstones(&db), BTreeMap::from([(key("parents", "old"), (2, 1_000))]));
    // The stamping updates merge into the rows' changes: one change for each row, with no `_seq`.
    let commit = commits.lock().unwrap()[1].clone();
    assert_eq!(commit.changes.len(), 4, "{commit:?}");
}

#[test]
fn the_horizon_of_a_new_database_is_0_and_raise_horizon_sets_it_to_the_current_number() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    assert_eq!(db.horizon().unwrap(), 0);
    db.write(&alice(), vec![parent("p1")]).unwrap();
    db.write(&alice(), vec![parent("p2")]).unwrap();
    assert_eq!(db.horizon().unwrap(), 0);
    assert_eq!(db.raise_horizon().unwrap(), 3, "the raise moves the number up by 1");
    assert_eq!(db.horizon().unwrap(), 3);
    assert_eq!((db.seq().unwrap(), *db.commit_wake().borrow()), (3, 3));
}

#[test]
fn a_database_of_a_binary_before_2a_gets_its_sequence_number_as_its_horizon_at_open() {
    let dir = ferrobase_testlog::private_tempdir();
    {
        let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
        db.write(&alice(), vec![parent("p1")]).unwrap();
    }
    // As a binary before 2a left it: `seq` 40, no `horizon`, no bookkeeping tables of 2a.
    let conn = ferrobase_data::connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    conn.execute_batch("UPDATE _meta SET value = 40 WHERE key = 'seq'; DELETE FROM _meta WHERE key = 'horizon'; DROP TABLE _tombstones; DROP TABLE _writes;").unwrap();
    drop(conn);
    let db = Database::open(&dir.path().join("data"), schema(), Options::default()).unwrap();
    assert_eq!(db.horizon().unwrap(), 40);
    assert_eq!(db.write(&alice(), vec![parent("p2")]).unwrap(), 41);
    assert_eq!(db.horizon().unwrap(), 40, "a later open or write does not move it");
}

#[test]
fn the_defaults_are_7_days_and_1_hour() {
    assert_eq!(DEFAULT_TOMBSTONE_RETENTION, Duration::from_secs(7 * 24 * 3600));
    assert_eq!(DEFAULT_WRITE_KEY_RETENTION, Duration::from_secs(7 * 24 * 3600));
    assert_eq!(TRIM_INTERVAL, Duration::from_secs(3600));
    let options = Options::default();
    assert_eq!((options.tombstone_retention, options.write_key_retention), (DEFAULT_TOMBSTONE_RETENTION, DEFAULT_WRITE_KEY_RETENTION));
}

const DAY_MS: i64 = 24 * 3600 * 1000;

/// Adds a write key row at `at`, as Task 4's writer will.
fn add_write_key(db: &Database, key: &str, at: i64) {
    let key = key.to_string();
    db.with_writer(move |conn| {
        conn.execute(
            "INSERT INTO _writes (user, key, hash, seq, at) VALUES (?1, ?2, x'00', 1, ?3)",
            rusqlite::params![test_id("alice"), key, at],
        )
        .unwrap()
    })
    .unwrap();
}

fn write_keys(db: &Database) -> Vec<String> {
    db.with_writer(|conn| {
        conn.prepare("SELECT key FROM _writes ORDER BY key")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    })
    .unwrap()
}

#[test]
fn the_trim_removes_tombstones_and_write_keys_past_their_retention_and_raises_the_horizon_to_the_largest_deleted_number() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, clock, _commits) = open_clocked(dir.path(), 10 * DAY_MS);
    let user = alice();
    db.write(&user, vec![parent("a"), parent("b"), parent("c")]).unwrap();
    db.write(&user, vec![delete("parents", "a")]).unwrap(); // seq 2, at day 10
    clock.set(11 * DAY_MS);
    db.write(&user, vec![delete("parents", "b")]).unwrap(); // seq 3, at day 11
    clock.set(15 * DAY_MS);
    db.write(&user, vec![delete("parents", "c")]).unwrap(); // seq 4, at day 15
    add_write_key(&db, "old-key-000000000", 10 * DAY_MS);
    add_write_key(&db, "new-key-000000000", 15 * DAY_MS);
    // Day 17.5: retention 7 days removes what is older than day 10.5.
    clock.set(17 * DAY_MS + DAY_MS / 2);
    let report = db.trim_now().unwrap();
    assert_eq!((report.tombstones, report.write_keys, report.horizon), (1, 1, 2));
    assert_eq!(db.horizon().unwrap(), 2);
    assert_eq!(tombstones(&db).keys().cloned().collect::<Vec<_>>(), vec![key("parents", "b"), key("parents", "c")]);
    assert_eq!(write_keys(&db), vec!["new-key-000000000".to_string()]);
    // Nothing more is old: the horizon stays.
    let report = db.trim_now().unwrap();
    assert_eq!((report.tombstones, report.write_keys, report.horizon), (0, 0, 2));
    clock.set(23 * DAY_MS);
    assert_eq!(db.trim_now().unwrap().horizon, 4);
    assert!(tombstones(&db).is_empty());
}

#[test]
fn a_clock_that_goes_back_never_lowers_the_horizon() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, clock, _commits) = open_clocked(dir.path(), 10 * DAY_MS);
    let user = alice();
    db.write(&user, vec![parent("a"), parent("b")]).unwrap();
    db.write(&user, vec![delete("parents", "a")]).unwrap(); // seq 2
    clock.set(20 * DAY_MS);
    assert_eq!(db.trim_now().unwrap().horizon, 2);
    // The clock goes back: a delete now gets an `at` far in the past, and the next trim removes it at
    // once. The horizon then rises to its number, so a delta from below it takes a snapshot.
    clock.set(DAY_MS);
    db.write(&user, vec![delete("parents", "b")]).unwrap(); // seq 3, at day 1
    clock.set(20 * DAY_MS);
    assert_eq!(db.trim_now().unwrap().horizon, 3);
    clock.set(0);
    let report = db.trim_now().unwrap();
    assert_eq!((report.tombstones, report.horizon), (0, 3));
    assert_eq!(db.horizon().unwrap(), 3);
}

#[test]
fn a_raised_horizon_is_never_lowered_by_a_trim() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, clock, _commits) = open_clocked(dir.path(), 10 * DAY_MS);
    let user = alice();
    db.write(&user, vec![parent("a"), parent("b")]).unwrap();
    db.write(&user, vec![delete("parents", "a")]).unwrap(); // seq 2
    db.write(&user, vec![parent("c")]).unwrap(); // seq 3
    assert_eq!(db.raise_horizon().unwrap(), 4, "the raise moves the number up by 1");
    clock.set(30 * DAY_MS);
    assert_eq!(db.trim_now().unwrap().horizon, 4);
}

#[test]
fn the_writer_trims_before_a_write_batch_at_most_once_in_the_trim_interval() {
    const HOUR_MS: i64 = 3600 * 1000;
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::default();
    clock.set(10 * DAY_MS);
    let options = Options { clock: Arc::new(clock.clone()), tombstone_retention: Duration::from_secs(24 * 3600), ..Options::default() };
    let db = open_with(dir.path(), options);
    let user = alice();
    assert_eq!(TRIM_INTERVAL.as_millis(), 3_600_000);
    // The first batch trims (there is nothing to trim yet).
    db.write(&user, vec![parent("a"), parent("b"), parent("c")]).unwrap();
    db.write(&user, vec![delete("parents", "a")]).unwrap(); // seq 2, at day 10
    // A trim half an hour before a's tombstone is past its retention of 1 day.
    clock.set(11 * DAY_MS - HOUR_MS / 2);
    assert_eq!(db.trim_now().unwrap().tombstones, 0);
    // Past the retention, but inside the interval since that trim: the batch does not trim.
    clock.set(11 * DAY_MS + 1);
    db.write(&user, vec![parent("d")]).unwrap();
    assert_eq!(tombstones(&db).len(), 1, "no trim inside the interval");
    assert_eq!(db.horizon().unwrap(), 0);
    // One interval after that trim: the batch trims first, in its own transaction.
    clock.set(11 * DAY_MS + HOUR_MS / 2);
    db.write(&user, vec![delete("parents", "b")]).unwrap(); // seq 4
    assert_eq!(tombstones(&db).keys().cloned().collect::<Vec<_>>(), vec![key("parents", "b")]);
    assert_eq!(db.horizon().unwrap(), 2);
    // A failed batch trims too: the trim does not depend on the batch.
    clock.set(13 * DAY_MS);
    assert!(db.write(&user, vec![parent("d")]).is_err());
    assert!(tombstones(&db).is_empty());
    assert_eq!(db.horizon().unwrap(), 4);
    // An empty batch is not a write: it does not trim.
    db.write(&user, vec![delete("parents", "c")]).unwrap(); // seq 5, at day 13
    clock.set(30 * DAY_MS);
    db.write(&user, Vec::new()).unwrap();
    assert_eq!(tombstones(&db).len(), 1);
    db.write(&user, vec![parent("e")]).unwrap();
    assert!(tombstones(&db).is_empty());
    assert_eq!(db.horizon().unwrap(), 5);
}

#[test]
fn with_writer_row_writes_get_no_seq_and_raise_the_horizon_themselves() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    db.write(&alice(), vec![parent("p1")]).unwrap();
    assert_eq!(db.horizon().unwrap(), 0);
    db.with_writer(|conn| conn.execute("INSERT INTO demo_parents (id, title) VALUES (?1, 'd')", [test_id("dev")]).unwrap()).unwrap();
    assert_eq!(seqs(&db, "parents"), BTreeMap::from([(test_id("dev"), 0), (test_id("p1"), 1)]));
    assert_eq!(db.horizon().unwrap(), 2, "the closure changed a collection row: no delta may start at or below the number before it");
}

#[test]
fn a_with_writer_closure_that_updates_or_deletes_a_collection_row_raises_the_horizon() {
    for sql in ["UPDATE demo_parents SET title = 'x' WHERE id = ?1", "DELETE FROM demo_parents WHERE id = ?1"] {
        let dir = ferrobase_testlog::private_tempdir();
        let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
        db.write(&alice(), vec![parent("p1")]).unwrap();
        db.with_writer(move |conn| conn.execute(sql, [test_id("p1")]).unwrap()).unwrap();
        assert_eq!(db.horizon().unwrap(), 2, "{sql}");
    }
}

/// A closure's change has no `_seq`: the number moves up by 1 and the horizon follows it, so a
/// cursor at the old number gets a full read and not an empty delta.
#[test]
fn a_raw_change_in_with_writer_refuses_a_delta_from_the_old_number() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    db.write(&alice(), vec![parent("p1")]).unwrap();
    assert_eq!(db.seq().unwrap(), 1);
    db.with_writer(|conn| conn.execute("UPDATE demo_parents SET title = 'x' WHERE id = ?1", [test_id("p1")]).unwrap()).unwrap();
    assert!(
        matches!(db.query_delta(&alice(), &name("parents"), None, 1).unwrap(), Resume::Refused(ResumeRefusal::BelowHorizon)),
        "a cursor at the old number must not get an empty delta"
    );
    assert_eq!(db.seq().unwrap(), 2);
    assert_eq!(db.horizon().unwrap(), 2);
    assert_eq!(*db.commit_wake().borrow(), 2);
}

/// Fix A, final wave: a raise is not a commit. `on_commit` gets nothing and `on_raise` gets the new number. A write with
/// no op and a write with no net change answer the number of the last commit (1), which a listener of `on_commit` saw,
/// and not the raised number (2), which no commit has.
#[test]
fn a_raise_calls_on_raise_and_a_write_with_no_change_answers_the_last_commit() {
    let dir = ferrobase_testlog::private_tempdir();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let raises = Arc::new(Mutex::new(Vec::new()));
    let (commit_sink, raise_sink) = (commits.clone(), raises.clone());
    let options = Options {
        on_commit: Box::new(move |commit: Arc<Commit>| commit_sink.lock().unwrap().push(commit.seq)),
        on_raise: Box::new(move |seq| raise_sink.lock().unwrap().push(seq)),
        ..Options::default()
    };
    let db = open_with(dir.path(), options);
    let before = commits.lock().unwrap().len();
    let last = db.write(&alice(), vec![parent("p1")]).unwrap();
    db.with_writer(|conn| conn.execute("UPDATE demo_parents SET title = 'x' WHERE id = ?1", [test_id("p1")]).unwrap()).unwrap();
    assert_eq!(db.seq().unwrap(), last + 1);
    assert_eq!(commits.lock().unwrap()[before..], [last], "the raise is not a commit");
    assert_eq!(raises.lock().unwrap().last(), Some(&(last + 1)));
    assert_eq!(db.write(&alice(), Vec::new()).unwrap(), last, "a write with no op");
    assert_eq!(db.write(&alice(), vec![update("parents", "p1", "x")]).unwrap(), last, "a write with no net change");
}

/// A closure that changes no collection row leaves the number and the horizon as they are.
#[test]
fn a_read_only_closure_moves_neither_the_number_nor_the_horizon() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    db.write(&alice(), vec![parent("p1")]).unwrap();
    db.with_writer(|conn| conn.query_row("SELECT count(*) FROM demo_parents", [], |r| r.get::<_, i64>(0)).unwrap()).unwrap();
    db.with_writer(|conn| conn.execute("INSERT OR REPLACE INTO _meta (key, value) VALUES ('other', 1)", []).unwrap()).unwrap();
    assert_eq!((db.seq().unwrap(), db.horizon().unwrap(), *db.commit_wake().borrow()), (1, 0, 1));
    assert!(matches!(db.query_delta(&alice(), &name("parents"), None, 1).unwrap(), Resume::Delta(_)));
}

#[test]
fn a_core_table_such_as_users_counts_as_a_collection() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    db.write(&alice(), vec![parent("p1")]).unwrap();
    // The test database has only the tables of the test schema: this one stands for core's `users`.
    db.with_writer(|conn| conn.execute("CREATE TABLE users (id TEXT PRIMARY KEY)", []).unwrap()).unwrap();
    assert_eq!(db.horizon().unwrap(), 0, "a new table is no row change");
    db.with_writer(|conn| conn.execute("INSERT INTO users (id) VALUES (?1)", [test_id("u1")]).unwrap()).unwrap();
    assert_eq!(db.horizon().unwrap(), 2);
}

#[test]
fn a_with_writer_closure_that_reads_or_changes_only_bookkeeping_does_not_raise_the_horizon() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    db.write(&alice(), vec![parent("p1")]).unwrap();
    db.with_writer(|conn| conn.query_row("SELECT count(*) FROM demo_parents", [], |r| r.get::<_, i64>(0)).unwrap()).unwrap();
    db.with_writer(|conn| conn.execute("INSERT OR REPLACE INTO _meta (key, value) VALUES ('other', 1)", []).unwrap()).unwrap();
    db.with_writer(|conn| conn.execute("CREATE TABLE demo_extra (id TEXT PRIMARY KEY)", []).unwrap()).unwrap();
    assert_eq!(db.horizon().unwrap(), 0);
}

#[test]
fn a_failed_with_writer_closure_that_changed_rows_still_raises_the_horizon() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    db.write(&alice(), vec![parent("p1")]).unwrap();
    let panicked = db.with_writer(|conn| {
        conn.execute("INSERT INTO demo_parents (id, title) VALUES (?1, 'd')", [test_id("dev")]).unwrap();
        panic!("the closure broke");
    });
    assert!(panicked.is_err());
    assert_eq!(db.horizon().unwrap(), 2);
}

/// `_meta('dirty')` as a separate connection sees it: the marker of a `with_writer` closure that has not ended.
fn dirty_marker(dir: &Path) -> Option<i64> {
    let conn = ferrobase_data::connection::open(dir.join("data").join("data.sqlite")).unwrap();
    conn.query_row("SELECT value FROM _meta WHERE key = 'dirty'", [], |r| r.get(0)).optional().unwrap()
}

/// A crash after a closure changed rows and before the horizon rose leaves the marker: the next open
/// moves the number up by 1, raises the horizon to it and clears the marker.
#[test]
fn an_open_that_finds_the_marker_of_an_unfinished_closure_raises_the_horizon_to_the_current_number() {
    let dir = ferrobase_testlog::private_tempdir();
    {
        let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
        db.write(&alice(), vec![parent("p1")]).unwrap();
        db.write(&alice(), vec![parent("p2")]).unwrap();
        assert_eq!(db.horizon().unwrap(), 0);
    }
    // The crash, by hand: the marker is set, a row changes, and the horizon is not raised.
    let conn = ferrobase_data::connection::open(dir.path().join("data").join("data.sqlite")).unwrap();
    conn.execute_batch("INSERT OR REPLACE INTO _meta (key, value) VALUES ('dirty', 1);").unwrap();
    conn.execute("UPDATE demo_parents SET title = 'x' WHERE id = ?1", [test_id("p1")]).unwrap();
    drop(conn);
    let reopen = || Database::open(&dir.path().join("data"), schema(), Options::default()).unwrap();
    let db = reopen();
    // The number moves up by 1 past the unstamped change; the watch starts at it.
    assert_eq!((db.seq().unwrap(), db.horizon().unwrap(), *db.commit_wake().borrow()), (3, 3, 3));
    assert_eq!(dirty_marker(dir.path()), None);
    // An open without the marker leaves the horizon as it is.
    db.write(&alice(), vec![parent("p3")]).unwrap();
    drop(db);
    assert_eq!(reopen().horizon().unwrap(), 3);
}

/// The marker is set while a closure runs and cleared when it ends, whether it changed rows, only read,
/// or panicked; a closure that only reads does not raise the horizon.
#[test]
fn a_with_writer_closure_sets_the_marker_while_it_runs_and_leaves_none() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, _commits) = open_clocked(dir.path(), 1_000);
    db.write(&alice(), vec![parent("p1")]).unwrap();
    let inside = db
        .with_writer(|conn| conn.query_row("SELECT value FROM _meta WHERE key = 'dirty'", [], |r| r.get::<_, i64>(0)).optional().unwrap())
        .unwrap();
    assert_eq!(inside, Some(1), "the marker is set before the closure runs");
    assert_eq!(dirty_marker(dir.path()), None, "a read-only closure leaves no marker");
    assert_eq!(db.horizon().unwrap(), 0, "a read-only closure does not raise the horizon");
    db.with_writer(|conn| conn.execute("UPDATE demo_parents SET title = 'x' WHERE id = ?1", [test_id("p1")]).unwrap()).unwrap();
    assert_eq!((dirty_marker(dir.path()), db.horizon().unwrap()), (None, 2));
    assert!(db.with_writer(|_| panic!("the closure broke")).is_err());
    assert_eq!(dirty_marker(dir.path()), None, "a panicked closure leaves no marker");
}

/// Raw SQL that changes an `id` leaves no row under the old id: the old id is a delete (a tombstone,
/// and a delete event) and the new id is an insert (with the commit's number, and an insert event).
#[test]
fn raw_sql_that_changes_an_id_in_a_batch_gives_a_tombstone_to_the_old_id_and_the_number_to_the_new() {
    let dir = ferrobase_testlog::private_tempdir();
    let (db, _clock, commits) = open_clocked(dir.path(), 1_000);
    let user = alice();
    db.write(&user, vec![parent("p1"), tag("t1", "p1")]).unwrap();
    db.with_writer(|conn| {
        // A trigger cannot bind values: the ids are literals in its text (the ids guard test checks them against `test_id`).
        conn.execute_batch(
            "CREATE TRIGGER move_tag AFTER INSERT ON demo_parents WHEN NEW.id = '07032000000000000000000000' BEGIN
                 UPDATE demo_tags SET id = '06D6F766564000000000000000' WHERE id = '07431000000000000000000000';
             END;",
        )
    })
    .unwrap()
    .unwrap();
    let seq = db.write(&user, vec![parent("p2")]).unwrap();
    assert_eq!(seq, 2);
    assert_eq!(seqs(&db, "tags"), BTreeMap::from([(test_id("moved"), 2)]));
    assert_eq!(tombstones(&db), BTreeMap::from([(key("tags", "t1"), (2, 1_000))]));
    let commit = commits.lock().unwrap()[1].clone();
    let tags: Vec<_> = commit.changes.iter().filter(|change| change.collection == name("tags")).collect();
    assert_eq!(tags.len(), 2, "{tags:?}");
    let ids = |row: &Row| row.get("id").cloned();
    assert!(
        tags.iter().any(|change| change.new.is_none()
            && matches!(&change.old, ferrobase_data::OldRow::Row(old) if ids(old) == Some(text(&test_id("t1"))))),
        "a delete of the old id: {tags:?}"
    );
    assert!(
        tags.iter().any(
            |change| change.old == ferrobase_data::OldRow::Absent && change.new.as_ref().and_then(ids) == Some(text(&test_id("moved")))
        ),
        "an insert of the new id: {tags:?}"
    );
}
