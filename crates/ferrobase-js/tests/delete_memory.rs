//! G134: a delete of 20 rows that each hold 1 MiB of `json` text, and a cascade of 20 such children, adds less than 5
//! times the stored bytes of peak heap. The window ends after the `after` hooks of the commit ran. Each case runs with
//! no hook on the collection, and with an `after` hook of the delete.
//!
//! The call of an rpc with 20 such rows failed before a stored json value stayed its text: each delete parsed the old
//! row, so `db.transaction` passed its limit of 1 s (`hook_timeout`, limit `db_transaction`) and the client got
//! `server_error`. No test here asserts a time, so the timers of these tests hold that limit.
//!
//! This file is its own test binary: it holds the counting global allocator. A global allocator is test-only state of
//! this one binary (as ruling R4). The tests take [`ONE_AT_A_TIME`] for their whole body, so no test allocates beside
//! the window of another. The allocator counts Rust heap, and the JS memory too (rquickjs has `rust-alloc`); SQLite's
//! own `malloc` is not in it (ruling R11). The workspace forbids unsafe code, so the allocator is the `peak_alloc`
//! crate; a dependency keeps its unsafe code there.
//!
//! No realtime subscriber: the harness of this crate has none.
//!
//! Test rules: no sleep, no poll, no time bound, no random input; `HANG_GUARD` is a failure path only.
#[path = "../../ferrobase-data/tests/support/mod.rs"]
mod data_support;
#[path = "support/mod.rs"]
#[allow(dead_code, reason = "the tests use a part of the support module")]
mod support;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};

use ferrobase_data::{CollectionName, Database, Durability, HookLimits, Op, Options, PackageName, Row, Schema, Value, test_id};
use ferrobase_js::rpc::RpcRequest;
use ferrobase_js::{Pool, RouteIdentity, RouteLimits};
use peak_alloc::PeakAlloc;
use serde_json::json;
use support::{HANG_GUARD, HOUR, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with, within_guard};

#[global_allocator]
static HEAP: PeakAlloc = PeakAlloc;

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The peak of the heap now becomes its current size, which this returns.
fn reset_peak() -> usize {
    HEAP.reset_peak_usage();
    HEAP.current_usage()
}

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "folders": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "items": {
            "fields": {
                "folder": { "type": "relation", "target": "folders", "required": false, "onDelete": "cascade" },
                "data": { "type": "json", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "seen": {
            "fields": { "item": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The `after` hook of the cases that have one. It reads no json field.
const AFTER_HOOK: &str = "
hooks.after('notes/items', 'delete', async ({ record }) => {
    await db.create('notes/seen', { item: record.id })
})
";

const CODE: &str = "
import { hooks, jobs, rpc, db } from 'ferrobase:server'
jobs.define('batch', async ({ payload }) => {
    await db.transaction(async (tx) => {
        await tx.batch(payload.map((id) => ({ delete: 'notes/items', id })))
    })
    return 'done'
})
jobs.define('cascade', async ({ payload }) => {
    await db.delete('notes/folders', payload)
    return 'done'
})
rpc.define('notes.wipe', async (ids, ctx) => {
    await ctx.db.transaction(async (tx) => void (await tx.batch(ids.map((id) => ({ delete: 'notes/items', id })))))
    return 'done'
})
";

const ROWS: usize = 20;
/// The least length of the json text of each row.
const TEXT_BYTES: usize = 1024 * 1024;
/// The most heap that a delete may add: 5 times the stored json.
const MAX_ADDED: usize = 5 * ROWS * TEXT_BYTES;
/// The children of the client cascade, and the least length of the json text of each.
const CHILDREN: usize = 2000;
const CHILD_BYTES: usize = 100 * 1024;
/// The job id of the tests: a ULID, as the id of each row of `_jobs` is.
const JOB: &str = "01JKDE1ETEMEM0RY0000000000";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn collection(name: &str) -> CollectionName {
    CollectionName::parse(name).unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// `[{"a":1},{"a":1},...]` of at least `bytes` bytes.
fn large_json(bytes: usize) -> String {
    let items = bytes.div_ceil(8);
    let mut json = String::with_capacity(items * 8 + 2);
    json.push('[');
    for item in 0..items {
        if item > 0 {
            json.push(',');
        }
        json.push_str(r#"{"a":1}"#);
    }
    json.push(']');
    json
}

/// The peak resident size of the process (`VmHWM`), where the system gives it (Linux). It is printed only.
fn print_peak_resident(case: &str, when: &str) {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else { return };
    if let Some(line) = status.lines().find(|line| line.starts_with("VmHWM:")) {
        eprintln!("{case}: VmHWM {when}: {}", line.trim_start_matches("VmHWM:").trim());
    }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    runtime: tokio::runtime::Runtime,
    /// One message for each commit that deleted a row, sent after the `after` runs of the commit were queued.
    deletes: mpsc::Receiver<()>,
    ids: Vec<String>,
    folder: String,
    events: support::Events,
    after_hook: bool,
}

/// [`ROWS`] items, each with a large `data`, all in one folder when `in_folder`; with [`AFTER_HOOK`] when `after_hook`.
fn server(in_folder: bool, after_hook: bool) -> Server {
    server_of(in_folder, after_hook, ROWS, TEXT_BYTES)
}

/// As [`server`], with `rows` items of at least `bytes` bytes of json each.
fn server_of(in_folder: bool, after_hook: bool, rows: usize, bytes: usize) -> Server {
    // Before the pool starts, so that its threads send their events here.
    let events = collect_events();
    let code = if after_hook { format!("{CODE}{AFTER_HOOK}") } else { CODE.to_string() };
    let pool = Pool::start_with_timer(bundle(&code), Arc::new(schema()), shared_settings(1, 8), TestTimer::held())
        .unwrap_or_else(|error| panic!("the pool did not start: {error}"));
    let dir = ferrobase_testlog::private_tempdir();
    let (sender, deletes) = mpsc::channel();
    let after = pool.after_listener();
    let options = Options {
        durability: Durability::Off,
        hook_timer: TestTimer::held(),
        hook_limits: HookLimits { wall: HOUR, ..HookLimits::default() },
        on_commit: Box::new(move |commit| {
            let deleted = commit.changes.iter().any(|change| change.new.is_none());
            after(commit);
            if deleted {
                let _ = sender.send(());
            }
        }),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());

    let folder = test_id("folder");
    let ids: Vec<String> = (0..rows).map(|n| test_id(&format!("n{n}"))).collect();
    let mut ops = vec![Op::Insert { collection: collection("notes/folders"), row: Row::from([("id".to_string(), text(&folder))]) }];
    ops.extend(ids.iter().map(|id| {
        let mut row = Row::from([("id".to_string(), text(id))]);
        if in_folder {
            row.insert("folder".to_string(), text(&folder));
        }
        Op::Insert { collection: collection("notes/items"), row }
    }));
    db.system_write(ops, |_| Ok(())).unwrap();

    // Raw SQL writes the json text, so no parse of the seed is in the count.
    let json = large_json(bytes);
    assert!(json.len() >= bytes);
    let seeded = ids.clone();
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        for id in &seeded {
            conn.execute("UPDATE notes_items SET data = ?1 WHERE id = ?2", [json.as_str(), id.as_str()])?;
        }
        Ok(())
    })
    .unwrap()
    .unwrap();
    let runtime = tokio_runtime_with(&events);
    Server { _dir: dir, db, pool, runtime, deletes, ids, folder, events, after_hook }
}

impl Server {
    /// The warnings and errors of the log: the cause of a failed call or `after` run.
    fn print_problems(&self, case: &str) {
        let problems = self.events.all().into_iter().filter(|event| event.level <= tracing::Level::WARN);
        for event in problems.take(3) {
            eprintln!("{case}: {} {:?}", event.message, event.fields);
        }
    }

    /// Runs `delete` and waits for its commit and the `after` runs of the commit; asserts that each item is gone, that
    /// the hook, if any, ran for each, and that the added peak heap is under `max_added`.
    fn measure(&self, case: &str, max_added: usize, delete: impl FnOnce(&Server)) {
        print_peak_resident(case, "before the delete");
        let base = reset_peak();
        delete(self);
        within_guard(&self.deletes, "the commit of the delete");
        let pool = self.pool.clone();
        self.runtime.block_on(async move {
            tokio::time::timeout(HANG_GUARD, pool.settled()).await.expect("the after runs settle in HANG_GUARD");
        });
        let added = HEAP.peak_usage().saturating_sub(base);
        eprintln!("{case}: added {added} bytes of heap");
        print_peak_resident(case, "after the delete");
        self.print_problems(case);

        assert_eq!(self.count("SELECT count(*) FROM notes_items"), 0, "{case}: each item is gone");
        let runs = if self.after_hook { i64::try_from(self.ids.len()).unwrap() } else { 0 };
        assert_eq!(self.count("SELECT count(*) FROM notes_seen"), runs, "{case}: the after hook ran for each item");
        assert!(added <= max_added, "{case}: the delete added {added} bytes of heap");
    }

    fn count(&self, sql: &'static str) -> i64 {
        self.db.read_for_tests(move |conn| conn.query_row(sql, [], |row| row.get(0))).unwrap()
    }

    /// One run of the job `name`.
    fn job(&self, name: &'static str, payload: String) {
        let (sender, receiver) = mpsc::channel();
        let pool = self.pool.clone();
        ferrobase_log::spawn_on(self.runtime.handle(), async move {
            let _ = sender.send(pool.run_job_for_tests(JOB, name, &payload).await);
        });
        let result = within_guard(&receiver, "the end of the job");
        assert!(result.is_ok(), "the job {name} failed: {result:?}");
    }
}

fn job_batch(after_hook: bool) {
    let _one = one_at_a_time();
    let server = server(false, after_hook);
    let payload = json!(server.ids).to_string();
    server.measure("job batch", MAX_ADDED, |server| server.job("batch", payload));
}

fn job_cascade(after_hook: bool) {
    let _one = one_at_a_time();
    let server = server(true, after_hook);
    let payload = json!(server.folder).to_string();
    server.measure("job cascade", MAX_ADDED, |server| server.job("cascade", payload));
}

fn rpc_batch(after_hook: bool) {
    let _one = one_at_a_time();
    let server = server(false, after_hook);
    let found = server.pool.find_function("notes.wipe").expect("the function");
    let request = RpcRequest {
        args: json!(server.ids),
        call_id: "call-1".to_string(),
        request_id: "request-1".to_string(),
        identity: RouteIdentity {
            user: ferrobase_data::test_user(test_id("alice"), "member"),
            scopes: None,
            mark: None,
            session: None,
            recheck: None,
        },
        client: None,
    };
    server.measure("rpc batch", MAX_ADDED, |server| {
        let limits = RouteLimits { call: HOUR, stream_call: HOUR, wait: HOUR };
        let pool = server.pool.clone();
        let answer = server.runtime.block_on(async move {
            tokio::time::timeout(HANG_GUARD, pool.rpc(found, request, limits)).await.expect("an answer in HANG_GUARD")
        });
        server.print_problems("rpc batch");
        assert!(answer.is_ok(), "the call failed: {answer:?}");
    });
}

/// The stored bytes are held once (the capture), and once more in the rows of the commit.
#[test]
fn a_client_cascade_of_2000_children_adds_at_most_twice_the_stored_bytes() {
    let _one = one_at_a_time();
    let server = server_of(true, false, CHILDREN, CHILD_BYTES);
    let folder = server.folder.clone();
    server.measure("client cascade", 2 * CHILDREN * CHILD_BYTES, |server| {
        let user = ferrobase_data::test_user(test_id("alice"), "member");
        let ops = vec![Op::Delete { collection: collection("notes/folders"), id: folder.as_str().into() }];
        server.db.write(&user, ops).unwrap();
    });
}

#[test]
fn a_job_batch_delete_of_large_json_rows_adds_little_heap() {
    job_batch(false);
}

#[test]
fn a_job_cascade_delete_of_large_json_children_adds_little_heap() {
    job_cascade(false);
}

#[test]
fn an_rpc_batch_delete_of_large_json_rows_adds_little_heap() {
    rpc_batch(false);
}

#[test]
fn a_job_batch_delete_with_an_after_hook_adds_little_heap() {
    job_batch(true);
}

#[test]
fn a_job_cascade_delete_with_an_after_hook_adds_little_heap() {
    job_cascade(true);
}

#[test]
fn an_rpc_batch_delete_with_an_after_hook_adds_little_heap() {
    rpc_batch(true);
}
