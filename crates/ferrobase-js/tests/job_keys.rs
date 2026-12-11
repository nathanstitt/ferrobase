//! The write keys of a job run (plan 2, Task 2B; spec sections 10.4 and 11.4): each write of a job run has a key from
//! the job id and its order number in the run, or a key that the job gave, so that a run again of the same job gets the
//! stored answer of each write that already committed, and that write does nothing.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The pool and the
//! writer share a held timer: no limit comes by real time, and a test about a limit moves the timer. `HANG_GUARD` is a
//! failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;
use std::sync::mpsc::Receiver;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, JobWriteKey, Op, Options, Origin, PackageName, Row, RowId, Schema, ServerCode, User,
    Value, WriteError, Written, test_id,
};
use ferrobase_js::{CallError, Pool, PoolSettings, TimeoutOf};
use support::{TestTimer, bundle, on_thread, seen, tokio_runtime, wait_for, within_guard};

const SCHEMA: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "authors": {
            "fields": { "name": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { hooks, jobs, db, reject } from 'ferrobase:server'\n";

/// The message of `key_reused` in a job run (plan 2, Task 2B).
const KEY_REUSED: &str = "this run of the job made another write at this place: a run must make its writes in the same order; give a write whose values depend on the time or on chance its own key";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn authors() -> CollectionName {
    CollectionName::parse("notes/authors").unwrap()
}

fn alice() -> User {
    User { id: test_id("alice").into(), role: "member".into() }
}

fn user_json(user: &User) -> String {
    format!("{{\"id\":\"{}\",\"role\":\"{}\"}}", user.id.as_str(), user.role)
}

fn note(id: &str, title: &str) -> Op {
    Op::Insert {
        collection: notes(),
        row: [
            ("id".to_string(), Value::Text(test_id(id))),
            ("title".to_string(), Value::Text(title.to_string())),
            ("owner".to_string(), Value::Text(test_id("alice"))),
            ("private".to_string(), Value::Bool(false)),
        ]
        .into(),
    }
}

/// The job id of the tests.
const JOB: &str = "01JOBKEYSTEST0000000000000";

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    timer: Arc<TestTimer>,
}

fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 4 * support::CALL_MEMORY,
        ..PoolSettings::default()
    }
}

/// The server of `body`: a database in a temporary directory and a pool attached to it, on one held timer.
fn server(body: &str) -> Server {
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{body}")), Arc::new(schema()), settings(), timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap();
    let options = Options {
        durability: Durability::Off,
        on_commit: Box::new(pool.after_listener()),
        hook_timer: timer.clone(),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Server { _dir: dir, db, pool, timer }
}

impl Server {
    /// Runs the job `name` with `payload` as a run of the job `job`, on `runtime`; the receiver gets its result.
    fn job_run(&self, runtime: &tokio::runtime::Runtime, job: &str, name: &str, payload: &str) -> Receiver<Result<String, CallError>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, job, name, payload) = (self.pool.clone(), job.to_string(), name.to_string(), payload.to_string());
        runtime.spawn(async move {
            let _ = sender.send(pool.run_job_for_tests(&job, &name, &payload).await);
        });
        receiver
    }

    /// One run of the job `name` of the job id `JOB`, and its result.
    fn run(&self, name: &str, payload: &str) -> Result<String, CallError> {
        let runtime = tokio_runtime();
        within_guard(&self.job_run(&runtime, JOB, name, payload), &format!("the end of a run of {name}"))
    }

    /// A call of the job `name` that is not a job run: it has no job id, so its writes have no key.
    fn plain(&self, name: &str, payload: &str) -> Result<String, CallError> {
        let runtime = tokio_runtime();
        let (sender, receiver) = std::sync::mpsc::channel();
        let what = format!("the end of the call of {name}");
        let (pool, name, payload) = (self.pool.clone(), name.to_string(), payload.to_string());
        runtime.spawn(async move {
            let _ = sender.send(pool.run_for_tests(&name, &payload).await);
        });
        within_guard(&receiver, &what)
    }

    fn seq(&self) -> u64 {
        self.db.seq().unwrap()
    }

    fn count(&self, collection: &CollectionName) -> usize {
        self.db.find_records(&Authority::Full, collection, None, &[], None).unwrap().len()
    }

    fn title(&self, id: &str) -> Option<Value> {
        self.db.get_record(&Authority::Full, &notes(), &RowId::from(test_id(id))).unwrap().and_then(|row: Row| row.get("title").cloned())
    }

    /// The keys of `_writes` whose user is the empty text (the keys of job writes), in the order of their sequence numbers.
    fn job_keys(&self) -> Vec<String> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT key FROM _writes WHERE user = '' ORDER BY seq, key")?;
                statement.query_map([], |row| row.get(0))?.collect()
            })
            .unwrap()
    }

    /// The number of rows of `_jobs`.
    fn jobs(&self) -> i64 {
        self.db.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _jobs", [], |row| row.get(0))).unwrap()
    }

    /// A client write of `ops` by alice, with no hook session of the guards: only `before` hooks run.
    fn client_write_on_thread(&self, ops: Vec<Op>) -> Receiver<Result<Written, WriteError>> {
        let (pool, db) = (self.pool.clone(), self.db.clone());
        on_thread(move || {
            let session = pool.session(&ops).map_err(|_| WriteError::Busy)?;
            let origin = Origin { request_id: "job-keys-test".to_string(), caller: Some(alice()), depth: 0, chain: Vec::new() };
            db.write_keyed_with(&Authority::User(alice()), origin, None, ops, session)
        })
    }
}

/// The JS text of a note id.
fn id(name: &str) -> String {
    test_id(name)
}

/// K1: a run again of the same job gets the stored answer of each write that committed, and the writes do nothing: the
/// sequence number does not move, and the `before` hook (it adds one `notes/authors` row for each call) does not run
/// again. Mutation: the order number of a run does not start at 0 → the keys of run 2 are new, and its first
/// `db.create` of n1 fails.
#[test]
fn a_run_again_gets_the_stored_answers_and_writes_nothing() {
    let (n1, n2, owner) = (id("n1"), id("n2"), id("alice"));
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ db }}) => {{ await db.create('notes/authors', {{ name: 'before' }}) }})
jobs.define('two', async ({{ payload }}) => {{
    const a = await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'one' }})
    const b = await db.create('notes/notes', {{ id: '{n2}', owner: '{owner}', private: false, title: 'two' }})
    if (payload.fail) throw new Error('the run fails after its writes')
    return [a.title, b.title]
}})
"
    ));
    let start = server.seq();
    assert!(matches!(server.run("two", "{\"fail\":true}"), Err(CallError::Thrown { .. })));
    assert_eq!((server.count(&notes()), server.seq()), (2, start + 2));
    assert_eq!(server.run("two", "{\"fail\":false}"), Ok("[\"one\",\"two\"]".to_string()));
    assert_eq!(server.seq(), start + 2, "a write of the run again committed");
    assert_eq!(server.count(&authors()), 2, "the before hook ran again");
}

/// K9: a run again gets the record of each replayed write as it was committed, not as it is stored now: a record that
/// was changed after the first run has its old values, and a record that was deleted after the first run is still the
/// answer (not `undefined`). The run again must see what the first run saw (the ruling after Task 2B). Mutation: the
/// replay reads the records as they are stored now → the answer is `["changed",null]`.
#[test]
fn a_run_again_gets_each_record_as_it_was_committed() {
    let (n1, n2, owner) = (id("n1"), id("n2"), id("alice"));
    let server = server(&format!(
        "jobs.define('two', async ({{ payload }}) => {{
    const a = await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'one' }})
    const b = await db.create('notes/notes', {{ id: '{n2}', owner: '{owner}', private: false, title: 'two' }})
    if (payload.fail) throw new Error('the run fails after its writes')
    return [a === undefined ? null : a.title, b === undefined ? null : b.title]
}})
"
    ));
    assert!(matches!(server.run("two", "{\"fail\":true}"), Err(CallError::Thrown { .. })));
    let later = vec![
        Op::Update {
            collection: notes(),
            id: RowId::from(test_id("n1")),
            set: [("title".to_string(), Value::Text("changed".to_string()))].into(),
        },
        Op::Delete { collection: notes(), id: RowId::from(test_id("n2")) },
    ];
    server.db.write_as(&Authority::Full, later).unwrap();
    let after = server.seq();
    assert_eq!(server.run("two", "{\"fail\":false}"), Ok("[\"one\",\"two\"]".to_string()));
    assert_eq!(server.seq(), after, "a write of the run again committed");
    assert_eq!(server.title("n1"), Some(Value::Text("changed".to_string())));
    assert_eq!(server.count(&notes()), 1);
}

/// K2: only writes take an order number; a read takes none. The stored keys are the hashes of `j<id>-0` and `j<id>-1`,
/// with the empty user.
#[test]
fn the_order_number_counts_only_writes() {
    let (n1, n2, owner) = (id("n1"), id("n2"), id("alice"));
    let server = server(&format!(
        "jobs.define('rw', async () => {{
    await db.find('notes/notes')
    await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'one' }})
    await db.get('notes/notes', '{n1}')
    await db.create('notes/notes', {{ id: '{n2}', owner: '{owner}', private: false, title: 'two' }})
    return 'ok'
}})
"
    ));
    assert_eq!(server.run("rw", "null"), Ok("\"ok\"".to_string()));
    let expected: Vec<String> =
        (0..2).map(|number| JobWriteKey::Order { job: JOB.to_string(), number }.stored().as_str().to_string()).collect();
    assert_eq!(server.job_keys(), expected);
    assert!(expected.iter().all(|key| key.len() == 43), "{expected:?}");
}

/// K3: a run again that makes another write at a place gets `key_reused`, with the message of the rule; the row keeps
/// the values of the first run.
#[test]
fn another_write_at_a_place_is_key_reused() {
    let (n1, owner) = (id("n1"), id("alice"));
    let server = server(&format!(
        "jobs.define('one', async ({{ payload }}) => {{
    await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: payload.title }})
    return 'ok'
}})
"
    ));
    assert_eq!(server.run("one", "{\"title\":\"a\"}"), Ok("\"ok\"".to_string()));
    match server.run("one", "{\"title\":\"b\"}") {
        Err(CallError::Thrown { code, message, .. }) => {
            assert_eq!(code.as_deref(), Some("key_reused"));
            assert!(message.contains(KEY_REUSED), "{message}");
        }
        other => panic!("the run again did not throw key_reused: {other:?}"),
    }
    assert_eq!(server.title("n1"), Some(Value::Text("a".to_string())));
}

/// K4: a write with its own key takes no order number: a run again that does not make it gets the stored answers of
/// the other writes.
#[test]
fn an_own_key_takes_no_number() {
    let (n3, owner) = (id("n3"), id("alice"));
    let server = server(&format!(
        "jobs.define('chance', async ({{ payload }}) => {{
    if (payload.chance) await db.create('notes/authors', {{ name: 'chance' }}, {{ key: 'chance-write-0001' }})
    const note = await db.create('notes/notes', {{ id: '{n3}', owner: '{owner}', private: false, title: 'three' }})
    return note.title
}})
"
    ));
    assert_eq!(server.run("chance", "{\"chance\":true}"), Ok("\"three\"".to_string()));
    let after = server.seq();
    assert_eq!(server.run("chance", "{\"chance\":false}"), Ok("\"three\"".to_string()));
    assert_eq!(server.seq(), after);
    assert_eq!(server.count(&authors()), 1);
}

/// K5: a `db.transaction` is one write, keyed at its commit: in a run again its callback runs, the commit answers the
/// stored number, and what the callback did is rolled back (one n4, one job of the enqueue).
#[test]
fn a_transaction_is_one_write_keyed_at_its_commit() {
    let (n4, owner) = (id("n4"), id("alice"));
    let server = server(&format!(
        "jobs.define('other', () => {{}})
jobs.define('tx', async () => {{
    await db.transaction(async (tx) => {{
        if ((await tx.get('notes/notes', '{n4}')) === null) await tx.create('notes/notes', {{ id: '{n4}', owner: '{owner}', private: false, title: 'four' }})
        await jobs.enqueue('other', {{}})
    }})
    return 'ok'
}})
"
    ));
    assert_eq!(server.run("tx", "null"), Ok("\"ok\"".to_string()));
    let after = server.seq();
    assert_eq!(server.run("tx", "null"), Ok("\"ok\"".to_string()));
    assert_eq!(server.seq(), after);
    assert_eq!((server.count(&notes()), server.jobs()), (1, 1));
}

/// K6: a key outside a job run (in a `before` hook, in a call with no job id) is a `TypeError` that names `key`; so is a
/// key that is not a write key (15 bytes, or a `:`).
#[test]
fn a_key_outside_a_job_is_a_type_error() {
    let owner = id("alice");
    let server = server(&format!(
        "const outcome = async (write) => {{
    try {{ await write(); return 'ok' }} catch (error) {{ return error instanceof TypeError && error.message.includes('key') ? 'type' : String(error) }}
}}
hooks.before('notes/notes', 'create', async ({{ db }}) => {{
    const seen = await outcome(() => db.create('notes/authors', {{ name: 'x' }}, {{ key: 'abcdefghijklmnop' }}))
    await db.create('notes/authors', {{ name: 'hook:' + seen }})
}})
jobs.define('keyed', async ({{ payload }}) => outcome(() => db.create('notes/authors', {{ name: 'k' }}, {{ key: payload.key }})))
jobs.define('note', async () => {{ await db.create('notes/notes', {{ owner: '{owner}', private: false, title: 'n' }}); return 'ok' }})
"
    ));
    assert_eq!(server.plain("keyed", "{\"key\":\"abcdefghijklmnop\"}"), Ok("\"type\"".to_string()));
    assert_eq!(server.run("keyed", "{\"key\":\"abcdefghijklmno\"}"), Ok("\"type\"".to_string()));
    assert_eq!(server.run("keyed", "{\"key\":\"abcdefghijklmno:\"}"), Ok("\"type\"".to_string()));
    assert_eq!(server.plain("note", "null"), Ok("\"ok\"".to_string()));
    let names: Vec<Value> = server
        .db
        .find_records(&Authority::Full, &authors(), None, &[], None)
        .unwrap()
        .into_iter()
        .filter_map(|row| row.get("name").cloned())
        .collect();
    assert_eq!(names, [Value::Text("hook:type".to_string())]);
}

/// K7: a write that the writer did not begin when its call ended took its number and stores no key: run 2 makes write
/// 0 and commits it one time.
#[test]
fn a_write_that_the_writer_did_not_begin_takes_its_number_and_stores_no_key() {
    let (n9, owner) = (id("n9"), id("alice"));
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ record }}) => {{ if (record.title === 'held') await __test.wait('w') }})
jobs.define('j', async () => {{ await db.create('notes/notes', {{ id: '{n9}', owner: '{owner}', private: false, title: 'late' }}); return 'ok' }})
"
    ));
    server.pool.gate_hooks_for_tests("w");
    let held = server.client_write_on_thread(vec![note("c1", "held")]);
    seen(&server.pool, "wait:w");
    let runtime = tokio_runtime();
    let job = server.job_run(&runtime, JOB, "j", "null");
    // The job holds its server session: its write goes to the writer, which the gate holds. Then its limit ends.
    wait_for(&server.pool, |counts| counts.server_sessions == 1);
    server.timer.advance(settings().call_limit);
    server.pool.wake_limits_for_tests();
    assert_eq!(within_guard(&job, "the end of run 1"), Err(CallError::Timeout(TimeoutOf::Call)));
    server.pool.open_for_tests("w");
    let first = within_guard(&held, "the held client write").unwrap();
    wait_for(&server.pool, |counts| counts.server_sessions == 0);
    assert!(server.job_keys().is_empty(), "a write that did not run stored its key");
    assert_eq!(server.title("n9"), None);
    assert_eq!(server.run("j", "null"), Ok("\"ok\"".to_string()));
    assert_eq!(server.seq(), first.seq + 1);
    assert_eq!(server.title("n9"), Some(Value::Text("late".to_string())));
}

/// K8: a guard of a `db.as(user)` write rejects write 0 in run 1; the job catches it. Run 2 gets the same rejection, and
/// the guard does not run again.
#[test]
fn a_rejected_write_of_a_job_gives_the_same_rejection_in_a_run_again() {
    let n1 = id("n1");
    let server = server(&format!(
        "hooks.guard('notes/notes', 'create', ({{ values }}) => {{ __test.mark('guard'); if (values.title === 'no') throw reject('no_title', 'no') }})
jobs.define('j', async ({{ payload }}) => {{
    try {{
        await db.as(payload.user).create('notes/notes', {{ id: '{n1}', owner: payload.user.id, private: false, title: 'no' }})
        return 'ran'
    }} catch (error) {{
        return error.code + ' ' + error.reason
    }}
}})
"
    ));
    let payload = format!("{{\"user\":{}}}", user_json(&alice()));
    assert_eq!(server.run("j", &payload), Ok("\"rejected no_title\"".to_string()));
    let marks = || server.pool.requests_for_tests().iter().filter(|text| text.as_str() == "mark:guard").count();
    assert_eq!(marks(), 1);
    assert_eq!(server.run("j", &payload), Ok("\"rejected no_title\"".to_string()));
    assert_eq!(marks(), 1, "the guard ran again");
    assert_eq!(server.count(&notes()), 0);
}
