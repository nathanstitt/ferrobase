//! The write keys of a job run (plan 2, Task 2B; spec sections 10.4 and 11.4): each write of a job run has a key from
//! the job id and its order number in the run, or a key that the job gave, so that a run again of the same job gets the
//! stored answer of each write that already committed, and that write does nothing.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. The pool and the
//! writer share a held timer: no limit comes by real time, and a test about a limit moves the timer. `HANG_GUARD` is a
//! failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookLimits, JobWriteKey, Op, Options, Origin, PackageName, Row, RowId, Schema,
    ServerCode, User, Value, WriteError, Written, test_id,
};
use ferrobase_js::{CallError, Pool, PoolSettings, TimeoutOf};
use support::{Events, TestTimer, bundle, collect_events, on_thread, seen, tokio_runtime, tokio_runtime_with, wait_for, within_guard};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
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
    ferrobase_data::test_user(test_id("alice"), "member")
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

/// The job id of the tests: a ULID, as the id of each row of `_jobs` is.
const JOB: &str = "01JKKEYSTEST00000000000000";

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    timer: Arc<TestTimer>,
}

fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 4 * support::CALL_MEMORY,
        ..PoolSettings::default()
    }
}

/// The server of `body`: a database in a temporary directory and a pool attached to it, on one held timer.
fn server(body: &str) -> Server {
    server_with(body, settings())
}

/// `server` with the pool `settings`.
fn server_with(body: &str, settings: PoolSettings) -> Server {
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{body}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), ..Options::default() };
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
        ferrobase_log::spawn_on(runtime.handle(), async move {
            let _ = sender.send(pool.run_job_for_tests(&job, &name, &payload).await);
        });
        receiver
    }

    /// One run of the job `name` of the job id `JOB`, and its result.
    fn run(&self, name: &str, payload: &str) -> Result<String, CallError> {
        let runtime = tokio_runtime();
        within_guard(&self.job_run(&runtime, JOB, name, payload), &format!("the end of a run of {name}"))
    }

    /// `run`, on a runtime whose threads send their events to `events`.
    fn run_logged(&self, events: &Events, name: &str, payload: &str) -> Result<String, CallError> {
        let runtime = tokio_runtime_with(events);
        within_guard(&self.job_run(&runtime, JOB, name, payload), &format!("the end of a run of {name}"))
    }

    /// The `requests_for_tests` entries that are `mark:<name>`.
    fn marks(&self, name: &str) -> usize {
        let mark = format!("mark:{name}");
        self.pool.requests_for_tests().iter().filter(|text| **text == mark).count()
    }

    /// A call of the job `name` that is not a job run: it has no job id, so its writes have no key.
    fn plain(&self, name: &str, payload: &str) -> Result<String, CallError> {
        let runtime = tokio_runtime();
        let (sender, receiver) = std::sync::mpsc::channel();
        let what = format!("the end of the call of {name}");
        let (pool, name, payload) = (self.pool.clone(), name.to_string(), payload.to_string());
        ferrobase_log::spawn_on(runtime.handle(), async move {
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
            let origin = Origin::new("job-keys-test".to_string(), Some(alice()));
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
    assert!(expected.iter().all(|key| key.len() == 38), "{expected:?}");
}

/// K3 (changed by the ruling after the review of Task 2B): a run again that makes another write at a place stops the
/// replay: that write goes out as a new write. Here it is a second create of n1, a row of the run, so it updates that
/// row (G130), not `key_reused`, and the server logs `job_replay_diverged` with the job id and the place. Mutation: a
/// hash mismatch is the answer (no divergence) → the code is `key_reused`.
#[test]
fn another_write_at_a_place_stops_the_replay() {
    let (n1, owner) = (id("n1"), id("alice"));
    let server = server(&format!(
        "jobs.define('one', async ({{ payload }}) => {{
    await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: payload.title }})
    return 'ok'
}})
"
    ));
    assert_eq!(server.run("one", "{\"title\":\"a\"}"), Ok("\"ok\"".to_string()));
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "one", "{\"title\":\"b\"}"), Ok("\"ok\"".to_string()));
    assert_eq!(server.title("n1"), Some(Value::Text("b".to_string())));
    let diverged = events.named("job_replay_diverged");
    assert_eq!(diverged.len(), 1, "{:?}", events.all());
    assert_eq!((diverged[0].field("job_id"), diverged[0].field("place")), (Some(JOB), Some("0")));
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

/// K5: a `db.transaction` is one write with one key: a run again that writes the same ops writes nothing (one n4, one
/// job of the enqueue).
#[test]
fn a_transaction_is_one_write_keyed_at_its_commit() {
    let (n4, owner) = (id("n4"), id("alice"));
    let server = server(&format!(
        "jobs.define('other', () => {{}})
jobs.define('tx', async () => {{
    await db.transaction(async (tx) => {{
        await tx.create('notes/notes', {{ id: '{n4}', owner: '{owner}', private: false, title: 'four' }})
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
    // The held client hook waits off the CPU while the job's call ends: the clock moves the wall time only, by a call
    // limit shorter than the wall limit for hooks, so no limit of the hook ends it.
    let call_limit = Duration::from_secs(1);
    assert!(call_limit < HookLimits::default().wall);
    let server = server_with(
        &format!(
            "hooks.before('notes/notes', 'create', async ({{ record }}) => {{ if (record.title === 'held') await __test.wait('w') }})
jobs.define('j', async () => {{ await db.create('notes/notes', {{ id: '{n9}', owner: '{owner}', private: false, title: 'late' }}); return 'ok' }})
"
        ),
        PoolSettings { call_limit, ..settings() },
    );
    server.pool.gate_hooks_for_tests("w");
    let held = server.client_write_on_thread(vec![note("c1", "held")]);
    seen(&server.pool, "wait:w");
    let runtime = tokio_runtime();
    let job = server.job_run(&runtime, JOB, "j", "null");
    // The job holds its server session: its write goes to the writer, which the gate holds. Then its limit ends: the
    // wall backstop, as the job waits off the CPU (ruling 14 of g88).
    wait_for(&server.pool, |counts| counts.server_sessions == 1);
    server.timer.advance_wall(ferrobase_js::call_backstop(call_limit));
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

/// P1 (review of Task 2B): in a job run, the id of a create with no id and `newId()` come from the job id and a counter
/// of the run, with the time part of the job id (its enqueue time): a run again makes the same ids, so its writes replay.
/// Outside a job run the ids are new for each call. Mutation: `newId()` of a job run is random → run 2 is a divergence
/// and makes two more authors.
#[test]
fn a_create_with_no_id_makes_the_same_id_in_a_run_again() {
    let server = server(
        "import { newId } from 'ferrobase:server'
jobs.define('ids', async ({ payload }) => {
    const a = await db.create('notes/authors', { name: 'a' })
    const b = newId()
    await db.batch([{ create: 'notes/authors', record: { name: 'b' } }])
    if (payload.fail) throw new Error('the run fails after its writes')
    return [a.id, b]
})
jobs.define('plain', async () => newId())
",
    );
    assert!(matches!(server.run("ids", "{\"fail\":true}"), Err(CallError::Thrown { .. })));
    let after = server.seq();
    let second = server.run("ids", "{\"fail\":false}").unwrap();
    assert_eq!((server.count(&authors()), server.seq()), (2, after), "a write of the run again was new");
    assert_eq!(server.run("ids", "{\"fail\":false}").unwrap(), second);
    let ids: Vec<String> = serde_json::from_str(&second).unwrap();
    // The create is write 0 (its id 0); the `newId()` comes before write 1.
    let want = [ferrobase_data::job_ulid(JOB, "w:0:0").unwrap(), ferrobase_data::job_ulid(JOB, "n:1:0").unwrap()];
    assert_eq!(ids, want);
    assert_ne!(server.plain("plain", "null").unwrap(), server.plain("plain", "null").unwrap());
}

/// P2 (review of Task 2B): a job whose writes depend on its reads. Run 1 deletes the first row that it found and fails;
/// run 2 finds the two other rows, so its write 0 is another delete: the replay stops there, both deletes go out as new
/// writes with no key, the job ends, and the server logs one `job_replay_diverged`. Mutation: a hash mismatch is the
/// answer → run 2 throws `key_reused`, for good.
#[test]
fn a_run_whose_writes_depend_on_its_reads_stops_the_replay_and_ends() {
    let server = server(
        "jobs.define('sweep', async ({ payload }) => {
    for (const row of await db.find('notes/notes')) {
        await db.delete('notes/notes', row.id)
        if (payload.fail) throw new Error('the run fails after its first delete')
    }
    return 'ok'
})
",
    );
    let rows = ["n1", "n2", "n3"].iter().map(|name| note(name, name)).collect();
    server.db.write_as(&Authority::Full, rows).unwrap();
    assert!(matches!(server.run("sweep", "{\"fail\":true}"), Err(CallError::Thrown { .. })));
    assert_eq!((server.count(&notes()), server.job_keys().len()), (2, 1));
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "sweep", "{\"fail\":false}"), Ok("\"ok\"".to_string()));
    assert_eq!(server.count(&notes()), 0);
    assert_eq!(server.job_keys().len(), 2, "each write of the diverged run has the key of its place");
    let diverged = events.named("job_replay_diverged");
    assert_eq!(diverged.len(), 1, "{:?}", events.all());
    assert_eq!((diverged[0].field("job_id"), diverged[0].field("place")), (Some(JOB), Some("0")));
}

/// P3 (review of Task 2B; spec 11.4): the job's own key is checked by the key only: a run again with other values gets
/// the stored answer, and nothing is written. Mutation: the payload hash is checked for an own key → a divergence, and
/// a second author.
#[test]
fn an_own_key_is_checked_by_the_key_only() {
    let server = server(
        "jobs.define('own', async ({ payload }) => (await db.create('notes/authors', { name: payload.name }, { key: 'own-write-key-0001' })).name)
",
    );
    assert_eq!(server.run("own", "{\"name\":\"a\"}"), Ok("\"a\"".to_string()));
    let after = server.seq();
    assert_eq!(server.run("own", "{\"name\":\"b\"}"), Ok("\"a\"".to_string()));
    assert_eq!((server.count(&authors()), server.seq()), (1, after));
}

/// P4 (review of Task 2B; spec 11.4): the job's own key of a `db.transaction` is looked up at its begin. A stored
/// answer is the answer: the callback does not run again, so no hook and no guard of its writes runs again, and
/// `db.transaction` returns the result of the first run. Mutation: the key is looked up at the commit only → the
/// callback runs again (two marks `body`).
#[test]
fn a_transaction_with_a_stored_own_key_does_not_run_its_callback_again() {
    let (n4, owner) = (id("n4"), id("alice"));
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async () => {{ __test.mark('hook') }})
jobs.define('tx', async ({{ payload }}) => {{
    const result = await db.transaction(async (tx) => {{
        __test.mark('body')
        await tx.create('notes/notes', {{ id: '{n4}', owner: '{owner}', private: false, title: 'four' }})
        return {{ made: 'n4' }}
    }}, {{ key: 'own-tx-write-key-0001' }})
    if (payload.fail) throw new Error('the run fails after its transaction')
    return result
}})
"
    ));
    assert!(matches!(server.run("tx", "{\"fail\":true}"), Err(CallError::Thrown { .. })));
    assert_eq!((server.marks("body"), server.marks("hook")), (1, 1));
    let after = server.seq();
    assert_eq!(server.run("tx", "{\"fail\":false}"), Ok("{\"made\":\"n4\"}".to_string()));
    assert_eq!((server.marks("body"), server.marks("hook")), (1, 1), "the callback or its hook ran again");
    assert_eq!((server.count(&notes()), server.seq()), (1, after));
}

/// G130: a loop that reads what remains and deletes it, one `db.transaction` for each batch, is cut at the time limit of
/// its call. The run again reads other rows at the same places: each transaction is new work and commits. Mutation: the
/// place alone answers for a transaction → the run again skips the first ten batches of the remaining rows.
#[test]
fn a_job_loop_cut_at_its_limit_and_run_again_deletes_every_row() {
    const BATCH: usize = 1000;
    const ROWS: usize = 20 * BATCH;
    let call_limit = Duration::from_secs(1);
    let server = server_with(
        &format!(
            "jobs.define('sweep', async ({{ payload }}) => {{
    let after = ''
    for (let batch = 0; ; batch++) {{
        if (payload.cut && batch === 10) await __test.wait('cut')
        const rows = await db.find('notes/notes', {{ where: {{ id: {{ _gt: after }} }}, orderBy: [{{ field: 'id', direction: 'asc' }}], limit: {BATCH} }})
        if (rows.length === 0) return 'ok'
        await db.transaction(async (tx) => {{ await tx.batch(rows.map((row) => ({{ delete: 'notes/notes', id: row.id }}))) }})
        after = rows[rows.length - 1].id
    }}
}})
"
        ),
        PoolSettings { call_limit, ..settings() },
    );
    for first in (0..ROWS).step_by(BATCH) {
        let rows = (first..first + BATCH).map(|number| note(&format!("row{number}"), "row")).collect();
        server.db.write_as(&Authority::Full, rows).unwrap();
    }
    let runtime = tokio_runtime();
    let job = server.job_run(&runtime, JOB, "sweep", "{\"cut\":true}");
    seen(&server.pool, "wait:cut");
    server.timer.advance_wall(ferrobase_js::call_backstop(call_limit));
    server.pool.wake_limits_for_tests();
    assert_eq!(within_guard(&job, "the end of run 1"), Err(CallError::Timeout(TimeoutOf::Call)));
    assert_eq!(server.count(&notes()), ROWS - 10 * BATCH);
    assert_eq!(server.run("sweep", "{\"cut\":false}"), Ok("\"ok\"".to_string()));
    assert_eq!(server.count(&notes()), 0, "rows remain after the run again");
}

/// G130: a run again whose transaction writes the same ops runs its callback, commits nothing and gets the stored
/// answer: also for a create with an id of the run or of the app, and for a delete of the row that the first run deleted.
#[test]
fn a_rerun_that_writes_the_same_ops_does_not_write_twice() {
    let (old, own, owner) = (id("old"), id("own"), id("alice"));
    let server = server(&format!(
        "jobs.define('same', async ({{ payload }}) => {{
    const result = await db.transaction(async (tx) => {{
        __test.mark('body')
        await tx.create('notes/notes', {{ owner: '{owner}', private: false, title: 'run id' }})
        await tx.create('notes/notes', {{ id: '{own}', owner: '{owner}', private: false, title: 'app id' }})
        await tx.delete('notes/notes', '{old}')
        return {{ run: payload.run }}
    }})
    if (payload.run === 1) throw new Error('the run fails after its transaction')
    return result
}})
"
    ));
    server.db.write_as(&Authority::Full, vec![note("old", "old")]).unwrap();
    assert!(matches!(server.run("same", "{\"run\":1}"), Err(CallError::Thrown { .. })));
    let (after, keys) = (server.seq(), server.job_keys());
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "same", "{\"run\":2}"), Ok("{\"run\":1}".to_string()));
    assert_eq!((server.marks("body"), server.seq()), (2, after));
    assert_eq!((server.count(&notes()), server.job_keys()), (2, keys));
    assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
}

/// G130: transactions with the same ops replay; the first one with other ops diverges, one time, and it and each later
/// one commit. Its create has the id that the first run made at that place, so it updates that row (spec 11.4).
#[test]
fn a_rerun_with_some_same_and_some_new_transactions() {
    let owner = id("alice");
    let server = server(&format!(
        "jobs.define('some', async ({{ payload }}) => {{
    for (const title of payload.titles) {{
        await db.transaction(async (tx) => {{ await tx.create('notes/notes', {{ owner: '{owner}', private: false, title }}) }})
    }}
    if (payload.fail) throw new Error('the run fails after its transactions')
    return 'ok'
}})
"
    ));
    assert!(matches!(server.run("some", "{\"titles\":[\"a\",\"b\",\"c\"],\"fail\":true}"), Err(CallError::Thrown { .. })));
    let keys = server.job_keys();
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "some", "{\"titles\":[\"a\",\"b\",\"x\",\"d\"],\"fail\":false}"), Ok("\"ok\"".to_string()));
    let mut titles: Vec<String> = server
        .db
        .find_records(&Authority::Full, &notes(), None, &[], None)
        .unwrap()
        .into_iter()
        .filter_map(|row| match row.get("title") {
            Some(Value::Text(title)) => Some(title.clone()),
            _ => None,
        })
        .collect();
    titles.sort();
    assert_eq!(titles, ["a", "b", "d", "x"]);
    assert_eq!(server.job_keys().len(), keys.len() + 1, "each transaction of the diverged run has the key of its place");
    let diverged = events.named("job_replay_diverged");
    assert_eq!(diverged.len(), 1, "{:?}", events.all());
    assert_eq!(diverged[0].field("place"), Some("2"));
}

/// G130 (I1): the authority of each read of a transaction is part of its hash. A run again that writes the same ops but
/// reads as another user diverges and gets its own result. Mutation: reads are not hashed → it gets the result of run 1.
#[test]
fn a_run_again_that_reads_as_another_user_gets_its_own_result() {
    let server = server(
        "jobs.define('who', async ({ payload }) => {
    const result = await db.transaction(async (tx) => {
        await tx.as(payload.user).find('notes/notes')
        await tx.create('notes/authors', { name: 'same' })
        return payload.run
    })
    if (payload.run === 1) throw new Error('the run fails after its transaction')
    return result
})
",
    );
    let bob = ferrobase_data::test_user(test_id("bob"), "member");
    let payload = |user: &User, run: u8| format!("{{\"user\":{},\"run\":{run}}}", user_json(user));
    assert!(matches!(server.run("who", &payload(&alice(), 1)), Err(CallError::Thrown { .. })));
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "who", &payload(&bob, 2)), Ok("2".to_string()));
    assert_eq!(server.count(&authors()), 1, "the create of the run updates its row");
    assert_eq!(events.named("job_replay_diverged").len(), 1, "{:?}", events.all());
}

/// G130 (I1): a transaction with no write stores no answer: a run again gets its own result. Mutation: the key of a
/// transaction with no write stores its result → the run again gets the result of run 1.
#[test]
fn a_transaction_with_no_write_runs_fresh_in_a_run_again() {
    let server = server(
        "jobs.define('look', async ({ payload }) => {
    const result = await db.transaction(async (tx) => {
        await tx.find('notes/notes')
        return payload.run
    })
    if (payload.run === 1) throw new Error('the run fails after its transaction')
    return result
})
",
    );
    assert!(matches!(server.run("look", "{\"run\":1}"), Err(CallError::Thrown { .. })));
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "look", "{\"run\":2}"), Ok("2".to_string()));
    assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
}

/// G130 (I2): one create-as-update rule. A transaction of a run again creates a row with a `newId()` id that a record
/// write of the run made: it updates that row. Mutation: a transaction converts only the creates of its own key →
/// `conflict`.
#[test]
fn a_transaction_create_of_a_row_that_a_record_write_of_the_run_made_updates_it() {
    let owner = id("alice");
    let server = server(&format!(
        "import {{ newId }} from 'ferrobase:server'
jobs.define('move', async ({{ payload }}) => {{
    const row = {{ id: newId(), owner: '{owner}', private: false, title: payload.title }}
    if (payload.tx) await db.transaction(async (tx) => {{ await tx.create('notes/notes', row) }})
    else await db.create('notes/notes', row)
    return row.id
}})
"
    ));
    let first = server.run("move", "{\"tx\":false,\"title\":\"a\"}").unwrap();
    assert_eq!(server.run("move", "{\"tx\":true,\"title\":\"b\"}"), Ok(first));
    assert_eq!(server.count(&notes()), 1);
}

/// G130: a create with an id of the app of a row that the run made: when the transaction of a run again writes other
/// values, it updates that row (the one rule of G118), and the next run replays it.
#[test]
fn a_diverged_transaction_create_with_an_id_of_the_app_updates_the_row_of_the_run() {
    let (own, owner) = (id("own"), id("alice"));
    let server = server(&format!(
        "jobs.define('own', async ({{ payload }}) => {{
    await db.transaction(async (tx) => {{ await tx.create('notes/notes', {{ id: '{own}', owner: '{owner}', private: false, title: payload.title }}) }})
    return 'ok'
}})
"
    ));
    assert_eq!(server.run("own", "{\"title\":\"a\"}"), Ok("\"ok\"".to_string()));
    assert_eq!(server.run("own", "{\"title\":\"b\"}"), Ok("\"ok\"".to_string()));
    assert_eq!(server.title("own"), Some(Value::Text("b".to_string())));
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "own", "{\"title\":\"b\"}"), Ok("\"ok\"".to_string()));
    assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
}

/// G130 (M2): a replayed transaction drops only the deletes that the first run made: a delete of another row that is
/// gone is `not_found`.
#[test]
fn a_run_again_drops_only_the_deletes_of_the_first_run() {
    let server = server(
        "jobs.define('drop', async ({ payload }) => {
    await db.transaction(async (tx) => { await tx.delete('notes/notes', payload.id) })
    return 'ok'
})
",
    );
    server.db.write_as(&Authority::Full, vec![note("one", "one")]).unwrap();
    let payload = |name: &str| format!("{{\"id\":\"{}\"}}", id(name));
    assert_eq!(server.run("drop", &payload("one")), Ok("\"ok\"".to_string()));
    match server.run("drop", &payload("never")) {
        Err(CallError::Thrown { code, .. }) => assert_eq!(code.as_deref(), Some("not_found")),
        other => panic!("a delete of a row that was never there succeeded: {other:?}"),
    }
}

/// G130 (M1): a write that a read guards writes other ops in a run again, so it diverges: the other writes of the
/// transaction commit again (here the enqueue, a second job).
#[test]
fn a_write_that_a_read_guards_makes_the_other_writes_again() {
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
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "tx", "null"), Ok("\"ok\"".to_string()));
    assert_eq!(events.named("job_replay_diverged").len(), 1, "{:?}", events.all());
    assert_eq!((server.count(&notes()), server.jobs()), (1, 2));
}

/// G130: the writes that a hook of a transaction makes are no writes of the job: a hook that writes another row in each
/// run does not stop the replay.
#[test]
fn a_write_of_a_hook_is_no_write_of_the_job() {
    let owner = id("alice");
    let server = server(&format!(
        "hooks.before('notes/notes', 'create', async ({{ db }}) => {{ await db.create('notes/authors', {{ name: 'hook' }}) }})
hooks.before('notes/notes', 'update', async ({{ db }}) => {{ await db.create('notes/authors', {{ name: 'hook' }}) }})
jobs.define('hooked', async () => {{
    await db.transaction(async (tx) => {{ await tx.create('notes/notes', {{ owner: '{owner}', private: false, title: 'h' }}) }})
    return 'ok'
}})
"
    ));
    assert_eq!(server.run("hooked", "null"), Ok("\"ok\"".to_string()));
    let after = server.seq();
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "hooked", "null"), Ok("\"ok\"".to_string()));
    assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
    assert_eq!((server.seq(), server.count(&authors())), (after, 1));
}

/// G130 (I3): a diverged record write replaces the key at its place in its commit. A run that stops just after it, and
/// runs again, replays it: no other commit and no `conflict`. Mutation: the diverged write has no key → run 3 writes
/// again.
#[test]
fn a_diverged_record_write_replaces_the_key_at_its_place() {
    let owner = id("alice");
    let server = server(&format!(
        "jobs.define('one', async ({{ payload }}) => {{
    await db.create('notes/notes', {{ owner: '{owner}', private: false, title: payload.title }})
    if (payload.fail) throw new Error('the run stops after its write')
    return 'ok'
}})
"
    ));
    assert!(matches!(server.run("one", "{\"title\":\"a\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    assert!(matches!(server.run("one", "{\"title\":\"b\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    let (after, keys) = (server.seq(), server.job_keys());
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "one", "{\"title\":\"b\",\"fail\":false}"), Ok("\"ok\"".to_string()));
    assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
    assert_eq!((server.seq(), server.job_keys(), server.count(&notes())), (after, keys, 1));
}

/// G130 (I3): a diverged write that changes no row replaces its key too. Mutation: a commit with no change keeps the
/// old key → run 3 diverges again.
#[test]
fn a_diverged_write_that_changes_nothing_replaces_the_key_at_its_place() {
    let (n1, owner) = (id("n1"), id("alice"));
    let server = server(&format!(
        "jobs.define('one', async ({{ payload }}) => {{
    if (payload.make) await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'a' }})
    else await db.update('notes/notes', '{n1}', {{ title: 'a' }})
    if (payload.fail) throw new Error('the run stops after its write')
    return 'ok'
}})
"
    ));
    assert!(matches!(server.run("one", "{\"make\":true,\"fail\":true}"), Err(CallError::Thrown { .. })));
    assert!(matches!(server.run("one", "{\"make\":false,\"fail\":true}"), Err(CallError::Thrown { .. })));
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "one", "{\"make\":false,\"fail\":false}"), Ok("\"ok\"".to_string()));
    assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
}

/// G130 (I3): as above for a `db.transaction`: the run after the diverged one replays it, with no second enqueue.
#[test]
fn a_diverged_transaction_replaces_the_key_at_its_place() {
    let owner = id("alice");
    let server = server(&format!(
        "jobs.define('other', () => {{}})
jobs.define('one', async ({{ payload }}) => {{
    await db.transaction(async (tx) => {{
        await tx.create('notes/notes', {{ owner: '{owner}', private: false, title: payload.title }})
        await jobs.enqueue('other', {{ title: payload.title }}, {{ delay: 60_000 }})
    }})
    if (payload.fail) throw new Error('the run stops after its transaction')
    return 'ok'
}})
"
    ));
    assert!(matches!(server.run("one", "{\"title\":\"a\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    assert!(matches!(server.run("one", "{\"title\":\"b\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    let (after, keys) = (server.seq(), server.job_keys());
    assert_eq!(server.jobs(), 2);
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "one", "{\"title\":\"b\",\"fail\":false}"), Ok("\"ok\"".to_string()));
    assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
    assert_eq!((server.jobs(), server.seq(), server.job_keys(), server.count(&notes())), (2, after, keys, 1));
}

/// G130 (I3): each write of a diverged run replaces the key of its place, also at the places after the divergence, so
/// the next run replays them all. Run 2 diverges at place 1 and writes places 1 and 2. Mutation: a write after the
/// divergence has no key → run 3 diverges at place 2 and enqueues again.
#[test]
fn every_write_of_a_diverged_run_replaces_the_key_of_its_place() {
    let (n1, owner) = (id("n1"), id("alice"));
    let server = server(&format!(
        "jobs.define('other', () => {{}})
jobs.define('one', async ({{ payload }}) => {{
    await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'first' }})
    await db.update('notes/notes', '{n1}', {{ title: payload.title }})
    await db.transaction(async (tx) => {{ await jobs.enqueue('other', {{ title: payload.title }}, {{ delay: 60_000 }}) }})
    if (payload.fail) throw new Error('the run stops after its writes')
    return 'ok'
}})
"
    ));
    assert!(matches!(server.run("one", "{\"title\":\"a\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    assert!(matches!(server.run("one", "{\"title\":\"b\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    let (after, keys) = (server.seq(), server.job_keys());
    assert_eq!((server.jobs(), keys.len()), (2, 3));
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "one", "{\"title\":\"b\",\"fail\":false}"), Ok("\"ok\"".to_string()));
    assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
    assert_eq!((server.jobs(), server.seq(), server.job_keys()), (2, after, keys));
    assert_eq!(server.title("n1"), Some(Value::Text("b".to_string())));
}

/// G130: after a divergence, a create with an id of the app of a row that an earlier run of the job made updates that
/// row (the one rule of G118), so a retry does not fail for ever. A row that another writer made stays, and the create
/// is a `conflict`. Mutation: only an id of `newId()` becomes an update → `conflict` at each run again.
#[test]
fn after_a_divergence_a_create_with_an_id_of_the_app_updates_the_row_of_the_run() {
    let (own, other, owner) = (id("own"), id("other"), id("alice"));
    let server = server(&format!(
        "jobs.define('one', async ({{ payload }}) => {{
    await db.create('notes/notes', {{ owner: '{owner}', private: false, title: payload.title }})
    await db.create('notes/notes', {{ id: payload.id, owner: '{owner}', private: false, title: payload.title }})
    return 'ok'
}})
"
    ));
    let payload = |title: &str, row: &str| format!("{{\"title\":\"{title}\",\"id\":\"{row}\"}}");
    assert_eq!(server.run("one", &payload("a", &own)), Ok("\"ok\"".to_string()));
    assert_eq!(server.run("one", &payload("b", &own)), Ok("\"ok\"".to_string()));
    assert_eq!((server.title("own"), server.count(&notes())), (Some(Value::Text("b".to_string())), 2));
    server.db.write_as(&Authority::Full, vec![note("other", "theirs")]).unwrap();
    match server.run("one", &payload("c", &other)) {
        Err(CallError::Thrown { code, .. }) => assert_eq!(code.as_deref(), Some("conflict")),
        result => panic!("the create replaced the row of another writer: {result:?}"),
    }
    assert_eq!(server.title("other"), Some(Value::Text("theirs".to_string())));
}

/// The job of the two tests below: a write whose title can differ, then, when the run does not stop between them, a
/// create with no id. `wrap` puts each write in the form of one path.
fn server_of_a_later_create(wrap: fn(&str) -> String) -> Server {
    let (n1, owner) = (id("n1"), id("alice"));
    let first = wrap(&format!("create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: payload.title }})"));
    let later = wrap(&format!("create('notes/notes', {{ owner: '{owner}', private: false, title: 'later' }})"));
    server(&format!(
        "jobs.define('one', async ({{ payload }}) => {{
    {first}
    if (payload.stop) throw new Error('the run stops after its first write')
    {later}
    if (payload.fail) throw new Error('the run stops after its second write')
    return 'ok'
}})
"
    ))
}

/// Run 1 stops after its first write. Run 2 diverges there, so its create with no id is new work with a random id, and
/// it stops after that commit. Run 3 gets that id for its create, so it replays run 2 and makes no second row.
fn a_run_again_takes_the_id_of_the_diverged_run(server: &Server) {
    assert!(matches!(server.run("one", "{\"title\":\"a\",\"stop\":true}"), Err(CallError::Thrown { .. })));
    assert!(matches!(server.run("one", "{\"title\":\"b\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    let (after, keys) = (server.seq(), server.job_keys());
    assert_eq!((server.count(&notes()), keys.len()), (2, 2));
    for _ in 0..2 {
        let events = collect_events();
        assert_eq!(server.run_logged(&events, "one", "{\"title\":\"b\"}"), Ok("\"ok\"".to_string()));
        assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
        assert_eq!((server.count(&notes()), server.seq(), server.job_keys()), (2, after, keys.clone()));
    }
}

/// G130 (ruling b), the record path. Mutation: run 3 takes the id of its own label → a second row.
#[test]
fn a_run_again_takes_the_ids_of_a_replaced_record_key() {
    a_run_again_takes_the_id_of_the_diverged_run(&server_of_a_later_create(|write| format!("await db.{write}")));
}

/// G130 (ruling b), the `db.transaction` path.
#[test]
fn a_run_again_takes_the_ids_of_a_replaced_transaction_key() {
    let wrap = |write: &str| format!("await db.transaction(async (tx) => {{ await tx.{write} }})");
    a_run_again_takes_the_id_of_the_diverged_run(&server_of_a_later_create(wrap));
}

/// The job of the two tests below: places 0 to 2 write `n0` (place 2 deletes `n1` with `del`), and place 3 creates
/// `n1`. Run 1 stops after place 3; run 2 diverges at place 1 and stops after place 2.
fn server_of_a_cut_run() -> Server {
    let (n0, n1, owner) = (id("n0"), id("n1"), id("alice"));
    let server = server(&format!(
        "jobs.define('one', async ({{ payload }}) => {{
    await db.create('notes/notes', {{ id: '{n0}', owner: '{owner}', private: false, title: 'x' }})
    await db.update('notes/notes', '{n0}', {{ title: payload.title }})
    if (payload.del) await db.delete('notes/notes', '{n1}')
    else await db.update('notes/notes', '{n0}', {{ title: payload.title }})
    if (payload.stop) throw new Error('the run stops after place 2')
    await db.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'r' }})
    if (payload.fail) throw new Error('the run stops after place 3')
    return 'ok'
}})
"
    ));
    assert!(matches!(server.run("one", "{\"title\":\"a\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    server
}

/// G130 (N1): the first commit of a diverged run removes the keys of the job above its place, so a later run does not
/// take the stored answer of run 1 for a create that it needs. Mutation: the key of place 3 stays → run 3 writes
/// nothing there, and `n1` stays deleted.
#[test]
fn a_diverged_run_removes_the_keys_of_the_places_above_it() {
    let server = server_of_a_cut_run();
    assert!(matches!(server.run("one", "{\"title\":\"b\",\"del\":true,\"stop\":true}"), Err(CallError::Thrown { .. })));
    assert_eq!((server.title("n1"), server.job_keys().len()), (None, 3));
    assert_eq!(server.run("one", "{\"title\":\"b\",\"del\":true}"), Ok("\"ok\"".to_string()));
    assert_eq!(server.title("n1"), Some(Value::Text("r".to_string())));
}

/// G130 (N1): the rows of the removed keys stay rows of the run: a create of one at a removed place updates it, so the
/// job does not fail for ever. Mutation: a run that only meets a replaced key creates → `conflict`.
#[test]
fn a_run_again_creates_at_a_removed_place_the_row_that_run_1_made() {
    let server = server_of_a_cut_run();
    assert!(matches!(server.run("one", "{\"title\":\"b\",\"stop\":true}"), Err(CallError::Thrown { .. })));
    assert_eq!(server.run("one", "{\"title\":\"b\"}"), Ok("\"ok\"".to_string()));
    assert_eq!((server.title("n1"), server.count(&notes())), (Some(Value::Text("r".to_string())), 2));
    // The key of the create that became an update has the hash of the create, so the next run replays it.
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "one", "{\"title\":\"b\"}"), Ok("\"ok\"".to_string()));
    assert!(events.named("job_replay_diverged").is_empty(), "{:?}", events.all());
}

/// G130 (N2): `generated` on an op of server code does nothing: at a replaced key its create keeps the id of the app.
/// Mutation: the field of the app is read → the create gets the stored id.
#[test]
fn server_code_cannot_mark_an_id_as_made_by_the_server() {
    let (n2, owner) = (id("n2"), id("alice"));
    let server = server(&format!(
        "jobs.define('one', async ({{ payload }}) => {{
    const record = {{ owner: '{owner}', private: false, title: payload.title }}
    const item = {{ create: 'notes/notes', record }}
    if (payload.app) {{
        record.id = '{n2}'
        item.generated = true
        Object.prototype.generated = true
    }}
    await db.batch([item])
    if (payload.fail) throw new Error('the run stops after its write')
    return 'ok'
}})
"
    ));
    assert!(matches!(server.run("one", "{\"title\":\"a\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    assert!(matches!(server.run("one", "{\"title\":\"b\",\"fail\":true}"), Err(CallError::Thrown { .. })));
    assert_eq!(server.run("one", "{\"title\":\"c\",\"app\":true}"), Ok("\"ok\"".to_string()));
    assert_eq!(server.title("n2"), Some(Value::Text("c".to_string())));
}

/// P5 (review of Task 2B): the authority of a write is part of its hash. Run 1 writes n1 as alice; run 2 writes the same
/// row with full authority: that is another write, so the replay stops, and the new write updates the row of the run.
/// Mutation: the hash has the ops only → run 2 replays the write of alice and returns `ok`.
#[test]
fn the_authority_is_part_of_the_hash_of_a_job_write() {
    let (n1, owner) = (id("n1"), id("alice"));
    let server = server(&format!(
        "jobs.define('who', async ({{ payload }}) => {{
    const view = payload.user === null ? db : db.as(payload.user)
    await view.create('notes/notes', {{ id: '{n1}', owner: '{owner}', private: false, title: 'w' }})
    if (payload.fail) throw new Error('the run fails after its write')
    return 'ok'
}})
"
    ));
    let as_alice = format!("{{\"user\":{},\"fail\":true}}", user_json(&alice()));
    assert!(matches!(server.run("who", &as_alice), Err(CallError::Thrown { .. })));
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "who", "{\"user\":null,\"fail\":false}"), Ok("\"ok\"".to_string()));
    assert_eq!(events.named("job_replay_diverged").len(), 1, "the write of alice was replayed: {:?}", events.all());
}

/// P6 (review of Task 2B): a transaction at the place of a stored record write is a divergence too: the transaction
/// replaces that key, and its create of the row that the first run made updates it. Mutation: the begin gives the
/// mismatch as the answer → `key_reused`.
#[test]
fn a_transaction_at_the_place_of_a_record_write_stops_the_replay() {
    let (n5, owner) = (id("n5"), id("alice"));
    let server = server(&format!(
        "jobs.define('shape', async ({{ payload }}) => {{
    const row = {{ id: '{n5}', owner: '{owner}', private: false, title: 'five' }}
    if (payload.tx) await db.transaction(async (tx) => {{ await tx.create('notes/notes', row) }})
    else await db.create('notes/notes', row)
    return 'ok'
}})
"
    ));
    assert_eq!(server.run("shape", "{\"tx\":false}"), Ok("\"ok\"".to_string()));
    let events = collect_events();
    assert_eq!(server.run_logged(&events, "shape", "{\"tx\":true}"), Ok("\"ok\"".to_string()));
    assert_eq!(events.named("job_replay_diverged").len(), 1, "{:?}", events.all());
    assert_eq!(server.job_keys().len(), 1);
}

/// P7 (the ruling after Task 3, and the create-as-update ruling of 2026-12-10): run 2 creates a note with no id and
/// other values than run 1 at write 0: the write diverges; its id is the id of the run, whose row run 1 made, so the
/// create becomes an update of that row (no `conflict`, one note, with the values of run 2); a later `newId()` is
/// random (its time part is not the one of the job id). Mutation: the ids stay fixed after a divergence and the create
/// stays a create → run 2 throws `conflict`.
#[test]
fn after_a_divergence_the_ids_of_the_run_are_random() {
    let (owner, first) = (id("alice"), ferrobase_data::job_ulid(JOB, "w:0:0").unwrap());
    let server = server(&format!(
        "import {{ newId }} from 'ferrobase:server'
jobs.define('one', async ({{ payload }}) => {{
    const note = await db.create('notes/notes', {{ owner: '{owner}', private: false, title: payload.title }})
    return [note.id, newId()]
}})
"
    ));
    let ids = |result: Result<String, CallError>| -> Vec<String> { serde_json::from_str(&result.unwrap()).unwrap() };
    let run1 = ids(server.run("one", "{\"title\":\"a\"}"));
    assert_eq!(run1[0], first);
    let run2 = ids(server.run("one", "{\"title\":\"b\"}"));
    assert_eq!(server.count(&notes()), 1);
    assert_eq!(run2[0], first, "the create of the run became an update of the row of run 1");
    let later = &run2[1];
    assert!(ferrobase_data::is_ulid(later) && later[..10] != JOB[..10], "a newId() after the divergence is fixed: {run2:?}");
}
