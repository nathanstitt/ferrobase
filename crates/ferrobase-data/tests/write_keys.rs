//! Idempotent writes at the `Database` level (spec section 9).
use crate::support;

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
    time::Instant,
};

use ferrobase_data::{
    Clock, CollectionName, Commit, DEFAULT_WRITE_KEY_RETENTION, Database, HookError, Limit, Op, OpKind, Operation, Options, PackageName,
    Row, Schema, TimeoutKind, User, Value, WriteError, WriteKey, test_id,
};

use crate::before;

const ALL: &str = r#"{ "read": {}, "create": {}, "update": {}, "delete": {} }"#;

fn schema() -> Schema {
    let json = format!(
        r#"{{
        "formatVersion": 7,
        "collections": {{
            "parents": {{ "fields": {{ "title": {{ "type": "text", "required": true }} }}, "indexes": [], "rules": {ALL} }},
            "docs": {{ "fields": {{ "data": {{ "type": "json", "required": false }} }}, "indexes": [], "rules": {ALL} }},
            "locked": {{
                "fields": {{ "title": {{ "type": "text", "required": true }} }}, "indexes": [],
                "rules": {{ "read": {{}}, "create": null, "update": null, "delete": null }}
            }},
            "shared": {{
                "fields": {{
                    "title": {{ "type": "text", "required": true }},
                    "hidden": {{ "type": "bool", "required": true, "default": false }}
                }},
                "indexes": [],
                "rules": {{ "read": {{ "hidden": {{ "_eq": false }} }}, "create": {{}}, "update": {{}}, "delete": {{}} }}
            }}
        }}
    }}"#
    );
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), &json).unwrap()
}

fn name(collection: &str) -> CollectionName {
    CollectionName::parse(&format!("demo/{collection}")).unwrap()
}

/// The user whose id is `test_id(name)`.
fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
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

/// A parent whose id is `test_id(name)`.
fn parent(name: &str, title: &str) -> Op {
    insert("parents", &[("id", text(&test_id(name))), ("title", text(title))])
}

fn key(text: &str) -> WriteKey {
    WriteKey::parse(text).unwrap()
}

/// What the hooks of a test did, and how they answer.
#[derive(Default)]
struct Behaviour {
    /// The calls of `before_create`.
    calls: AtomicUsize,
    /// While set, a row with the title "slow" times out.
    slow_times_out: AtomicBool,
    /// While set, a row with the title "flaky" makes the hook panic.
    flaky_panics: AtomicBool,
}

/// A `before` hook of each create that counts its calls. A title "reject" is refused, "panic" panics, "slow" times out
/// while `slow_times_out` is set, and "flaky" panics while `flaky_panics` is set.
fn counting(behaviour: Arc<Behaviour>) -> before::Hook {
    Box::new(move |row: Row| {
        behaviour.calls.fetch_add(1, Ordering::SeqCst);
        match row.get("title") {
            Some(Value::Text(title)) if title == "reject" => Err(before::rejected("no")),
            Some(Value::Text(title)) if title == "panic" => panic!("the hook broke"),
            Some(Value::Text(title)) if title == "slow" && behaviour.slow_times_out.load(Ordering::SeqCst) => {
                Err(HookError::Timeout(TimeoutKind::Cpu))
            }
            Some(Value::Text(title)) if title == "flaky" && behaviour.flaky_panics.load(Ordering::SeqCst) => panic!("the hook broke once"),
            _ => Ok(row),
        }
    })
}

/// A clock that a test sets.
#[derive(Clone, Default)]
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

struct Fixture {
    db: Database,
    behaviour: Arc<Behaviour>,
    clock: TestClock,
    commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = ferrobase_testlog::private_tempdir();
    let behaviour = Arc::new(Behaviour::default());
    let clock = TestClock::default();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options {
        on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)),
        clock: Arc::new(clock.clone()),
        ..Options::default()
    };
    let db = open(dir.path(), options);
    Fixture { db, behaviour, clock, commits, _dir: dir }
}

impl Fixture {
    /// A session whose `before` hook of each create is the counting hook of the fixture.
    fn session(&self) -> Box<dyn ferrobase_data::HookSession> {
        let keys: Vec<(CollectionName, Operation)> =
            ["parents", "docs", "locked", "shared"].iter().map(|collection| (name(collection), Operation::Create)).collect();
        before::session_of(&keys, counting(self.behaviour.clone()))
    }

    /// A write of `user` with the session of the fixture.
    fn write(&self, user: &User, ops: Vec<Op>) -> Result<u64, WriteError> {
        before::write_with(&self.db, user, None, ops, self.session())
    }

    /// A keyed write of `user` with the session of the fixture.
    fn write_keyed(&self, user: &User, key: &WriteKey, ops: Vec<Op>) -> Result<u64, WriteError> {
        before::write_with(&self.db, user, Some(key), ops, self.session())
    }
}

fn open(dir: &Path, options: Options) -> Database {
    let db = Database::open(&dir.join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

fn count(db: &Database, table: &str) -> i64 {
    let sql = match table {
        "demo_parents" => "SELECT count(*) FROM \"demo_parents\"",
        "demo_docs" => "SELECT count(*) FROM \"demo_docs\"",
        "_writes" => "SELECT count(*) FROM \"_writes\"",
        other => panic!("no count statement for {other}"),
    };
    db.with_writer(move |conn| conn.query_row(sql, [], |r| r.get(0)).unwrap()).unwrap()
}

fn parents(db: &Database) -> i64 {
    count(db, &name("parents").table())
}

fn stored_keys(db: &Database) -> i64 {
    count(db, "_writes")
}

#[test]
fn the_same_key_and_payload_twice_gives_the_same_seq_one_row_and_no_second_run() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    let first = f.write_keyed(&alice, &k, vec![parent("p1", "a")]).unwrap();
    assert_eq!(f.behaviour.calls.load(Ordering::SeqCst), 1);
    f.write(&alice, vec![parent("p2", "b")]).unwrap();
    let again = f.write_keyed(&alice, &k, vec![parent("p1", "a")]).unwrap();
    assert_eq!(again, first, "the stored seq, not the current one");
    assert_eq!(f.behaviour.calls.load(Ordering::SeqCst), 2, "no hook ran for the repeat");
    assert_eq!(parents(&f.db), 2);
    assert_eq!(f.commits.lock().unwrap().len(), 2, "the repeat made no commit");
    assert_eq!(f.db.seq().unwrap(), 2);
    assert_eq!(stored_keys(&f.db), 1);
}

#[test]
fn the_same_key_with_another_payload_is_key_reused_and_nothing_runs() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    f.write_keyed(&alice, &k, vec![parent("p1", "secret-title")]).unwrap();
    let error = f.write_keyed(&alice, &k, vec![parent("p3", "other")]).unwrap_err();
    assert_eq!(error, WriteError::KeyReused);
    assert_eq!(error.code(), "key_reused");
    assert!(!error.to_string().contains("secret-title") && !error.to_string().contains(&test_id("p1")), "{error}");
    assert_eq!(f.behaviour.calls.load(Ordering::SeqCst), 1);
    assert_eq!(parents(&f.db), 1);
    assert_eq!(f.db.seq().unwrap(), 1);
    // The refusal of key reuse is not stored: the first payload still gets its answer.
    assert_eq!(f.write_keyed(&alice, &k, vec![parent("p1", "secret-title")]).unwrap(), 1);
}

#[test]
fn a_decided_refusal_is_stored_and_returned_again_with_no_run() {
    let f = fixture();
    let alice = user("alice");
    f.write(&alice, vec![parent("taken", "t")]).unwrap();
    let missing = Op::Update { collection: name("parents"), id: test_id("nope").into(), set: row(&[("title", text("x"))]) };
    let unknown = Op::Delete { collection: CollectionName::parse("demo/nothing").unwrap(), id: test_id("x").into() };
    let cases: Vec<(&str, Vec<Op>)> = vec![
        ("rule_denied", vec![insert("locked", &[("id", text(&test_id("l1"))), ("title", text("x"))])]),
        ("invalid_row", vec![insert("parents", &[("id", text(&test_id("p9")))])]),
        ("rejected", vec![parent("p8", "reject")]),
        ("not_found", vec![missing]),
        ("conflict", vec![parent("taken", "again")]),
        ("unknown_collection", vec![unknown]),
    ];
    for (n, (code, ops)) in cases.into_iter().enumerate() {
        let k = key(&format!("refusal-key-{n:04}-abcd"));
        let first = f.write_keyed(&alice, &k, ops.clone()).unwrap_err();
        assert_eq!(first.code(), code, "{first}");
        let calls = f.behaviour.calls.load(Ordering::SeqCst);
        let again = f.write_keyed(&alice, &k, ops.clone()).unwrap_err();
        assert!(matches!(again, WriteError::Stored { .. }), "{again:?}");
        assert_eq!(again.code(), code);
        assert_eq!(again.to_string(), first.to_string(), "the stored message");
        assert_eq!(f.behaviour.calls.load(Ordering::SeqCst), calls, "{code}: no hook ran for the repeat");
        // Another payload under the same key is still key_reused.
        assert_eq!(f.write_keyed(&alice, &k, vec![parent("zz", "z")]).unwrap_err(), WriteError::KeyReused);
    }
    assert_eq!(f.db.seq().unwrap(), 1, "a refusal makes no commit");
    assert_eq!(parents(&f.db), 1);
}

#[test]
fn a_hook_timeout_is_not_stored_and_the_retry_runs_and_succeeds() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    f.behaviour.slow_times_out.store(true, Ordering::SeqCst);
    let error = f.write_keyed(&alice, &k, vec![parent("p1", "slow")]).unwrap_err();
    assert_eq!(error, WriteError::HookTimeout { limit: Limit::Record, op: OpKind::Write });
    assert_eq!(stored_keys(&f.db), 0);
    f.behaviour.slow_times_out.store(false, Ordering::SeqCst);
    let seq = f.write_keyed(&alice, &k, vec![parent("p1", "slow")]).unwrap();
    assert_eq!(seq, 1);
    assert_eq!(parents(&f.db), 1);
    assert_eq!(f.behaviour.calls.load(Ordering::SeqCst), 2);
    assert_eq!(f.write_keyed(&alice, &k, vec![parent("p1", "slow")]).unwrap(), 1);
    assert_eq!(f.behaviour.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_storage_refusal_is_not_stored_and_the_retry_succeeds() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    // The batch is fine; the statement that stores its key fails, so the whole commit must fail.
    f.db.with_writer(|conn| {
        conn.execute_batch("CREATE TRIGGER no_keys BEFORE INSERT ON _writes BEGIN SELECT RAISE(ABORT, 'disk is full'); END")
    })
    .unwrap()
    .unwrap();
    let error = f.write_keyed(&alice, &k, vec![parent("p1", "a")]).unwrap_err();
    assert_eq!(error.code(), "storage", "{error}");
    assert_eq!(parents(&f.db), 0, "the batch is not stored without its key");
    assert_eq!(f.db.seq().unwrap(), 0);
    assert!(f.commits.lock().unwrap().is_empty(), "no commit went out");
    f.db.with_writer(|conn| conn.execute_batch("DROP TRIGGER no_keys")).unwrap().unwrap();
    assert_eq!(stored_keys(&f.db), 0, "a storage refusal is not stored");
    assert_eq!(f.write_keyed(&alice, &k, vec![parent("p1", "a")]).unwrap(), 1);
    assert_eq!(parents(&f.db), 1);
}

#[test]
fn a_batch_that_fails_on_its_last_op_stores_no_key_and_no_row_and_a_later_write_with_the_key_runs() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    f.behaviour.slow_times_out.store(true, Ordering::SeqCst);
    // Two good rows, then the hook fails on the last op (an unstored refusal).
    let ops = vec![parent("p1", "a"), parent("p2", "b"), parent("p3", "slow")];
    assert_eq!(f.write_keyed(&alice, &k, ops.clone()).unwrap_err(), WriteError::HookTimeout { limit: Limit::Record, op: OpKind::Write });
    assert_eq!((parents(&f.db), stored_keys(&f.db), f.db.seq().unwrap()), (0, 0, 0));
    f.behaviour.slow_times_out.store(false, Ordering::SeqCst);
    assert_eq!(f.write_keyed(&alice, &k, ops).unwrap(), 1);
    assert_eq!((parents(&f.db), stored_keys(&f.db)), (3, 1));
}

/// A hook panic is not a decision about the payload: the code is `server_error`, the batch stores no key and no row,
/// and a later write with that key runs.
#[test]
fn a_batch_whose_hook_panics_stores_no_key_and_no_row_and_a_later_write_with_the_key_runs() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    f.behaviour.flaky_panics.store(true, Ordering::SeqCst);
    let ops = vec![parent("p1", "a"), parent("p2", "flaky")];
    let error = f.write_keyed(&alice, &k, ops.clone()).unwrap_err();
    assert_eq!(error.code(), "server_error", "{error}");
    assert!(!matches!(error, WriteError::Stored { .. }), "{error:?}");
    assert_eq!((parents(&f.db), stored_keys(&f.db), f.db.seq().unwrap()), (0, 0, 0));
    f.behaviour.flaky_panics.store(false, Ordering::SeqCst);
    assert_eq!(f.write_keyed(&alice, &k, ops.clone()).unwrap(), 1);
    assert_eq!((parents(&f.db), stored_keys(&f.db)), (2, 1));
    assert_eq!(f.write_keyed(&alice, &k, ops).unwrap(), 1, "the stored answer");
}

#[test]
fn a_decided_refusal_leaves_no_row_of_its_batch() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    // The refusal comes on the last op: the earlier rows roll back, and only the refusal is stored.
    let error = f.write_keyed(&alice, &k, vec![parent("p1", "a"), parent("p2", "reject")]).unwrap_err();
    assert_eq!(error.code(), "rejected");
    assert_eq!((parents(&f.db), stored_keys(&f.db), f.db.seq().unwrap()), (0, 1, 0));
}

#[test]
fn keys_are_scoped_to_the_user() {
    let f = fixture();
    let (alice, bob) = (user("alice"), user("bob"));
    let k = key("0123456789abcdef");
    f.write(&alice, vec![parent("p1", "a")]).unwrap();
    let rename =
        |title: &str| vec![Op::Update { collection: name("parents"), id: test_id("p1").into(), set: row(&[("title", text(title))]) }];
    assert_eq!(f.write_keyed(&alice, &k, rename("x")).unwrap(), 2);
    // A write with no key gives the row its first title again, so that Bob's rename below is a change and makes a
    // commit (a write with no net change makes none; its key keeps the current number).
    assert_eq!(f.write(&alice, rename("a")).unwrap(), 3);
    // Bob's write with the same key and the same payload runs as his own write: a new commit.
    assert_eq!(f.write_keyed(&bob, &k, rename("x")).unwrap(), 4);
    // With another payload it is no `key_reused` for Bob while his own key has the first one only.
    let k2 = key("fedcba9876543210");
    assert_eq!(f.write_keyed(&alice, &k2, rename("y")).unwrap(), 5);
    assert_eq!(f.write_keyed(&bob, &k2, rename("z")).unwrap(), 6);
    // Each gets back her own answer, and her own key is guarded by her own payload.
    assert_eq!(f.write_keyed(&alice, &k, rename("x")).unwrap(), 2);
    assert_eq!(f.write_keyed(&bob, &k, rename("x")).unwrap(), 4);
    assert_eq!(f.write_keyed(&alice, &k2, rename("z")).unwrap_err(), WriteError::KeyReused);
    assert_eq!(f.write_keyed(&bob, &k2, rename("y")).unwrap_err(), WriteError::KeyReused);
    assert_eq!(stored_keys(&f.db), 4);
    assert_eq!(f.db.seq().unwrap(), 6);
}

#[test]
fn the_hash_ignores_the_key_order_of_a_row_and_of_a_json_value_and_sees_another_value() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    let json = |text: &str| Value::Json(serde_json::from_str(text).unwrap());
    let doc = |data: Value| vec![insert("docs", &[("id", text(&test_id("d1"))), ("data", data)])];
    let first = f.write_keyed(&alice, &k, doc(json(r#"{"a":1,"b":2}"#))).unwrap();
    // The same ops with the members in another order (serde_json keeps the order of the frame).
    let reordered = f.write_keyed(&alice, &k, doc(json(r#"{ "b": 2, "a": 1 }"#))).unwrap();
    assert_eq!(reordered, first);
    // A row whose fields are inserted in another order is the same row.
    let mut swapped = Row::new();
    swapped.insert("data".into(), json(r#"{"a":1,"b":2}"#));
    swapped.insert("id".into(), text(&test_id("d1")));
    let same = f.write_keyed(&alice, &k, vec![Op::Insert { collection: name("docs"), row: swapped }]).unwrap();
    assert_eq!(same, first);
    let other = f.write_keyed(&alice, &k, doc(json(r#"{"a":1,"b":3}"#))).unwrap_err();
    assert_eq!(other, WriteError::KeyReused);
    assert_eq!(count(&f.db, &name("docs").table()), 1);
}

#[test]
fn a_trimmed_key_makes_the_write_a_new_write() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    f.clock.0.store(1_000, Ordering::SeqCst);
    let first = f.write_keyed(&alice, &k, vec![parent("p1", "a")]).unwrap();
    let retention = i64::try_from(DEFAULT_WRITE_KEY_RETENTION.as_millis()).unwrap();
    // Just inside the retention the key is kept.
    f.clock.0.store(1_000 + retention - 1, Ordering::SeqCst);
    assert_eq!(f.db.trim_now().unwrap().write_keys, 0);
    assert_eq!(f.write_keyed(&alice, &k, vec![parent("p1", "a")]).unwrap(), first);
    // Past it the key goes, and the same key and payload run again (here as a conflict on the id).
    f.clock.0.store(1_000 + retention + 1, Ordering::SeqCst);
    assert_eq!(f.db.trim_now().unwrap().write_keys, 1);
    let calls = f.behaviour.calls.load(Ordering::SeqCst);
    let again = f.write_keyed(&alice, &k, vec![parent("p1", "a")]).unwrap_err();
    assert_eq!(again.code(), "conflict", "it ran again: {again:?}");
    assert_eq!(f.behaviour.calls.load(Ordering::SeqCst), calls + 1);
    // And with another payload under the trimmed key: a new write, not key_reused.
    let k2 = key("fedcba9876543210");
    f.write_keyed(&alice, &k2, vec![parent("p2", "a")]).unwrap();
    f.clock.0.store(1_000 + 2 * retention + 10, Ordering::SeqCst);
    f.db.trim_now().unwrap();
    assert!(f.write_keyed(&alice, &k2, vec![parent("p3", "c")]).is_ok());
}

/// An empty batch under a key makes no commit, and its key holds its answer (spec 2a section 9): the same key
/// again gives that answer, and the key with another payload is `key_reused`.
#[test]
fn an_empty_batch_with_a_key_stores_its_answer_and_makes_no_commit() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    f.write(&alice, vec![parent("p1", "a")]).unwrap();
    assert_eq!(f.write_keyed(&alice, &k, Vec::new()).unwrap(), 1);
    assert_eq!((stored_keys(&f.db), f.db.seq().unwrap(), f.commits.lock().unwrap().len()), (1, 1, 1), "a key, no commit");
    f.write(&alice, vec![parent("p2", "b")]).unwrap();
    assert_eq!(f.write_keyed(&alice, &k, Vec::new()).unwrap(), 1, "the stored answer");
    assert_eq!(f.write_keyed(&alice, &k, vec![parent("p3", "c")]).unwrap_err(), WriteError::KeyReused);
    assert_eq!(parents(&f.db), 2);
}

fn shared(id: &str, title: &str) -> Op {
    insert("shared", &[("id", text(&test_id(id))), ("title", text(title))])
}

fn set_shared(id: &str, fields: &[(&str, Value)]) -> Op {
    Op::Update { collection: name("shared"), id: test_id(id).into(), set: row(fields) }
}

fn shared_title(db: &Database, id: &str) -> Value {
    db.get_record(&ferrobase_data::Authority::Full, &name("shared"), &test_id(id).into()).unwrap().unwrap()["title"].clone()
}

/// A keyed batch with no net change (an update to the stored value) makes no commit, and its key holds its answer.
/// A resend of the key after another write changed the row gets the stored answer and changes nothing: it is not
/// applied again (no lost update). The key with another payload is `key_reused`. A resend after the row became one
/// that the user cannot read still gets the stored answer, not `not_found`.
#[test]
fn a_keyed_batch_with_no_net_change_stores_its_answer() {
    let f = fixture();
    let alice = user("alice");
    let k = key("0123456789abcdef");
    let full = ferrobase_data::Authority::Full;
    f.db.write_as(&full, vec![shared("s1", "sh")]).unwrap();
    let same = vec![set_shared("s1", &[("title", text("sh"))])];
    assert_eq!(f.write_keyed(&alice, &k, same.clone()).unwrap(), 1, "the current number");
    assert_eq!((stored_keys(&f.db), f.db.seq().unwrap(), f.commits.lock().unwrap().len()), (1, 1, 1), "a key, no commit");

    f.db.write_as(&full, vec![set_shared("s1", &[("title", text("y"))])]).unwrap();
    assert_eq!(f.write_keyed(&alice, &k, same.clone()).unwrap(), 1, "the stored answer");
    assert_eq!(shared_title(&f.db, "s1"), text("y"), "the resend is not applied again");
    assert_eq!(f.db.seq().unwrap(), 2);

    let other = vec![set_shared("s1", &[("title", text("z"))])];
    assert_eq!(f.write_keyed(&alice, &k, other).unwrap_err(), WriteError::KeyReused);

    f.db.write_as(&full, vec![set_shared("s1", &[("hidden", Value::Bool(true))])]).unwrap();
    assert_eq!(f.write_keyed(&alice, &k, same).unwrap(), 1, "the stored answer, not not_found");
    assert_eq!(shared_title(&f.db, "s1"), text("y"));
    assert_eq!(stored_keys(&f.db), 1);
}

/// The cost of the key that spec section 16 (risk 6) asks to measure. Run it with
/// `cargo test --release -p ferrobase-data --test integration write_keys:: -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check; run it by hand in a release build"]
fn write_benchmark() {
    let alice = user("alice");
    let median = |keyed: bool| {
        let mut times: Vec<f64> = (0..5)
            .map(|_| {
                let dir = ferrobase_testlog::private_tempdir();
                let db = open(dir.path(), Options::default());
                let ops: Vec<Op> = (0..1000).map(|i| parent(&format!("p{i:05}"), "p")).collect();
                let start = Instant::now();
                if keyed {
                    db.write_keyed(&alice, &key("0123456789abcdef"), ops).unwrap();
                } else {
                    db.write(&alice, ops).unwrap();
                }
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        times[2]
    };
    println!("one batch of 1000 inserts, no key: {:.1} ms (median of 5)", median(false));
    println!("one batch of 1000 inserts, with a key: {:.1} ms (median of 5)", median(true));
}
