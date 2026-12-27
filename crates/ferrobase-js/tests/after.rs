//! `after` hooks (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.4, 7.5, 7.7 and 9.4; plan g88): each commit
//! stores one row of `_jobs` (kind `after`) for each change with an `after` hook, in the transaction of the write, and
//! the after runner (a `Jobs` of the kind `After`) runs each row on a place of a shared thread, with the attempts of a
//! job. A row names its hook by its package, its ordinal and its fingerprint (the hash of the source text of the
//! function of `hooks.after`, which the build adds: `support::bundle` runs that step); the runner runs it on the
//! current generation.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on the
//! after runner (`Jobs::idle`, a hold of the runner), on `Pool::wait_for_counts`, on a request that the pool's test
//! server recorded, or on a gate that it opens. `HANG_GUARD` is a failure path only. Each server has a `TestClock` that
//! only the test moves, and the tests run on a runtime of two workers: the runner is a task of the test's runtime, and a
//! test thread that blocks on a wait must not stop it.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookLimits, Op, Options, Origin, PackageName, Row, RowId, Schema, ServerCode,
    SqlValue, TestClock, User, Value, WriteError, Written, test_id,
};
use ferrobase_js::{Bundle, JobSettings, Jobs, JobsPoolSource, LoadError, Pool, PoolError, PoolSettings};
use support::{CALL_MEMORY, Events, HANG_GUARD, TestTimer, bundle, collect_events, seen, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "meta": { "type": "json", "required": false },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "authors": {
            "fields": {
                "name": { "type": "text", "required": true },
                "user": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "comments": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "required": true, "onDelete": "cascade" },
                "text": { "type": "text", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const BUNDLE: &str = r"
import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record, user, seq }) => {
    await db.create('notes/authors', { name: `${record.title}:${user.id}:${seq}`, user: user.id })
})
hooks.after('notes/notes', 'delete', async ({ record }) => {
    await db.create('notes/authors', { name: `deleted:${record.title}`, user: record.owner })
})
";

/// The start of the clock of the database.
const START_MS: i64 = 1_000_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn notes() -> CollectionName {
    CollectionName::parse("notes/notes").unwrap()
}

fn authors() -> CollectionName {
    CollectionName::parse("notes/authors").unwrap()
}

fn comments() -> CollectionName {
    CollectionName::parse("notes/comments").unwrap()
}

fn alice() -> User {
    ferrobase_data::test_user(test_id("alice"), "member")
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// The insert of the note `id` (a test id) with `title`, owned by the user `owner`.
fn insert_note(id: &str, title: &str, owner: &str) -> Op {
    Op::Insert {
        collection: notes(),
        row: [("id".to_string(), text(&test_id(id))), ("title".to_string(), text(title)), ("owner".to_string(), text(&test_id(owner)))]
            .into(),
    }
}

/// The server of a test: a database in a temporary directory on a `TestClock`, the pool attached to it (so its commits
/// store the `after` runs of the pool), and the after runner. The events of the log of the pool's threads and of the
/// runner are in `events`. The pool and the writer share `timer`, a held timer (`TestTimer::held`): no limit comes by
/// real time. A test about a limit moves the timer; a test about a retry moves the clock.
struct Server {
    dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    after: Arc<Jobs>,
    clock: TestClock,
    events: Events,
    timer: Arc<TestTimer>,
    limits: HookLimits,
    settings: PoolSettings,
    jobs: JobSettings,
}

/// The settings of the tests: two write runtimes, one shared thread of 8 places, the default limits (which the held
/// timer holds), and at most 8 `after` runs at one time.
fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 8 * CALL_MEMORY,
        after_calls: 8,
        ..PoolSettings::default()
    }
}

fn server(schema_json: &str, code: &str) -> Server {
    server_with(schema_json, code, settings(), HookLimits::default())
}

/// A server with the pool `settings` and the hook limits `limits` for the pool and the database, on one held timer.
fn server_with(schema_json: &str, code: &str, settings: PoolSettings, limits: HookLimits) -> Server {
    let jobs = JobSettings::for_after(&settings);
    server_full(schema_json, code, settings, limits, jobs)
}

/// `server_with` with the settings `jobs` of the after runner.
fn server_full(schema_json: &str, code: &str, settings: PoolSettings, limits: HookLimits, jobs: JobSettings) -> Server {
    assert_eq!(schema_json, SCHEMA, "the tests of this file have one schema");
    let dir = ferrobase_testlog::private_tempdir();
    let events = collect_events();
    let timer = TestTimer::held();
    let clock = TestClock::at(START_MS);
    let (db, pool, after) = open(&dir, code, &settings, limits, jobs, &timer, &clock, true);
    Server { dir, db, pool, after, clock, events, timer, limits, settings, jobs }
}

/// Opens the database of `dir` (with the tables of the schema when `fresh`), starts the pool of `code`, attaches it, and
/// starts the after runner with `jobs`.
#[allow(clippy::too_many_arguments)]
fn open(
    dir: &tempfile::TempDir,
    code: &str,
    settings: &PoolSettings,
    limits: HookLimits,
    jobs: JobSettings,
    timer: &Arc<TestTimer>,
    clock: &TestClock,
    fresh: bool,
) -> (Arc<Database>, Arc<Pool>, Arc<Jobs>) {
    let pool_settings = PoolSettings { guard_limits: limits, ..settings.clone() };
    let pool = match Pool::start_with_timer(bundle(code), Arc::new(schema()), pool_settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let options = Options {
        durability: Durability::Off,
        hook_limits: limits,
        hook_timer: timer.clone(),
        clock: Arc::new(clock.clone()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    if fresh {
        let ddl = data_support::ddl(&schema());
        db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    }
    let db = Arc::new(db);
    pool.attach(db.clone());
    let after = support::after_runner_with(&pool, &db, jobs);
    (db, pool, after)
}

impl Server {
    /// A client write of `user`, as the sync server makes it: the session, the guards, then the write.
    fn write(&self, user: &User, ops: Vec<Op>) -> Result<Written, WriteError> {
        let mut session = self.pool.session(&ops).map_err(|_| WriteError::Busy)?;
        let origin = Origin::client("after-test".to_string(), user.clone());
        if let Some(session) = session.as_mut() {
            let old = vec![None; ops.len()];
            self.pool.guard(session.as_mut(), user, &origin, &ops, &old)?;
        }
        self.db.write_keyed_with(&Authority::User(user.clone()), origin, None, ops, session)
    }

    /// Stops the after runner, the pool and the database, and opens them again on the same directory with `code`: a
    /// stop and a start of the server.
    fn restart(self, code: &str) -> Server {
        let Server { dir, db, pool, after, clock, events, timer, limits, settings, jobs } = self;
        drop(after);
        drop(pool);
        db.shutdown().unwrap();
        drop(db);
        let (db, pool, after) = open(&dir, code, &settings, limits, jobs, &timer, &clock, false);
        Server { dir, db, pool, after, clock, events, timer, limits, settings, jobs }
    }

    /// The names of the rows of `notes/authors`, in order.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .db
            .find_records(&Authority::Full, &authors(), None, &[], None)
            .unwrap()
            .into_iter()
            .filter_map(|row| match row.get("name") {
                Some(Value::Text(name)) => Some(name.clone()),
                _ => None,
            })
            .collect();
        names.sort();
        names
    }

    fn count(&self, collection: &CollectionName) -> usize {
        self.db.find_records(&Authority::Full, collection, None, &[], None).unwrap().len()
    }

    fn get(&self, collection: &CollectionName, id: &str) -> Option<Row> {
        self.db.get_record(&Authority::Full, collection, &RowId::from(test_id(id))).unwrap()
    }

    /// The `after` rows of `_jobs`, as (id, name, state, attempts), in the order of their ids.
    fn after_rows(&self) -> Vec<(String, String, String, i64)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT id, name, state, attempts FROM _jobs WHERE kind = 'after' ORDER BY id")?;
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect()
            })
            .unwrap()
    }

    /// The events of the log whose message starts with `name`.
    fn events(&self, name: &str) -> Vec<ferrobase_testlog::Event> {
        self.events.named(name)
    }

    /// Waits until the after runner has no row that runs or is due.
    async fn settle(&self) {
        support::settle(&self.after).await;
    }

    /// Swaps the code of the pool to `code`: a new generation, whose `after` hooks the commits store from now on.
    fn swap(&self, code: &str) {
        self.pool.swap(bundle(code)).unwrap();
    }
}

/// The value of the field `name` of `event`.
fn field(event: &ferrobase_testlog::Event, name: &str) -> String {
    event.field(name).unwrap_or_else(|| panic!("the event has no field {name}: {event:?}")).to_string()
}

/// After runner settings with `attempts` and the retry delay `retry_base` (0: a retry is due at once).
fn attempts(attempts: u32, retry_base: Duration) -> JobSettings {
    JobSettings { attempts, retry_base, ..JobSettings::for_after(&settings()) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_hook_runs_after_the_commit_with_record_user_and_seq() {
    let server = server(SCHEMA, BUNDLE);
    let written = server.write(&alice(), vec![insert_note("n1", "first", "alice")]).unwrap();
    server.settle().await;
    let authors = server.db.find_records(&Authority::Full, &authors(), None, &[], None).unwrap();
    assert_eq!(authors.len(), 1, "{:?} {:?}", server.after_rows(), server.events.all());
    assert_eq!(authors[0]["name"], text(&format!("first:{}:{}", test_id("alice"), written.seq)));
    assert!(server.after_rows().is_empty(), "a done run deletes its row");
}

/// Merge item M1: a write by a package session (kind `package`, with its package and reason) stores a run that runs,
/// and the hook sees the package and the reason of the session. Mutation: the writer stores only `kind` and `mfa`, or
/// the runner does not know the kind `package` → the run fails closed as `after_hook_invalid` and no author is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_run_of_a_write_by_a_package_session_runs() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ user }) => {
    const { kind, mfa, package: from, reason } = user.session
    await db.create('notes/authors', { name: `${kind}:${mfa}:${from}:${reason}`, user: user.id })
})
",
    );
    let mut user = alice();
    user.session = ferrobase_data::SessionValues {
        kind: ferrobase_data::SessionKindValue::Package,
        mfa: false,
        package: Some("demo".to_string()),
        reason: Some("share link".to_string()),
    };
    server.write(&user, vec![insert_note("n1", "first", "alice")]).unwrap();
    server.settle().await;
    let events = server.events.all();
    assert!(!format!("{events:?}").contains("after_hook_invalid"), "{events:?}");
    assert_eq!(server.names(), ["package:false:demo:share link"], "{:?} {events:?}", server.after_rows());
    assert!(server.after_rows().is_empty(), "a done run deletes its row");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_write_result_does_not_wait_for_the_after_hook() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await __test.wait('hold')
    await db.create('notes/authors', { name: record.title })
})
",
    );
    // The write returns while the gate of its hook is closed: the order of these two events is the proof.
    server.write(&alice(), vec![insert_note("n1", "first", "alice")]).unwrap();
    seen(&server.pool, "wait:hold");
    assert!(server.names().is_empty());
    assert_eq!(server.after.running(), 1);
    server.pool.open_for_tests("hold");
    server.settle().await;
    assert_eq!(server.names(), ["first"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_gets_the_deleted_record_and_an_update_gets_old() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'update', async ({ record, old }) => {
    await db.create('notes/authors', { name: `${old.title}->${record.title}` })
})
hooks.after('notes/notes', 'delete', async ({ record, old }) => {
    await db.create('notes/authors', { name: `deleted:${record.title}:${old === undefined ? 'no old' : 'old'}` })
})
",
    );
    let id = RowId::from(test_id("n1"));
    server.write(&alice(), vec![insert_note("n1", "a", "alice")]).unwrap();
    let set: Row = [("title".to_string(), text("b"))].into();
    server.write(&alice(), vec![Op::Update { collection: notes(), id: id.clone(), set }]).unwrap();
    server.write(&alice(), vec![Op::Delete { collection: notes(), id }]).unwrap();
    server.settle().await;
    assert_eq!(server.names(), ["a->b", "deleted:b:no old"]);
}

/// The code of the backlog tests: a hook at a gate, so the first run holds the one permit of the runner.
const GATED: &str = "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await __test.wait('hold')
    await db.create('notes/authors', { name: record.title })
})
";

/// Ruling 10 of g88: above the backlog level the runner logs `after_hook_backlog` (`warn`, with the count and the level)
/// one time in its period, and drops no run. Mutation: a check of the level at each claim, with no period → three or
/// more events.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_backlog_warning_is_logged_once_above_the_level() {
    let pool_settings = PoolSettings { after_backlog: 2, after_calls: 1, ..settings() };
    let jobs = JobSettings::for_after(&pool_settings);
    let server = server_full(SCHEMA, GATED, pool_settings, HookLimits::default(), jobs);
    server.write(&alice(), vec![insert_note("n1", "n1", "alice")]).unwrap();
    seen(&server.pool, "wait:hold");
    for id in ["n2", "n3", "n4", "n5"] {
        server.write(&alice(), vec![insert_note(id, id, "alice")]).unwrap();
    }
    server.pool.open_for_tests("hold");
    server.settle().await;
    let backlog = server.events("after_hook_backlog");
    assert_eq!(backlog.len(), 1, "{backlog:?}");
    assert_eq!(backlog[0].level, tracing::Level::WARN);
    assert_eq!(field(&backlog[0], "level"), "2");
    let waiting: usize = field(&backlog[0], "waiting").parse().unwrap();
    assert!(waiting > 2, "the warning names a count above the level: {waiting}");
}

/// Ruling 10 of g88: the period of the backlog warning is 60 s of the clock. A second backlog after the period gives a
/// second warning. Mutation: one warning for the life of the runner (no period) → one event.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backlog_after_the_period_logs_a_second_warning() {
    let code = "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await __test.wait(record.title.startsWith('b') ? 'second' : 'first')
    await db.create('notes/authors', { name: record.title })
})
";
    let pool_settings = PoolSettings { after_backlog: 2, after_calls: 1, ..settings() };
    let jobs = JobSettings::for_after(&pool_settings);
    let server = server_full(SCHEMA, code, pool_settings, HookLimits::default(), jobs);
    for (prefix, gate) in [("a", "first"), ("b", "second")] {
        server.write(&alice(), vec![insert_note(&format!("{prefix}1"), &format!("{prefix}1"), "alice")]).unwrap();
        seen(&server.pool, &format!("wait:{gate}"));
        for index in 2..=5 {
            let id = format!("{prefix}{index}");
            server.write(&alice(), vec![insert_note(&id, &id, "alice")]).unwrap();
        }
        server.pool.open_for_tests(gate);
        server.settle().await;
        if prefix == "a" {
            assert_eq!(server.events("after_hook_backlog").len(), 1, "the first backlog");
            server.clock.advance(Duration::from_secs(60));
        }
    }
    assert_eq!(server.names().len(), 10, "{:?}", server.names());
    assert_eq!(server.events("after_hook_backlog").len(), 2, "a second backlog after the period");
}

/// Ruling 10 of g88: no run is dropped above the backlog level; each of them runs. Mutation: a run above the level is
/// dropped (the old backlog) → fewer authors than notes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_run_is_dropped_above_the_backlog_level() {
    let pool_settings = PoolSettings { after_backlog: 2, after_calls: 1, ..settings() };
    let jobs = JobSettings::for_after(&pool_settings);
    let server = server_full(SCHEMA, GATED, pool_settings, HookLimits::default(), jobs);
    server.write(&alice(), vec![insert_note("n1", "n1", "alice")]).unwrap();
    seen(&server.pool, "wait:hold");
    let ops: Vec<Op> = (2..=10).map(|index| insert_note(&format!("n{index}"), &format!("n{index}"), "alice")).collect();
    server.write(&alice(), ops).unwrap();
    server.pool.open_for_tests("hold");
    server.settle().await;
    assert_eq!(server.names().len(), 10, "{:?}", server.names());
    assert!(server.after_rows().is_empty());
}

/// With one attempt (ruling 9 of g88: the attempts of a job), a throw and a time-out keep the write, end the row
/// `failed` and log `after_hook_failed` with the outcome and the reason. Each hook wrote one row at its start: no run was
/// made again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_throw_and_a_timeout_keep_the_write_and_fail_the_row_at_the_last_attempt() {
    let server = server_full(
        SCHEMA,
        "import { hooks, db, reject } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await db.create('notes/authors', { name: record.title })
    if (record.title === 'loop') { __test.block('loop'); for (;;) {} }
    if (record.title === 'wait') await __test.wait('never')
    if (record.title === 'throw') throw new Error('the hook throws')
    if (record.title === 'reject') throw reject('no_way', 'the hook rejects')
})
",
        settings(),
        HookLimits::default(),
        attempts(1, Duration::from_secs(10)),
    );
    let loop_gate = server.pool.shared_gate_for_tests(0, "loop");
    let mut outcomes = Vec::new();
    for title in ["loop", "throw", "reject", "wait"] {
        let seq = server.write(&alice(), vec![insert_note(title, title, "alice")]).unwrap().seq;
        if title == "loop" {
            // The loop's turn began at the gate: the test moves the held timer past the turn limit (1 s), which is
            // shorter than the call limit, and opens the gate.
            seen(&server.pool, "block:loop");
            server.timer.advance(settings().turn_limit);
            loop_gate.send(()).unwrap();
        }
        if title == "wait" {
            seen(&server.pool, "wait:never");
            server.pool.end_limits_for_tests();
        }
        server.settle().await;
        let failed: Vec<_> =
            server.events("after_hook_failed").into_iter().filter(|event| event.field("seq") == Some(seq.to_string().as_str())).collect();
        assert_eq!(failed.len(), 1, "{title}: {failed:?}");
        assert_eq!(failed[0].level, tracing::Level::ERROR);
        assert_eq!((field(&failed[0], "collection"), field(&failed[0], "operation")), ("notes/notes".to_string(), "create".to_string()));
        outcomes.push((title, field(&failed[0], "outcome"), field(&failed[0], "reason")));
    }
    assert_eq!(
        outcomes,
        [
            ("loop", "timeout".to_string(), "turn".to_string()),
            ("throw", "error".to_string(), String::new()),
            ("reject", "error".to_string(), String::new()),
            ("wait", "timeout".to_string(), "call".to_string()),
        ]
    );
    assert_eq!(server.names(), ["loop", "reject", "throw", "wait"]);
    assert_eq!(server.count(&notes()), 4, "each write stays");
    let states: Vec<String> = server.after_rows().into_iter().map(|(_, _, state, _)| state).collect();
    assert_eq!(states, ["failed", "failed", "failed", "failed"]);
    assert_eq!(server.after.after_failures(), (4, 4));
}

/// Ruling 14 of g88: the CPU limit of an `after` run on its shared thread counts the CPU time of its own turns only, so
/// time off its turns does not count. The `before` hook of the run's write holds its write runtime while the test
/// timer moves the CPU clocks of all runtime threads (the shared thread too) by two call limits, below the wall
/// backstop of three. The run waits for its write off its turns, and ends well. The test shows that this time does not
/// count; it does not tell the CPU time of the hook from other CPU time of the thread, as the test timer moves the
/// clocks of all runtime threads. Mutation: the meter counts the thread CPU time since the first turn of the run → it
/// ends `cpu`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hooks_of_a_shared_calls_writes_do_not_count_in_its_budget() {
    let hour = Duration::from_secs(3600);
    let limits = HookLimits { record: hour, commit: hour, transaction: hour, wall: hour, ..HookLimits::default() };
    let server = server_with(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.before('notes/authors', 'create', async () => { await __test.wait('hook') })
hooks.after('notes/notes', 'create', async ({ record }) => {
    await db.create('notes/authors', { name: record.title })
})
",
        settings(),
        limits,
    );
    server.pool.gate_hooks_for_tests("hook");
    server.write(&alice(), vec![insert_note("n1", "first", "alice")]).unwrap();
    seen(&server.pool, "wait:hook");
    server.timer.advance(settings().call_limit * 2);
    server.pool.wake_limits_for_tests();
    server.pool.open_for_tests("hook");
    server.settle().await;
    assert_eq!(server.names(), ["first"], "{:?}", server.events("after_hook_failed"));
    assert!(server.after_rows().is_empty(), "the run did not end done: {:?}", server.after_rows());
}

/// Ruling 9 of g88: a run that throws at its first attempt runs again at the retry time, and the effect of the second
/// attempt is there. The test moves the clock past `retry_base`. Mutation: a failed attempt ends the row `failed` →
/// no `second` author.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_that_throws_once_runs_again_and_its_effect_is_there() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record, run }) => {
    if (run.attempt === 1) throw new Error('the first attempt throws')
    await db.create('notes/authors', { name: `second:${record.title}` })
})
",
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    server.settle().await;
    let again = server.events("after_hook_attempt_failed");
    assert_eq!(again.len(), 1, "{again:?}");
    assert_eq!(again[0].level, tracing::Level::WARN);
    assert!(server.names().is_empty());
    server.clock.advance(JobSettings::for_after(&settings()).retry_base);
    server.settle().await;
    assert_eq!(server.names(), ["second:one"]);
    assert!(server.after_rows().is_empty());
    assert!(server.events("after_hook_failed").is_empty());
}

/// Ruling 9 of g88: a hook that always throws ends `failed` after the attempts of the runner: `after_hook_failed` one
/// time and `after_hook_attempt_failed` for each attempt before the last. Mutation: the last attempt logs
/// `after_hook_attempt_failed` → three of them and no `after_hook_failed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_that_always_throws_ends_failed_after_job_attempts() {
    let server = server_full(
        SCHEMA,
        "import { hooks } from 'ferrobase:server'
hooks.after('notes/notes', 'create', () => { throw new Error('always') })
",
        settings(),
        HookLimits::default(),
        attempts(3, Duration::ZERO),
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    server.settle().await;
    let rows = server.after_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].2.as_str(), rows[0].3), ("failed", 3));
    assert_eq!(server.events("after_hook_failed").len(), 1);
    assert_eq!(server.events("after_hook_attempt_failed").len(), 2);
    assert_eq!(server.after.after_failures(), (1, 3));
    assert_eq!(server.count(&notes()), 1, "the write stays");
}

/// Ruling 8 of g88: the `after` rows are on disk. The runner holds its first claim (a row `running`) with 100 rows that
/// wait; the server stops and starts again; each of the 101 runs runs. Mutation: no recovery of the `running` rows of
/// the kind `after` at the start → 100 authors.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_rows_survive_a_restart() {
    let code = "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => { await db.create('notes/authors', { name: record.title }) })
";
    let server = server(SCHEMA, code);
    server.after.hold_claims_for_tests();
    let ops: Vec<Op> = (1..=101).map(|index| insert_note(&format!("n{index}"), &format!("n{index:03}"), "alice")).collect();
    server.write(&alice(), ops).unwrap();
    if tokio::time::timeout(HANG_GUARD, server.after.held_claims_for_tests(1)).await.is_err() {
        panic!("the runner made no claim in {HANG_GUARD:?}");
    }
    let states: Vec<String> = server.after_rows().into_iter().map(|(_, _, state, _)| state).collect();
    assert_eq!(states.iter().filter(|state| *state == "running").count(), 1);
    assert_eq!(states.iter().filter(|state| *state == "waiting").count(), 100);
    let server = server.restart(code);
    server.settle().await;
    assert_eq!(server.names().len(), 101, "each run ran after the restart");
    assert!(server.after_rows().is_empty());
    assert_eq!(server.events("after_hook_recovered").len(), 1);
}

/// Review minor 1 of Task 3: a run that a stop cut at its last attempt is failed at the start, and it is a failed run as
/// one that fails at its last attempt: the `error` event `after_hook_failed` with its row id, the counts of
/// `after_failures`, and the recovery line names the row. Mutation: the recovery fails the row with no event → no
/// `after_hook_failed` and the counts (0, 0).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_that_the_recovery_fails_is_a_failed_run() {
    let code = "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => { await db.create('notes/authors', { name: record.title }) })
";
    let server = server_full(SCHEMA, code, settings(), HookLimits::default(), attempts(1, Duration::from_secs(1)));
    server.after.hold_claims_for_tests();
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    if tokio::time::timeout(HANG_GUARD, server.after.held_claims_for_tests(1)).await.is_err() {
        panic!("the runner made no claim in {HANG_GUARD:?}");
    }
    let id = server.after_rows()[0].0.clone();
    let server = server.restart(code);
    server.settle().await;
    assert!(server.names().is_empty(), "the failed run does not run again");
    assert_eq!(server.after_rows().iter().map(|row| row.2.as_str()).collect::<Vec<_>>(), ["failed"]);
    let failed = server.events("after_hook_failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!((failed[0].level, field(&failed[0], "run_id")), (tracing::Level::ERROR, id.clone()));
    assert_eq!(server.after.after_failures(), (1, 1));
    let recovered = server.events("after_hook_recovered");
    assert_eq!((field(&recovered[0], "failed"), field(&recovered[0], "failed_ids")), ("1".to_string(), id));
}

/// Ruling 7 of g88: the writes of an `after` run have keys of the run (`run.id`), so a retried run does not repeat an
/// insert that committed at an earlier attempt. Mutation: an `after` run has no run id (`jobRun` false) → a second
/// author.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_run_does_not_repeat_a_committed_insert() {
    let server = server_full(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record, run }) => {
    await db.create('notes/authors', { name: record.title })
    if (run.attempt === 1) throw new Error('after the insert')
})
",
        settings(),
        HookLimits::default(),
        attempts(2, Duration::ZERO),
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    server.settle().await;
    assert_eq!(server.events("after_hook_attempt_failed").len(), 1);
    assert_eq!(server.names(), ["one"], "the second attempt did not insert again");
    assert!(server.after_rows().is_empty(), "the second attempt ended the row");
}

/// The context of an `after` run has `run: { id, attempt }`: the id of its row, the same at each attempt; the field of
/// the ULID of its ids is not in it. Mutation: the runner gives no `run` → the hook throws a `TypeError` at each attempt,
/// and no mark is seen. Mutation: `runCall` keeps `__afterIds` → the marks end in `true`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_context_has_run_id_and_attempt() {
    let server = server(
        SCHEMA,
        "import { hooks } from 'ferrobase:server'
hooks.after('notes/notes', 'create', (context) => {
    const run = context.run
    __test.mark(`run:${run.id}:${run.attempt}:${'__afterIds' in context}`)
    if (run.attempt === 1) throw new Error('again')
})
",
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    server.settle().await;
    let rows = server.after_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let id = rows[0].0.clone();
    seen(&server.pool, &format!("mark:run:{id}:1:false"));
    server.clock.advance(JobSettings::for_after(&settings()).retry_base);
    server.settle().await;
    seen(&server.pool, &format!("mark:run:{id}:2:false"));
}

/// G145: `run.committedAt` is the time of the commit (`_jobs.created_at`, the writer's clock), and it is the same at
/// each attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_has_the_commit_time() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ run }) => {
    if (run.attempt === 1) throw new Error(`at:${run.committedAt}`)
    await db.create('notes/authors', { name: `${run.attempt}:${run.committedAt}` })
})
",
    );
    server.clock.advance(Duration::from_secs(5));
    let committed = START_MS + 5_000;
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    server.settle().await;
    let (created, error): (i64, String) = server
        .db
        .read_for_tests(|conn| {
            conn.query_row("SELECT created_at, error FROM _jobs WHERE kind = 'after'", [], |row| Ok((row.get(0)?, row.get(1)?)))
        })
        .unwrap();
    assert_eq!(created, committed);
    assert!(error.contains(&format!("at:{committed}")), "{error}");
    server.clock.advance(JobSettings::for_after(&settings()).retry_base);
    server.settle().await;
    assert_eq!(server.names(), [format!("2:{committed}")]);
}

/// Ruling 11 of g88: `settled` holds only for a row that runs or is due; a row that waits for a later retry does not hold
/// it. Mutation: `idle` counts each `waiting` row → the wait fails at its hang guard.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settled_ignores_a_row_that_waits_for_a_later_retry() {
    let server = server(
        SCHEMA,
        "import { hooks } from 'ferrobase:server'
hooks.after('notes/notes', 'create', () => { throw new Error('later') })
",
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    server.settle().await;
    let rows = server.after_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].2.as_str(), rows[0].3), ("waiting", 1));
}

/// Item m7 of the branch review: when the writer refuses the end of an `after` run (a storage error), the row stays
/// `running` until the next start, and `settled` resolves (the claim count drops). The runner counts the run as a failed
/// run, so `settled` reports it, and it logs the `error` event `after_hook_end_lost`. A trigger of the test refuses the
/// delete of the row (the end `Done`). Red before the fix: `after_failures()` is (0, 0) with the row still `running`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_end_of_a_run_counts_as_a_failed_run() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => { await db.create('notes/authors', { name: record.title }) })
",
    );
    server
        .db
        .with_writer(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER test_refuse_after_end BEFORE DELETE ON _jobs WHEN OLD.kind = 'after' \
                 BEGIN SELECT RAISE(ABORT, 'the test refuses the end of the run'); END",
            )
        })
        .unwrap()
        .unwrap();
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    server.settle().await;
    assert_eq!(server.names(), ["one"], "the hook ran");
    let rows = server.after_rows();
    assert_eq!(rows.iter().map(|row| row.2.as_str()).collect::<Vec<_>>(), ["running"], "the end was not stored");
    assert_eq!(server.after.after_failures(), (1, 1), "settled reports the lost end");
    let lost = server.events("after_hook_end_lost");
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert_eq!((lost[0].level, field(&lost[0], "run_id")), (tracing::Level::ERROR, rows[0].0.clone()));
}

/// The helpers of the fingerprint tests: each call of `hooks.after` is on its own line, so its fingerprint is the same
/// in each bundle that keeps these lines; the last line picks the hooks and their order.
const FIRST_SECOND: &str = "import { hooks, db } from 'ferrobase:server'
const first = () => hooks.after('notes/notes', 'create', async ({ record }) => { await db.create('notes/authors', { name: `first:${record.title}` }) })
const second = () => hooks.after('notes/notes', 'create', async ({ record }) => { await db.create('notes/authors', { name: `second:${record.title}` }) })
";

/// Ruling 3 of g88: a row runs the hook of its fingerprint in the current generation, also when the new table has
/// another hook at its ordinal. The row of `first` (ordinal 0) waits at the swap to a table of `second` then `first`.
/// Mutation: the runner takes the hook of the ordinal alone → `second:one`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reordered_hook_runs_by_fingerprint() {
    let server = server(SCHEMA, &format!("{FIRST_SECOND}first()\n"));
    server.after.hold_claims_for_tests();
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    if tokio::time::timeout(HANG_GUARD, server.after.held_claims_for_tests(1)).await.is_err() {
        panic!("the runner made no claim in {HANG_GUARD:?}");
    }
    server.swap(&format!("{FIRST_SECOND}second(); first()\n"));
    server.after.release_claims_for_tests();
    server.settle().await;
    assert_eq!(server.names(), ["first:one"]);
}

/// The hook that the tests of ruling B edit, with the text `name` in its body.
fn named_hook(name: &str) -> String {
    format!(
        "hooks.after('notes/notes', 'create', async ({{ record }}) => {{ await db.create('notes/authors', {{ name: `{name}:${{record.title}}` }}) }})\n"
    )
}

/// Writes one note while the claims of the after runner are held, does `swap`, and lets the runs go.
async fn write_then_swap(server: &Server, swap: impl FnOnce(&Server)) {
    server.after.hold_claims_for_tests();
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    if tokio::time::timeout(HANG_GUARD, server.after.held_claims_for_tests(1)).await.is_err() {
        panic!("the runner made no claim in {HANG_GUARD:?}");
    }
    swap(server);
    server.after.release_claims_for_tests();
    server.settle().await;
}

/// Ruling B of g88: a new import line and a comment above a hook change no text of its function, so its fingerprint
/// stays and its pending row runs. Mutation: the fingerprint of the call site (the first rule of Task 3) → the site
/// moved, and the row ends gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_above_a_hook_still_runs_its_pending_row() {
    let hook = named_hook("kept");
    let server = server(SCHEMA, &format!("import {{ hooks, db }} from 'ferrobase:server'\n{hook}"));
    write_then_swap(&server, |server| {
        server.swap(&format!(
            "import {{ hooks, db }} from 'ferrobase:server'\nimport {{ log }} from 'ferrobase:server'\n// a line above\n{hook}"
        ));
    })
    .await;
    assert_eq!(server.names(), ["kept:one"]);
    assert!(server.events("after_hook_gone").is_empty());
}

/// Ruling B of g88: two hooks of one pair change places in the file, under a new hook. Each pending row runs the hook of
/// its own function text, and the new hook runs no pending row. Mutation: the fingerprint of the call site → the row of
/// `first` finds the new hook at its old site (`third:one`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swap_of_two_hooks_runs_each_pending_row_on_its_own_hook() {
    let prelude = "import { hooks, db } from 'ferrobase:server'\n";
    let (first, second, third) = (named_hook("first"), named_hook("second"), named_hook("third"));
    let server = server(SCHEMA, &format!("{prelude}{first}{second}"));
    write_then_swap(&server, |server| server.swap(&format!("{prelude}{third}{second}{first}"))).await;
    let mut names = server.names();
    names.sort_unstable();
    assert_eq!(names, ["first:one", "second:one"]);
}

/// Ruling B of g88: an edit of the body of a hook gives another fingerprint: its pending row ends `done` with the `warn`
/// event `after_hook_gone`, and no hook runs. Mutation: the fingerprint of the call site → the body changed on the same
/// line, so the row runs the new body (`edited:one`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edited_hook_body_ends_its_pending_row_as_gone() {
    let prelude = "import { hooks, db } from 'ferrobase:server'\n";
    let server = server(SCHEMA, &format!("{prelude}{}", named_hook("old")));
    write_then_swap(&server, |server| server.swap(&format!("{prelude}{}", named_hook("edited")))).await;
    assert!(server.names().is_empty(), "{:?}", server.names());
    assert!(server.after_rows().is_empty(), "the gone run is done");
    let gone = server.events("after_hook_gone");
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert_eq!(gone[0].level, tracing::Level::WARN);
    assert_eq!(
        (field(&gone[0], "collection"), field(&gone[0], "operation"), field(&gone[0], "ordinal")),
        ("notes/notes".to_string(), "create".to_string(), "0".to_string())
    );
}

/// The code and the message of the registration error of the start of a pool of `bundle`, or a text that says what came
/// instead.
fn load_refusal(bundle: Bundle) -> Result<(&'static str, String), String> {
    match Pool::start(bundle, Arc::new(schema()), settings()) {
        Err(PoolError::Load(LoadError::Registration { code, message, .. })) => Ok((code, message)),
        Err(other) => Err(format!("another error: {other}")),
        Ok(_) => Err("the bundle loaded".to_string()),
    }
}

/// Fix round 2 of Task 3: the build gives each `hooks.after` call a hash or stops, so a hook with no hash (or with a
/// fourth argument of the app that is not a hash) is a bundle that no build made. Its load is refused
/// (`after_hook_fingerprint`), and no hook has an empty fingerprint. Red before the fix: each bundle loads.
#[test]
fn a_hook_with_no_fingerprint_stops_the_load() {
    let notes = || PackageName::parse("notes").unwrap();
    let bare = format!("import {{ hooks, db }} from 'ferrobase:server'\n{}", named_hook("bare"));
    let upper =
        format!("import {{ hooks }} from 'ferrobase:server'\nhooks.after('notes/notes', 'create', () => {{}}, '{}')\n", "A".repeat(64));
    for code in [bare, upper] {
        let refused = load_refusal(Bundle::single(notes(), code.clone(), None, "no-hash"));
        let Ok((refused, message)) = refused else { panic!("{code}: {refused:?}") };
        assert_eq!(refused, "after_hook_fingerprint", "{message}");
        // Minor 2 of fix round 3: the message says what to write, not which tool to run.
        assert!(message.contains("hooks.after(") && message.contains("ferrobase:server"), "{message}");
        assert!(!message.contains("build"), "{message}");
    }
}

/// Final controller ruling of fix round 2: two registrations of one function (one fingerprint) on one package,
/// collection and operation are a load error, `after_hook_duplicate`, that names the file and the line of both. The
/// twins load: the same function on two operations, and two functions on one operation. Red before the fix: the bundle
/// loads.
#[test]
fn a_second_registration_of_one_function_on_one_collection_and_operation_stops_the_load() {
    let prelude = "import { hooks, db } from 'ferrobase:server'
const onCreate = async ({ record }) => { await db.create('notes/authors', { name: record.title }) }
const onOther = async ({ record }) => { await db.create('notes/authors', { name: `other:${record.title}` }) }
";
    let twice = format!("{prelude}hooks.after('notes/notes', 'create', onCreate)\nhooks.after('notes/notes', 'create', onCreate)\n");
    let refused = load_refusal(bundle(&twice));
    let Ok((refused, message)) = refused else { panic!("{refused:?}") };
    assert_eq!(refused, "after_hook_duplicate", "{message}");
    assert!(message.contains("server/notes.js:4:") && message.contains("server/notes.js:5:"), "{message}");
    for code in [
        format!("{prelude}hooks.after('notes/notes', 'create', onCreate)\nhooks.after('notes/notes', 'update', onCreate)\n"),
        format!("{prelude}hooks.after('notes/notes', 'create', onCreate)\nhooks.after('notes/notes', 'create', onOther)\n"),
    ] {
        if let Err(error) = Pool::start(bundle(&code), Arc::new(schema()), settings()) {
            panic!("the twin must load: {error}\n{code}");
        }
    }
}

/// The TinyCld form: a function that registers one inline arrow in a loop over its entries, with the operation a value
/// of the loop and a value that the arrow captures; a set keeps each operation to one registration. The last argument
/// of `register` is the order of the loop.
fn loop_code(entries: &str) -> String {
    format!(
        "import {{ hooks, db }} from 'ferrobase:server'
const onChange = async (tag, {{ record }}) => {{ await db.create('notes/authors', {{ name: `${{tag}}:${{record.title}}` }}) }}
function register(collection, entries) {{
    const seen = new Set()
    for (const [on, tag] of entries) {{
        if (seen.has(on)) continue
        seen.add(on)
        hooks.after(collection, on, (args) => onChange(tag, args))
    }}
}}
register('notes/notes', {entries})
"
    )
}

/// Writes a create and an update of the note `n1` while the claims of the after runner are held, then restarts the
/// server with `code`, and gives the server when its runs ended.
async fn create_update_then_restart(server: Server, code: &str) -> Server {
    server.after.hold_claims_for_tests();
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    let set: Row = [("title".to_string(), text("two"))].into();
    server.write(&alice(), vec![Op::Update { collection: notes(), id: RowId::from(test_id("n1")), set }]).unwrap();
    if tokio::time::timeout(HANG_GUARD, server.after.held_claims_for_tests(1)).await.is_err() {
        panic!("the runner made no claim in {HANG_GUARD:?}");
    }
    assert_eq!(server.after_rows().len(), 2, "{:?}", server.after_rows());
    let server = server.restart(code);
    server.settle().await;
    server
}

/// Controller ruling of fix round 2 (the TinyCld loop): one arrow that a loop registers for `create` and for `update`
/// has one fingerprint, on two keys. Each key has its own ordinal 0, so after a restart each pending row runs on the
/// registration of its own operation, with the value that it captured. The `seen` set drops the third entry: no
/// second registration on `create`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_arrow_registered_in_a_loop_for_two_operations_runs_each_pending_row_on_its_own_registration_after_a_restart() {
    let code = loop_code("[['create', 'made'], ['update', 'changed'], ['create', 'again']]");
    let server = create_update_then_restart(server(SCHEMA, &code), &code).await;
    assert_eq!(server.names(), ["changed:two", "made:one"]);
    assert!(server.after_rows().is_empty(), "{:?}", server.after_rows());
    assert!(server.events("after_hook_gone").is_empty());
}

/// As the test above, with the order of the loop changed at the restart: each key still has one registration at its
/// ordinal 0 with the same fingerprint, so each row still runs the registration of its own operation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_arrow_registered_in_a_loop_in_another_order_still_runs_each_pending_row_on_its_own_registration() {
    let code = loop_code("[['create', 'made'], ['update', 'changed']]");
    let reordered = loop_code("[['update', 'changed'], ['create', 'made']]");
    let server = create_update_then_restart(server(SCHEMA, &code), &reordered).await;
    assert_eq!(server.names(), ["changed:two", "made:one"]);
    assert!(server.events("after_hook_gone").is_empty());
}

/// Ruling 3 of g88: a row whose hook the current table no longer has ends `done` with `after_hook_gone` (`warn`, with
/// the package, the collection, the operation and the ordinal): it never runs again and is not failed. Mutation: an
/// unknown hook ends the row `failed` → a `failed` row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_hook_ends_done_with_after_hook_gone() {
    let server = server(SCHEMA, BUNDLE);
    server.after.hold_claims_for_tests();
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    if tokio::time::timeout(HANG_GUARD, server.after.held_claims_for_tests(1)).await.is_err() {
        panic!("the runner made no claim in {HANG_GUARD:?}");
    }
    server.swap("import { hooks } from 'ferrobase:server'\n");
    server.after.release_claims_for_tests();
    server.settle().await;
    assert!(server.after_rows().is_empty(), "{:?}", server.after_rows());
    let gone = server.events("after_hook_gone");
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert_eq!(gone[0].level, tracing::Level::WARN);
    assert_eq!(field(&gone[0], "package"), "notes");
    assert_eq!(server.after.after_failures(), (0, 0));
    assert!(server.names().is_empty());
}

/// Ruling 8 of g88: a job runner claims only rows of the kind `job`, so it never runs an `after` row; the after runner
/// does. Mutation: a claim of any kind → the job runner runs the row, and the author is there before the after runner
/// starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_runner_never_runs_an_after_row() {
    let server = server(
        SCHEMA,
        "import { hooks, db, jobs } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => { await db.create('notes/authors', { name: record.title }) })
jobs.define('tick', () => {})
",
    );
    // Only the job runner runs: the after runner of the server stops first.
    let Server { dir, db, pool, after, clock, events: _events, timer: _timer, .. } = server;
    drop(after);
    let jobs = Jobs::start(pool.clone(), db.clone(), JobSettings::for_pool(&settings())).unwrap();
    let ops = vec![insert_note("n1", "one", "alice")];
    db.write_keyed_with(&Authority::Full, Origin::new("kind".to_string(), None), None, ops, None).unwrap();
    let job = ferrobase_data::NewJob { package: "notes".into(), name: "tick".into(), payload: "{}".into(), key: None, delay_ms: 0 };
    db.enqueue_job(&Origin::new("kind".to_string(), None), job, None).unwrap();
    if tokio::time::timeout(HANG_GUARD, jobs.ended_for_tests(1)).await.is_err() {
        panic!("the job did not run in {HANG_GUARD:?}");
    }
    support::settle(&jobs).await;
    let state: (String, i64) = db
        .read_for_tests(|conn| {
            conn.query_row("SELECT state, attempts FROM _jobs WHERE kind = 'after'", [], |row| Ok((row.get(0)?, row.get(1)?)))
        })
        .unwrap();
    assert_eq!(state, ("waiting".to_string(), 0), "the job runner did not claim the after row");
    assert!(db.find_records(&Authority::Full, &authors(), None, &[], None).unwrap().is_empty());
    // The twin: the after runner runs it.
    let after = support::after_runner(&pool, &db);
    support::settle(&after).await;
    assert_eq!(db.find_records(&Authority::Full, &authors(), None, &[], None).unwrap().len(), 1);
    drop((jobs, after, pool, db, clock, dir));
}

/// Ruling 8 of g88: the due time of the job runner is that of the rows of the kind `job`. A due `after` row does not
/// make a job runner claim again and again: it is idle while the row waits, with no claim of it. Mutation: the job runner
/// reads the due time of each kind → it claims at once again after each empty claim, and `idle` never holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_due_after_row_does_not_wake_the_job_runner_in_a_loop() {
    let server = server(SCHEMA, BUNDLE);
    let Server { dir, db, pool, after, clock, events, timer: _timer, .. } = server;
    drop(after);
    let jobs = Jobs::start(pool.clone(), db.clone(), JobSettings::for_pool(&settings())).unwrap();
    let ops = vec![insert_note("n1", "one", "alice")];
    db.write_keyed_with(&Authority::Full, Origin::new("due".to_string(), None), None, ops, None).unwrap();
    support::settle(&jobs).await;
    assert_eq!(jobs.ended(), 0);
    assert!(events.named("job_claim_failed").is_empty());
    let waiting: i64 = db
        .read_for_tests(|conn| {
            conn.query_row("SELECT count(*) FROM _jobs WHERE kind = 'after' AND state = 'waiting'", [], |row| row.get(0))
        })
        .unwrap();
    assert_eq!(waiting, 1, "the row of the create hook waits, unclaimed");
    drop((jobs, pool, db, clock, dir));
}

/// Ruling 45 and ruling 4 of g88: a pool that defers its `after` hooks (the seed pool of an in-place run) does not
/// replace the set of the database at its attach: the commits store the runs of the hooks of the pool of the backend.
/// Mutation: `attach` publishes also when the pool defers → the row names the hook of the seed pool's line 4, which the
/// pool of the backend does not have, and the run ends gone with no author.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_in_place_seed_pool_does_not_replace_the_after_set() {
    let server = server(SCHEMA, BUNDLE);
    let seed_code = "import { hooks, db } from 'ferrobase:server'
// the hook of the seed pool is on a line
// where the code of the backend has no hook
hooks.after('notes/notes', 'create', async () => { await db.create('notes/authors', { name: 'seed-pool' }) })
";
    let seed_pool = Pool::start_with_timer(bundle(seed_code), Arc::new(schema()), settings(), server.timer.clone()).unwrap();
    seed_pool.defer_after_hooks();
    seed_pool.attach(server.db.clone());
    let written = server.write(&alice(), vec![insert_note("n1", "first", "alice")]).unwrap();
    server.settle().await;
    assert_eq!(server.names(), [format!("first:{}:{}", test_id("alice"), written.seq)]);
    drop(seed_pool);
}

/// Ruling 30 of plan 4c with ruling 8 of g88: the drain of an old pool waits for the `after` runs on it
/// (`Jobs::ended_on`), and a run that starts after the source gives the new pool runs there. Mutation: `ended_on` does
/// not count the runs of the after runner → it resolves while the run waits at its gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_drain_of_an_old_pool_waits_for_its_after_runs() {
    let dir = ferrobase_testlog::private_tempdir();
    let timer = TestTimer::held();
    let clock = TestClock::at(START_MS);
    let old = Pool::start_with_timer(bundle(GATED), Arc::new(schema()), settings(), timer.clone()).unwrap();
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), clock: Arc::new(clock.clone()), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    old.attach(db.clone());
    let current = Arc::new(std::sync::Mutex::new(old.clone()));
    let source: JobsPoolSource = {
        let current = current.clone();
        Arc::new(move || current.lock().unwrap().clone())
    };
    let after = Jobs::start_with_source(source, db.clone(), JobSettings::for_after(&settings())).unwrap();
    db.write_keyed_with(&Authority::Full, Origin::new("drain".to_string(), None), None, vec![insert_note("n1", "one", "alice")], None)
        .unwrap();
    seen(&old, "wait:hold");
    let new = Pool::start_with_timer(bundle(BUNDLE), Arc::new(schema()), settings(), timer.clone()).unwrap();
    new.defer_after_hooks();
    new.attach(db.clone());
    *current.lock().unwrap() = new.clone();
    new.publish_after_hooks();
    let mut drained = Box::pin(after.ended_on(&old));
    assert!(futures_util::FutureExt::now_or_never(&mut drained).is_none(), "the drain did not wait for the run on the old pool");
    assert_eq!(after.running_on(&old), 1);
    old.open_for_tests("hold");
    if tokio::time::timeout(HANG_GUARD, drained).await.is_err() {
        panic!("the drain did not end in {HANG_GUARD:?}");
    }
    support::settle(&after).await;
    let names: Vec<Value> = db
        .find_records(&Authority::Full, &authors(), None, &[], None)
        .unwrap()
        .into_iter()
        .filter_map(|row| row.get("name").cloned())
        .collect();
    assert_eq!(names, [text("one")]);
    drop((after, old, new, db, dir));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_by_raw_sql_only_fires_no_after_hook_and_a_cascaded_row_fires_one() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'update', async ({ record }) => {
    await db.create('notes/authors', { name: `updated:${record.title}` })
})
hooks.after('notes/comments', 'delete', async ({ record }) => {
    await db.create('notes/authors', { name: `cascade:${record.text}` })
})
",
    );
    let comment = Op::Insert {
        collection: comments(),
        row: [("id".to_string(), text(&test_id("c1"))), ("note".to_string(), text(&test_id("n1"))), ("text".to_string(), text("hi"))]
            .into(),
    };
    server.write(&alice(), vec![insert_note("n1", "a", "alice"), comment]).unwrap();
    let origin = Origin::new("raw".to_string(), None);
    let raw = server.db.sql(
        origin,
        "UPDATE notes_notes SET title = ? WHERE id = ?",
        &[SqlValue::Text("raw".to_string()), SqlValue::Text(test_id("n1"))],
    );
    assert!(raw.is_ok(), "{raw:?}");
    server.settle().await;
    assert!(server.names().is_empty(), "a change by raw SQL fired an after hook: {:?}", server.names());
    assert_eq!(server.get(&notes(), "n1").and_then(|row| row.get("title").cloned()), Some(text("raw")));
    // The twin: a record write of the same row fires the hook.
    let set: Row = [("title".to_string(), text("b"))].into();
    server.write(&alice(), vec![Op::Update { collection: notes(), id: RowId::from(test_id("n1")), set }]).unwrap();
    server.write(&alice(), vec![Op::Delete { collection: notes(), id: RowId::from(test_id("n1")) }]).unwrap();
    server.settle().await;
    assert!(server.get(&comments(), "c1").is_none(), "the foreign key deleted the comment");
    assert_eq!(server.names(), ["cascade:hi", "updated:b"]);
}

/// Review Focus 4. Mutation: the depth not passed from the commit to the run (the run's origin keeps the depth of the
/// commit) → each run writes at depth 0, the chain never ends, and the test fails at the hang guard of `settle`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_hook_that_writes_its_own_collection_stops_at_the_depth_limit() {
    let limits = HookLimits { depth: 3, ..HookLimits::default() };
    let server = server_with(
        SCHEMA,
        "import { hooks, db, newId } from 'ferrobase:server'
hooks.after('notes/notes', 'create', ({ record }) => db.create('notes/notes', { ...record, id: newId() }))
",
        settings(),
        limits,
    );
    server.write(&alice(), vec![insert_note("n1", "loop", "alice")]).unwrap();
    server.settle().await;
    assert_eq!(server.count(&notes()), 4, "the notes of the depths 0 to 3; {:?}", server.events("after_hook_failed"));
    let depth = server.events("after_hook_depth");
    assert_eq!(depth.len(), 1, "{depth:?}");
    assert_eq!(depth[0].level, tracing::Level::ERROR);
    assert_eq!(field(&depth[0], "chain").matches("notes/notes").count(), 4, "{depth:?}");
    assert!(server.events("after_hook_failed").is_empty(), "{:?}", server.events("after_hook_failed"));
    assert!(server.events("after_hook_attempt_failed").is_empty(), "{:?}", server.events("after_hook_attempt_failed"));
    assert!(server.after_rows().is_empty());
}

/// The guard of part 1c in a small form: the marks table and the changes table that `guard_auth` needs.
const GUARD: ferrobase_data::AuthGuard = ferrobase_data::AuthGuard {
    private_tables: &["_marks", "_changes"],
    users_columns: &[],
    changes_table: "_changes",
    trigger_insert_tables: &[],
    marks_table: "_marks",
    triggers: &[],
    trigger_tables: &[],
    trigger_columns: &[],
};

/// Ruling 3 of the merge of 3a into 1c: the writes of an `after` hook of an impersonation write carry its mark, so
/// the commit of the hook has a row of the marks table too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_writes_of_an_after_hook_of_an_impersonation_write_carry_its_mark() {
    let server = server(SCHEMA, BUNDLE);
    let ddl = "CREATE TABLE _marks (seq INTEGER PRIMARY KEY NOT NULL, session TEXT NOT NULL, actor TEXT NOT NULL, \
               user TEXT NOT NULL, at INTEGER NOT NULL) STRICT; \
               CREATE TABLE _changes (n INTEGER PRIMARY KEY AUTOINCREMENT, user TEXT NOT NULL, kind TEXT NOT NULL) STRICT;";
    server.db.with_writer(move |conn| conn.execute_batch(ddl)).unwrap().unwrap();
    server.db.guard_auth(GUARD).unwrap();
    let acting = User { session: ferrobase_data::SessionValues::of(ferrobase_data::SessionKindValue::Impersonation, false), ..alice() };
    let mark = ferrobase_data::CommitMark { session: "s1".into(), actor: test_id("root").into(), user: test_id("alice").into() };
    let ops = vec![insert_note("n1", "first", "alice")];
    let session = server.pool.session(&ops).unwrap_or_else(|_| panic!("no session"));
    let origin = Origin::new("marked".to_string(), Some(acting.clone()));
    let written = server.db.write_keyed_marked_with(&Authority::User(acting), origin, None, ops, session, Some(mark)).unwrap();
    server.settle().await;
    assert_eq!(server.count(&authors()), 1, "the after hook ran");
    let seqs: Vec<i64> = server
        .db
        .auth_read(|conn| conn.prepare("SELECT seq FROM _marks ORDER BY seq")?.query_map([], |row| row.get(0))?.collect())
        .unwrap();
    let first = i64::try_from(written.seq).unwrap();
    assert_eq!(seqs, vec![first, first + 1], "a mark for the client's commit and one for the commit of its after hook");
}

/// Task 1 review, item 1 (spec 9.2): the `user` of an `after` hook is the user of the commit, and its writes have full
/// authority with no caller: the `before` hook of such a write and the `after` hook of its commit get `user` = `null`.
/// Mutation: the run's origin keeps the commit's caller → the names are `one:user>user` and `nested:user`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_writes_of_an_after_hook_have_no_user_for_their_hooks() {
    let owner = test_id("alice");
    let server = server(
        SCHEMA,
        &format!(
            "import {{ hooks, db }} from 'ferrobase:server'
const who = (user) => (user === null ? 'null' : 'user')
hooks.after('notes/notes', 'create', async ({{ record, user }}) => {{
    if (record.title.startsWith('nested')) return
    await db.create('notes/authors', {{ name: `${{record.title}}:${{who(user)}}` }})
}})
hooks.before('notes/authors', 'create', ({{ record, user }}) => {{ record.name = `${{record.name}}>${{who(user)}}` }})
hooks.after('notes/authors', 'create', async ({{ user }}) => {{
    await db.create('notes/notes', {{ title: `nested:${{who(user)}}`, owner: '{owner}' }})
}})
"
        ),
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    server.settle().await;
    assert_eq!(server.names(), ["one:user>null"]);
    let rows = server.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap();
    let titles: Vec<Value> = rows.into_iter().filter_map(|row| row.get("title").cloned()).collect();
    assert!(titles.contains(&text("nested:null")), "{titles:?}");
}

/// Races, item 6: the chain of `after_hook_depth` is exact also when a request branches at one depth. One commit has a
/// note and an author; the `after` hook of each writes a note, so two chains of one request run at depth 1, and each goes
/// on through notes to the depth limit (2). Each commit at the limit logs the chain of its own branch. Mutation: the
/// run's origin does not carry the chain (an empty chain) → the chains name `notes/notes` only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_chain_of_the_depth_event_is_exact_when_a_request_branches() {
    let limits = HookLimits { depth: 2, ..HookLimits::default() };
    let owner = test_id("alice");
    let server = server_with(
        SCHEMA,
        &format!(
            "import {{ hooks, db }} from 'ferrobase:server'
hooks.after('notes/notes', 'create', ({{ record }}) => db.create('notes/notes', {{ title: 'from a note', owner: record.owner }}))
hooks.after('notes/authors', 'create', () => db.create('notes/notes', {{ title: 'from an author', owner: '{owner}' }}))
"
        ),
        settings(),
        limits,
    );
    let author =
        Op::Insert { collection: authors(), row: [("id".to_string(), text(&test_id("a1"))), ("name".to_string(), text("ann"))].into() };
    server.write(&alice(), vec![insert_note("n1", "first", "alice"), author]).unwrap();
    server.settle().await;
    assert_eq!(server.count(&notes()), 5, "n1, and two notes on each branch");
    let mut chains: Vec<String> = server.events("after_hook_depth").iter().map(|event| field(event, "chain")).collect();
    chains.sort();
    assert_eq!(chains, ["notes/authors > notes/notes > notes/notes", "notes/notes > notes/notes > notes/notes"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_of_one_commit_can_run_at_the_same_time_on_one_shared_thread() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await __test.wait(record.title)
    await db.create('notes/authors', { name: record.title })
})
",
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice"), insert_note("n2", "two", "alice")]).unwrap();
    seen(&server.pool, "wait:one");
    seen(&server.pool, "wait:two");
    assert_eq!(server.pool.calls_of_shared_for_tests(), [2]);
    server.pool.open_for_tests("one");
    server.pool.open_for_tests("two");
    server.settle().await;
    assert_eq!(server.names(), ["one", "two"]);
}

/// Ruling 9 of g88: an `after` run whose thread ends (a panic in a primitive) has a failed attempt, as each run on that
/// thread, and runs again at its retry time. Mutation: a run whose thread ends is lost (the old backlog) → no author
/// after the retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_run_whose_thread_ends_runs_again() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record, run }) => {
    if (record.title === 'two' && run.attempt === 1) __test.panic()
    if (run.attempt === 1) await __test.wait('hold')
    await db.create('notes/authors', { name: record.title })
})
",
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    seen(&server.pool, "wait:hold");
    server.write(&alice(), vec![insert_note("n2", "two", "alice")]).unwrap();
    server.settle().await;
    let again = server.events("after_hook_attempt_failed");
    assert_eq!(again.len(), 2, "{again:?}");
    assert!(again.iter().all(|event| event.field("reason") == Some("panic")), "{again:?}");
    assert!(server.events("after_hook_failed").is_empty());
    assert_eq!(server.count(&notes()), 2, "the two notes stay");
    assert!(server.names().is_empty());
    wait_for(&server.pool, |counts| counts.shared_recreations == 1);
    server.clock.advance(JobSettings::for_after(&settings()).retry_base);
    server.settle().await;
    assert_eq!(server.names(), ["one", "two"]);
}

/// Mutation: the runner reads `OutOfMemory` as a cut of the thread → the run of `one` has a failed attempt too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_run_that_fills_its_memory_fails_alone() {
    // The second run at the ceiling takes two places: the run of `one` holds one of the eight.
    let pool_settings = PoolSettings { shared_call_memory_bytes: 16 * 1024 * 1024, call_memory_max_bytes: 32 * 1024 * 1024, ..settings() };
    let server = server_with(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    if (record.title === 'two') { const a = []; for (;;) a.push({ i: a.length }) }
    await __test.wait('hold')
    await db.create('notes/authors', { name: record.title })
})
",
        pool_settings,
        HookLimits::default(),
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    seen(&server.pool, "wait:hold");
    let two = server.write(&alice(), vec![insert_note("n2", "two", "alice")]).unwrap().seq;
    if tokio::time::timeout(HANG_GUARD, server.after.ended_for_tests(1)).await.is_err() {
        panic!("the run of two did not end in {HANG_GUARD:?}");
    }
    let again = server.events("after_hook_attempt_failed");
    assert_eq!(again.len(), 1, "{again:?}");
    assert_eq!((field(&again[0], "seq"), field(&again[0], "outcome")), (two.to_string(), "out_of_memory".to_string()));
    // The run at the ceiling failed too: its reason names the size of the context and the flag of the ceiling.
    let detail = field(&again[0], "detail");
    assert!(detail.contains("bytes") && detail.contains("--call-memory-max-mb"), "{detail}");
    assert_eq!(server.pool.counts().shared_recreations, 0);
    server.pool.open_for_tests("hold");
    server.settle().await;
    assert_eq!(server.names(), ["one"]);
}

/// The bundle of the burst test: two empty `after` hooks of a create of a note, each with a mark at its first turn, a
/// public route with a mark at its first turn and then a gate `route` that holds the thread, and a top-level gate `load`
/// that holds the one load that takes it. The first load of each thread runs before the test makes the gate, so it
/// throws there; so does each load after the one that took the gate.
const BURST: &str = "import { hooks, routes } from 'ferrobase:server'
try { __test.block('load') } catch {}
hooks.after('notes/notes', 'create', async () => { __test.mark('after') })
hooks.after('notes/notes', 'create', () => { __test.mark('after') })
routes.get('/ping', () => { __test.mark('route'); __test.block('route'); return Response.json({ ok: true }) }, { public: true })
";

/// G105, ruling 5: the cargo form of the burst bar. The load of the first `after` run holds the one shared thread at
/// the gate `load`. Then the after runner gives places to as many runs as the cap of the class lets it (the other rows
/// stay due), and a public route takes its place: each begin waits in the mailbox of the thread. The test opens the
/// gate. The route must start before the loads of the queued `after` runs (the route class goes first), and no run is
/// lost, fails (a start past its deadline ends `timeout`) or abandons its thread. The timer is held: no limit comes, so
/// the order and the counts alone decide. The order is read from the thread: the task of each call records its own
/// marks, so the marks of two calls can be in either order. The route holds the thread at its gate, and the loads that
/// the thread made by then are those before the route and its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_starts_before_queued_after_loads_and_no_run_is_lost() {
    // 4 notes, two hooks each: 8 runs. 4 fill the cap of `after` runs, 4 wait as due rows.
    const NOTES: usize = 4;
    const AFTER_CAP: usize = 4;
    // No idle runtime: the gate holds a load, so each call must load its own runtime, also if the default changes.
    let settings = PoolSettings { after_calls: AFTER_CAP, route_calls: 4, idle_runtimes: 0, ..settings() };
    let server = server_with(SCHEMA, BURST, settings, HookLimits::default());
    let load_gate = server.pool.shared_gate_for_tests(0, "load");
    let ops = (0..NOTES).map(|index| insert_note(&format!("n{index}"), "burst", "alice")).collect();
    server.write(&alice(), ops).unwrap();
    seen(&server.pool, "block:load");
    support::wait_for_shared(&server.pool, |counts| counts.begun_calls == 4);
    assert_eq!((server.after.running(), server.after_rows().len()), (AFTER_CAP, 2 * NOTES));
    let matched = match server.pool.find_route("notes", "GET", "/ping") {
        ferrobase_js::RouteLookup::Found(found) => found,
        other => panic!("GET /ping finds no route: {other:?}"),
    };
    let request = ferrobase_js::RouteRequest {
        matched,
        method: "GET".to_string(),
        url: "https://app.test/ping".to_string(),
        headers: Vec::new(),
        caller: None,
        client: None,
        body: None,
        request_id: "request-ping".to_string(),
        session_slot: None,
    };
    let limits = ferrobase_js::RouteLimits {
        call: Duration::from_secs(10),
        call_wall: Duration::from_secs(30),
        stream_call: Duration::from_secs(10),
        wait: Duration::from_secs(5),
    };
    let pool = server.pool.clone();
    let route = ferrobase_log::spawn_on(&tokio::runtime::Handle::current(), async move { pool.route(request, limits).await });
    support::wait_for_shared(&server.pool, |counts| counts.begun_calls == 5);
    let route_gate = server.pool.shared_gate_for_tests(0, "route");
    // A load counts before the bundle runs: the load of the first run, at its gate, is in this count.
    let loads = server.pool.shared_loads_for_tests(0);
    load_gate.send(()).unwrap();
    seen(&server.pool, "block:route");
    let loads_to_route = server.pool.shared_loads_for_tests(0);
    route_gate.send(()).unwrap();
    let answer = match tokio::time::timeout(HANG_GUARD, route).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(error)) => panic!("the route task ended: {error}"),
        Err(_) => panic!("the route did not answer in {HANG_GUARD:?}; counts {:?}", server.pool.counts()),
    };
    server.settle().await;
    let marks: Vec<String> = server.pool.requests_for_tests().into_iter().filter(|text| text.starts_with("mark:")).collect();
    let answer = match answer {
        ferrobase_js::RouteResponse::Head { status, .. } => (status, String::new()),
        ferrobase_js::RouteResponse::Error { status, code, .. } => (status, code),
    };
    // One assertion of all the parts: a red shows each part that differs, not only the first.
    let outcome = (
        loads_to_route,
        answer,
        server.pool.counts().abandoned,
        server.after.after_failures(),
        server.after_rows().len(),
        marks.iter().filter(|text| *text == "mark:after").count(),
    );
    assert_eq!(
        outcome,
        (loads.map(|loads| loads + 1), (200, String::new()), 0, (0, 0), 0, 2 * NOTES),
        "(loads of the thread when the route runs, the route answer, abandoned threads, failed runs and attempts, after \
         rows left, after marks): the route starts right after the run whose load held the thread, before the loads of \
         the queued after runs, and each run starts and ends clean; marks {marks:?}; events {:?}",
        server.events.all()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hooked_write_of_an_after_hook_takes_a_server_session() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await db.create('notes/authors', { name: record.title })
})
hooks.before('notes/authors', 'create', async ({ record }) => {
    await __test.wait('author')
    record.name = `${record.name}:hooked`
})
",
    );
    server.pool.gate_hooks_for_tests("author");
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    wait_for(&server.pool, |counts| counts.server_sessions == 1);
    server.pool.open_for_tests("author");
    server.settle().await;
    assert_eq!(server.names(), ["one:hooked"]);
}

/// The bytes of one MiB.
const MIB: usize = 1024 * 1024;

/// A value of many small objects needs far more memory than 4 bytes for each byte of its text. Its context is below one
/// eighth of the memory of a call, so the first run has that memory and ends `out_of_memory`; it runs again at once
/// with the most memory, in the same attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_after_run_out_of_memory_runs_again_with_the_most_memory() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await db.create('notes/authors', { name: `${record.meta.length}` })
})
",
    );
    let objects = 19 * MIB / 10 / 3;
    let meta = Value::Json(serde_json::Value::Array(vec![serde_json::json!({}); objects]));
    let row = [("id", text(&test_id("n1"))), ("meta", meta), ("owner", text(&test_id("alice")))];
    let row: Row = row.into_iter().map(|(field, value)| (field.to_string(), value)).collect();
    server.write(&alice(), vec![Op::Insert { collection: notes(), row }]).unwrap();
    server.settle().await;
    let states: Vec<(String, i64)> = server.after_rows().into_iter().map(|(_, _, state, tries)| (state, tries)).collect();
    assert_eq!(server.names(), [format!("{objects}")], "{states:?}");
    assert!(states.is_empty(), "a done run deletes its row");
    assert!(server.events("after_hook_attempt_failed").is_empty());
}

/// The durable run keeps `old` and `record` apart, so each may be near the store limit of one row: the write of a row
/// with an `after` hook is not refused, and the hook gets both values whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_of_a_12_mib_row_gives_the_after_hook_the_whole_old_and_record() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'update', async ({ record, old }) => {
    const whole = (row, letter) => `${row.title.length}:${row.title.indexOf(letter)}:${row.title.endsWith(letter)}`
    await db.create('notes/authors', { name: `${whole(old, 'a')} ${whole(record, 'b')}` })
})
",
    );
    let size = 12 * MIB;
    server.write(&alice(), vec![insert_note("n1", &"a".repeat(size), "alice")]).unwrap();
    let set = [("title".to_string(), text(&"b".repeat(size)))].into();
    server.write(&alice(), vec![Op::Update { collection: notes(), id: RowId::from(test_id("n1")), set }]).unwrap();
    server.settle().await;
    let states: Vec<(String, i64)> = server.after_rows().into_iter().map(|(_, _, state, tries)| (state, tries)).collect();
    assert_eq!(server.names(), [format!("{size}:0:true {size}:0:true")], "{states:?}");
    assert!(states.is_empty(), "a done run deletes its row");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_of_a_15_mib_row_gives_the_after_hook_the_whole_record() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'delete', async ({ record }) => {
    await db.create('notes/authors', { name: `${record.title.length}:${record.title.endsWith('a')}` })
})
",
    );
    let size = 15 * MIB;
    server.write(&alice(), vec![insert_note("n1", &"a".repeat(size), "alice")]).unwrap();
    server.write(&alice(), vec![Op::Delete { collection: notes(), id: RowId::from(test_id("n1")) }]).unwrap();
    server.settle().await;
    let states: Vec<(String, i64)> = server.after_rows().into_iter().map(|(_, _, state, tries)| (state, tries)).collect();
    assert_eq!(server.names(), [format!("{size}:true")], "{states:?}");
    assert!(states.is_empty(), "a done run deletes its row");
}
