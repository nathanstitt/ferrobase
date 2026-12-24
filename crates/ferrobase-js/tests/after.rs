//! `after` hooks (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.4, 7.5, 7.7 and 9.4; plan 2, Task 1): the
//! listener of the commits puts one run in the pool's backlog for each change with an `after` hook, and the dispatcher
//! of the pool runs each one on a place of a shared thread.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on
//! `Pool::settled()`, on `Pool::wait_for_counts`, on a request that the pool's test server recorded, or on a gate that
//! it opens. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, Durability, HookLimits, Op, Options, Origin, PackageName, Row, RowId, Schema, ServerCode,
    SqlValue, User, Value, WriteError, Written, test_id,
};
use ferrobase_js::{Pool, PoolSettings};
use support::{CALL_MEMORY, Events, HANG_GUARD, TestTimer, bundle, collect_events, seen, wait_for};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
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

/// The server of a test: a database in a temporary directory whose commits go to the `after` listener of the pool, and
/// the pool, attached to it. The events of the log of the pool's threads are in `events`. The pool and the writer
/// share `timer`, a held timer (`TestTimer::held`): no limit comes by real time. A test about a limit moves the timer.
struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    events: Events,
    timer: Arc<TestTimer>,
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
    assert_eq!(schema_json, SCHEMA, "the tests of this file have one schema");
    let events = collect_events();
    let timer = TestTimer::held();
    let pool =
        match Pool::start_with_timer(bundle(code), Arc::new(schema()), PoolSettings { guard_limits: limits, ..settings }, timer.clone()) {
            Ok(pool) => pool,
            Err(error) => panic!("the pool did not start: {error}"),
        };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        hook_limits: limits,
        hook_timer: timer.clone(),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    Server { _dir: dir, db, pool, events, timer }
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

    /// The events of the log whose message starts with `name`.
    fn events(&self, name: &str) -> Vec<ferrobase_testlog::Event> {
        self.events.named(name)
    }
}

/// Waits for `Pool::settled()`; a wait past `HANG_GUARD` fails the test with the counts of the pool.
async fn settle(pool: &Pool) {
    if tokio::time::timeout(HANG_GUARD, pool.settled()).await.is_err() {
        panic!("the after runs did not settle in {HANG_GUARD:?}; counts {:?}", pool.counts());
    }
}

/// The value of the field `name` of `event`.
fn field(event: &ferrobase_testlog::Event, name: &str) -> String {
    event.field(name).unwrap_or_else(|| panic!("the event has no field {name}: {event:?}")).to_string()
}

#[tokio::test]
async fn an_after_hook_runs_after_the_commit_with_record_user_and_seq() {
    let server = server(SCHEMA, BUNDLE);
    let written = server.write(&alice(), vec![insert_note("n1", "first", "alice")]).unwrap();
    server.pool.settled().await;
    let authors = server.db.find_records(&Authority::Full, &authors(), None, &[], None).unwrap();
    assert_eq!(authors.len(), 1);
    assert_eq!(authors[0]["name"], text(&format!("first:{}:{}", test_id("alice"), written.seq)));
}

#[tokio::test]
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
    assert_eq!(server.pool.counts().after_running, 1);
    server.pool.open_for_tests("hold");
    settle(&server.pool).await;
    assert_eq!(server.names(), ["first"]);
}

#[tokio::test]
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
    settle(&server.pool).await;
    assert_eq!(server.names(), ["a->b", "deleted:b:no old"]);
}

#[tokio::test]
async fn a_run_beyond_the_backlog_is_dropped_with_its_event() {
    let settings = PoolSettings { after_backlog: 2, after_calls: 1, ..settings() };
    let server = server_with(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await __test.wait('hold')
    await db.create('notes/authors', { name: record.title })
})
",
        settings,
        HookLimits::default(),
    );
    // Each commit is seen in the counts before the next: the run of the first holds the one place, the runs of the
    // next two wait in the backlog.
    let mut seqs = vec![server.write(&alice(), vec![insert_note("n1", "n1", "alice")]).unwrap().seq];
    wait_for(&server.pool, |counts| counts.after_running == 1);
    seqs.push(server.write(&alice(), vec![insert_note("n2", "n2", "alice")]).unwrap().seq);
    wait_for(&server.pool, |counts| counts.after_queued == 1);
    seqs.push(server.write(&alice(), vec![insert_note("n3", "n3", "alice")]).unwrap().seq);
    wait_for(&server.pool, |counts| counts.after_queued == 2);
    // The fourth commit has two notes: both runs are beyond the backlog. The log gets one summary for the commit, not
    // one event for each run (Task 1 review, item 3).
    let fourth = server.write(&alice(), vec![insert_note("n4", "n4", "alice"), insert_note("n5", "n5", "alice")]).unwrap().seq;
    let dropped = server.events("after_hook_dropped");
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    let summary = (field(&dropped[0], "runs"), field(&dropped[0], "first_seq"), field(&dropped[0], "last_seq"));
    assert_eq!(summary, ("2".to_string(), fourth.to_string(), fourth.to_string()));
    assert_eq!(field(&dropped[0], "collections"), "notes/notes");
    assert_eq!(dropped[0].level, tracing::Level::ERROR);
    assert_eq!(server.pool.counts().after_queued, 2);
    server.pool.open_for_tests("hold");
    settle(&server.pool).await;
    let ran = server.names();
    assert_eq!(ran, ["n1", "n2", "n3"]);
    let dropped_runs: usize = field(&dropped[0], "runs").parse().unwrap();
    assert!(dropped_runs > 0);
    assert_eq!(ran.len() + dropped_runs, seqs.len() + 2, "each run ran or is counted as dropped");
    assert_eq!(server.count(&notes()), 5, "each write stays");
}

#[tokio::test]
async fn a_throw_and_a_timeout_keep_the_write_and_are_logged_with_no_retry() {
    let server = server(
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
        settle(&server.pool).await;
        let failed: Vec<_> =
            server.events("after_hook_failed").into_iter().filter(|event| event.field("seq") == Some(&seq.to_string())).collect();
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
    // Each hook wrote one row at its start: no run was made again.
    assert_eq!(server.names(), ["loop", "reject", "throw", "wait"]);
    assert_eq!(server.count(&notes()), 4, "each write stays");
    assert!(server.events("after_hook_lost").is_empty());
}

#[tokio::test]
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
    settle(&server.pool).await;
    assert!(server.names().is_empty(), "a change by raw SQL fired an after hook: {:?}", server.names());
    assert_eq!(server.get(&notes(), "n1").and_then(|row| row.get("title").cloned()), Some(text("raw")));
    // The twin: a record write of the same row fires the hook.
    let set: Row = [("title".to_string(), text("b"))].into();
    server.write(&alice(), vec![Op::Update { collection: notes(), id: RowId::from(test_id("n1")), set }]).unwrap();
    server.write(&alice(), vec![Op::Delete { collection: notes(), id: RowId::from(test_id("n1")) }]).unwrap();
    settle(&server.pool).await;
    assert!(server.get(&comments(), "c1").is_none(), "the foreign key deleted the comment");
    assert_eq!(server.names(), ["cascade:hi", "updated:b"]);
}

/// Review Focus 4. Mutation: the depth not passed from the commit to the run (the run's origin keeps the depth of the
/// commit) → each run writes at depth 0, the chain never ends, and the test fails at the hang guard of `settle`.
#[tokio::test]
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
    settle(&server.pool).await;
    assert_eq!(server.count(&notes()), 4, "the notes of the depths 0 to 3; {:?}", server.events("after_hook_failed"));
    let depth = server.events("after_hook_depth");
    assert_eq!(depth.len(), 1, "{depth:?}");
    assert_eq!(depth[0].level, tracing::Level::ERROR);
    assert_eq!(field(&depth[0], "chain").matches("notes/notes").count(), 4, "{depth:?}");
    assert!(server.events("after_hook_failed").is_empty(), "{:?}", server.events("after_hook_failed"));
    let counts = server.pool.counts();
    assert_eq!((counts.after_running, counts.after_queued), (0, 0));
}

/// The guard of part 1c in a small form: the marks table and the changes table that `guard_auth` needs.
const GUARD: ferrobase_data::AuthGuard = ferrobase_data::AuthGuard {
    private_tables: &["_marks", "_changes"],
    users_columns: &[],
    changes_table: "_changes",
    marks_table: "_marks",
    triggers: &[],
    trigger_tables: &[],
    trigger_columns: &[],
};

/// Ruling 3 of the merge of 3a into 1c: the writes of an `after` hook of an impersonation write carry its mark, so
/// the commit of the hook has a row of the marks table too.
#[tokio::test]
async fn the_writes_of_an_after_hook_of_an_impersonation_write_carry_its_mark() {
    let server = server(SCHEMA, BUNDLE);
    let ddl = "CREATE TABLE _marks (seq INTEGER PRIMARY KEY NOT NULL, session TEXT NOT NULL, actor TEXT NOT NULL, \
               user TEXT NOT NULL, at INTEGER NOT NULL) STRICT; \
               CREATE TABLE _changes (n INTEGER PRIMARY KEY AUTOINCREMENT, user TEXT NOT NULL, kind TEXT NOT NULL) STRICT;";
    server.db.with_writer(move |conn| conn.execute_batch(ddl)).unwrap().unwrap();
    server.db.guard_auth(GUARD).unwrap();
    let acting =
        User { session: ferrobase_data::SessionValues { kind: ferrobase_data::SessionKindValue::Impersonation, mfa: false }, ..alice() };
    let mark = ferrobase_data::CommitMark { session: "s1".into(), actor: test_id("root").into(), user: test_id("alice").into() };
    let ops = vec![insert_note("n1", "first", "alice")];
    let session = server.pool.session(&ops).unwrap_or_else(|_| panic!("no session"));
    let origin = Origin::new("marked".to_string(), Some(acting.clone()));
    let written = server.db.write_keyed_marked_with(&Authority::User(acting), origin, None, ops, session, Some(mark)).unwrap();
    settle(&server.pool).await;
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
#[tokio::test]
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
    settle(&server.pool).await;
    assert_eq!(server.names(), ["one:user>null"]);
    let rows = server.db.find_records(&Authority::Full, &notes(), None, &[], None).unwrap();
    let titles: Vec<Value> = rows.into_iter().filter_map(|row| row.get("title").cloned()).collect();
    assert!(titles.contains(&text("nested:null")), "{titles:?}");
}

/// Task 1 review, item 2 (spec 7.5): a run whose task is dropped before its first poll is lost with its event, and the
/// counts and `settled()` see its end. The test hook does what the dispatcher does and drops the task unpolled (a test
/// cannot force the drop of the dispatcher's runtime at that moment). Mutation: the guard of a run made inside its task
/// (the old place) → no event, `after_running` stays 1, and `settle` fails at its hang guard.
#[tokio::test]
async fn a_run_whose_task_never_ran_is_lost_with_its_event() {
    let server = server(SCHEMA, BUNDLE);
    assert!(server.pool.drop_an_after_run_unpolled_for_tests(comments()).await, "the pool ended");
    let lost = server.events("after_hook_lost");
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert_eq!((field(&lost[0], "collection"), field(&lost[0], "reason")), ("notes/comments".to_string(), "stopped".to_string()));
    assert_eq!(server.pool.counts().after_running, 0);
    settle(&server.pool).await;
}

/// Task 1 review, item 4: the last `Arc` of the pool can be the one that a request of an `after` run holds, on the
/// runtime of the watchdog's thread; its drop (which joins the threads of the pool) must not run there. The `after` run
/// writes an author, whose `before` hook needs a write runtime; the test holds both write runtimes, drops its own `Arc`
/// of the pool, and then frees the runtimes. Mutation: no hand-over of that last `Arc` → the pool drops on
/// `ferrobase-js-watchdog`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_drop_of_the_pool_is_not_on_the_watchdog_thread() {
    let settings = PoolSettings { queue_wait: Duration::from_secs(3600), ..settings() };
    let server = server_with(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => { await db.create('notes/authors', { name: record.title }) })
hooks.before('notes/authors', 'create', () => {})
",
        settings,
        HookLimits::default(),
    );
    let held = [server.pool.lease().unwrap(), server.pool.lease().unwrap()];
    let dropped_on = server.pool.drop_thread_for_tests();
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    server.pool.wait_for_counts(|counts| counts.waiting_server_sessions == 1);
    let Server { _dir: dir, db, pool, events: _events, timer: _timer } = server;
    drop(pool);
    drop(held);
    let thread = dropped_on.recv_timeout(HANG_GUARD).expect("the pool dropped in the guard time");
    assert_ne!(thread, "ferrobase-js-watchdog");
    drop((db, dir));
}

/// Races, item 6: the chain of `after_hook_depth` is exact also when a request branches at one depth. One commit has a
/// note and an author; the `after` hook of each writes a note, so two chains of one request run at depth 1, and each goes
/// on through notes to the depth limit (2). Each commit at the limit logs the chain of its own branch. Mutation: the
/// run's origin does not carry the chain (an empty chain) → the chains name `notes/notes` only.
#[tokio::test]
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
    settle(&server.pool).await;
    assert_eq!(server.count(&notes()), 5, "n1, and two notes on each branch");
    let mut chains: Vec<String> = server.events("after_hook_depth").iter().map(|event| field(event, "chain")).collect();
    chains.sort();
    assert_eq!(chains, ["notes/authors > notes/notes > notes/notes", "notes/notes > notes/notes > notes/notes"]);
}

#[tokio::test]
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
    wait_for(&server.pool, |counts| counts.after_running == 2);
    assert_eq!(server.pool.calls_of_shared_for_tests(), [2]);
    server.pool.open_for_tests("one");
    server.pool.open_for_tests("two");
    settle(&server.pool).await;
    assert_eq!(server.names(), ["one", "two"]);
}

#[tokio::test]
async fn a_dropped_pool_loses_its_queued_runs_and_the_row_stays() {
    let settings = PoolSettings { after_calls: 1, ..settings() };
    let server = server_with(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await __test.wait('hold')
    await db.create('notes/authors', { name: record.title })
})
",
        settings,
        HookLimits::default(),
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    wait_for(&server.pool, |counts| counts.after_running == 1);
    let queued = server.write(&alice(), vec![insert_note("n2", "two", "alice")]).unwrap().seq;
    wait_for(&server.pool, |counts| counts.after_queued == 1);
    let settled = server.pool.settled();
    let Server { _dir, db, pool, events, timer: _timer } = server;
    drop(pool);
    if tokio::time::timeout(HANG_GUARD, settled).await.is_err() {
        panic!("settled() did not resolve after the drop of the pool in {HANG_GUARD:?}");
    }
    let lost: Vec<_> =
        events.named("after_hook_lost").into_iter().filter(|event| event.field("seq") == Some(&queued.to_string())).collect();
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert_eq!(field(&lost[0], "reason"), "stopped");
    for id in ["n1", "n2"] {
        assert!(db.get_record(&Authority::Full, &notes(), &RowId::from(test_id(id))).unwrap().is_some(), "the note {id} stays");
    }
    assert!(db.find_records(&Authority::Full, &authors(), None, &[], None).unwrap().is_empty(), "no run ran to its end");
}

/// Mutation: a lost run is put back in the backlog → the run of note 1 runs again and waits at the gate, and the test
/// fails at the hang guard of `settle`.
#[tokio::test]
async fn an_after_run_whose_thread_ends_is_lost_with_its_event_and_the_pool_settles() {
    let server = server(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    if (record.title === 'two') __test.panic()
    await __test.wait('hold')
    await db.create('notes/authors', { name: record.title })
})
",
    );
    let one = server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap().seq;
    wait_for(&server.pool, |counts| counts.after_running == 1);
    seen(&server.pool, "wait:hold");
    let two = server.write(&alice(), vec![insert_note("n2", "two", "alice")]).unwrap().seq;
    settle(&server.pool).await;
    let lost = server.events("after_hook_lost");
    assert_eq!(lost.len(), 2, "{lost:?}");
    let mut seqs: Vec<String> = lost.iter().map(|event| field(event, "seq")).collect();
    seqs.sort();
    let mut expected = vec![one.to_string(), two.to_string()];
    expected.sort();
    assert_eq!(seqs, expected);
    for event in &lost {
        assert_eq!(field(event, "reason"), "panic");
        assert_eq!(event.level, tracing::Level::ERROR);
        assert_eq!((field(event, "collection"), field(event, "operation")), ("notes/notes".to_string(), "create".to_string()));
    }
    assert!(server.events("after_hook_failed").is_empty());
    assert_eq!(server.count(&notes()), 2, "the two notes stay");
    assert!(server.names().is_empty());
    wait_for(&server.pool, |counts| counts.shared_recreations == 1);
}

/// Mutation: the dispatcher reads `OutOfMemory` as a lost run → the log has `after_hook_lost`.
#[tokio::test]
async fn an_after_run_that_fills_its_memory_fails_alone() {
    let settings = PoolSettings { shared_call_memory_bytes: 16 * 1024 * 1024, ..settings() };
    let server = server_with(
        SCHEMA,
        "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    if (record.title === 'two') { const a = []; for (;;) a.push({ i: a.length }) }
    await __test.wait('hold')
    await db.create('notes/authors', { name: record.title })
})
",
        settings,
        HookLimits::default(),
    );
    server.write(&alice(), vec![insert_note("n1", "one", "alice")]).unwrap();
    seen(&server.pool, "wait:hold");
    let two = server.write(&alice(), vec![insert_note("n2", "two", "alice")]).unwrap().seq;
    wait_for(&server.pool, |counts| counts.after_running == 1 && counts.after_queued == 0);
    let failed = server.events("after_hook_failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!((field(&failed[0], "seq"), field(&failed[0], "outcome")), (two.to_string(), "out_of_memory".to_string()));
    assert!(server.events("after_hook_lost").is_empty(), "{:?}", server.events("after_hook_lost"));
    assert_eq!(server.pool.counts().shared_recreations, 0);
    server.pool.open_for_tests("hold");
    settle(&server.pool).await;
    assert_eq!(server.names(), ["one"]);
}

/// The bundle of the burst test: two empty `after` hooks of a create of a note, each with a mark at its first turn, a
/// public route with a mark at its first turn, and a top-level gate `load` that holds the one load that takes it. The
/// first load of each thread runs before the test makes the gate, so it throws there; so does each load after the one
/// that took the gate.
const BURST: &str = "import { hooks, routes } from 'ferrobase:server'
try { __test.block('load') } catch {}
hooks.after('notes/notes', 'create', async () => { __test.mark('after') })
hooks.after('notes/notes', 'create', async () => { __test.mark('after') })
routes.get('/ping', () => { __test.mark('route'); return Response.json({ ok: true }) }, { public: true })
";

/// G105, ruling 5: the cargo form of the burst bar. The load of the first `after` run holds the one shared thread at
/// the gate `load`. Then the other `after` runs fill the cap of the class and the backlog, and a public route takes its
/// place: each begin waits in the mailbox of the thread. The test opens the gate. The route must start before the
/// loads of the queued `after` runs (the route class goes first), and no run is lost, fails (a start past its deadline
/// ends `timeout`) or abandons its thread. The timer is held: no limit comes, so the order and the counts alone decide.
#[test]
fn a_route_starts_before_queued_after_loads_and_no_run_is_lost() {
    // 4 notes, two hooks each: 8 runs. 4 fill the cap of `after` runs, 4 wait in the backlog.
    const NOTES: usize = 4;
    const AFTER_CAP: usize = 4;
    // No idle runtime: the gate holds a load, so each call must load its own runtime, also if the default changes.
    let settings = PoolSettings { after_calls: AFTER_CAP, route_calls: 4, idle_runtimes: 0, ..settings() };
    let server = server_with(SCHEMA, BURST, settings, HookLimits::default());
    let runtime = support::tokio_runtime_with(&server.events);
    let load_gate = server.pool.shared_gate_for_tests(0, "load");
    let ops = (0..NOTES).map(|index| insert_note(&format!("n{index}"), "burst", "alice")).collect();
    server.write(&alice(), ops).unwrap();
    seen(&server.pool, "block:load");
    wait_for(&server.pool, |counts| counts.after_running == AFTER_CAP && counts.after_queued == 2 * NOTES - AFTER_CAP);
    support::wait_for_shared(&server.pool, |counts| counts.begun_calls == 4);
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
    };
    let limits =
        ferrobase_js::RouteLimits { call: Duration::from_secs(10), stream_call: Duration::from_secs(10), wait: Duration::from_secs(5) };
    let pool = server.pool.clone();
    let route = ferrobase_log::spawn_on(runtime.handle(), async move { pool.route(request, limits).await });
    support::wait_for_shared(&server.pool, |counts| counts.begun_calls == 5);
    load_gate.send(()).unwrap();
    let answer = runtime.block_on(async {
        match tokio::time::timeout(HANG_GUARD, route).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(error)) => panic!("the route task ended: {error}"),
            Err(_) => panic!("the route did not answer in {HANG_GUARD:?}; counts {:?}", server.pool.counts()),
        }
    });
    runtime.block_on(settle(&server.pool));
    let marks: Vec<String> = server.pool.requests_for_tests().into_iter().filter(|text| text.starts_with("mark:")).collect();
    let answer = match answer {
        ferrobase_js::RouteResponse::Head { status, .. } => (status, String::new()),
        ferrobase_js::RouteResponse::Error { status, code, .. } => (status, code),
    };
    // One assertion of all the parts: a red shows each part that differs, not only the first.
    let (failed, lost, dropped) =
        (server.events("after_hook_failed"), server.events("after_hook_lost"), server.events("after_hook_dropped"));
    let outcome = (
        marks.iter().take_while(|text| *text != "mark:route").count(),
        answer,
        server.pool.counts().abandoned,
        failed.len(),
        lost.len(),
        dropped.len(),
        marks.iter().filter(|text| *text == "mark:after").count(),
    );
    assert_eq!(
        outcome,
        (1, (200, String::new()), 0, 0, 0, 0, 2 * NOTES),
        "(after marks before the route, the route answer, abandoned threads, failed, lost and dropped events, after marks): \
         the route starts right after the run whose load held the thread, before the loads of the queued after runs, and \
         each run starts and ends clean; marks {marks:?}; events {failed:?} {lost:?} {dropped:?}"
    );
}

#[tokio::test]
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
    settle(&server.pool).await;
    assert_eq!(server.names(), ["one:hooked"]);
}
