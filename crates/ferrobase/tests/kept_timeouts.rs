//! A client write that ends at a hook limit keeps no runtime aside (G132). Twenty such writes in a row (more than the
//! bound `MAX_KEPT_RUNTIMES`) must not stop the server: the engine keeps a runtime only for a defect of the engine
//! (`crates/ferrobase-js/tests/engine_kept.rs`), never for a client input. A client resends a write that ended in
//! `hook_timeout`, so one save can give several such writes.
//!
//! The server code is `tests/fixtures/kept_timeouts/packages/notes/server/index.ts`; each test goes through the sync
//! server with real client frames.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. The limits of the hooks are held by
//! `LimitTimer`, which only the test moves, except in the test of a copy that uses up the record limit, which runs on
//! the real clocks (`SystemTimer`). `HANG_GUARD` is a failure path only.
use crate::server_code;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{HookTimer, SystemTimer, TestClock};
use ferrobase_js::{EngineCounts, JobSettings, Pool, PoolSettings};
use ferrobase_sync::test_support::{Client, test_id};
use ferrobase_testlog::Capturing;
use serde_json::{Value, json};
use server_code::{Built, START_MS, start_built};

/// The writes in a row that each end at a hook limit: more than the bound of kept runtimes.
const WRITES: usize = 20;

/// The rows of a large batch.
const BATCH: usize = 500;

/// The size of the `json` field of a large row: near the largest frame of a client (1 MiB).
const LARGE_JSON_BYTES: usize = 900 * 1024;

/// The pool of a test: two write runtimes (one of them a server session), one shared thread, and the counts of the
/// kept runtimes that the test reads.
fn settings(counts: &Arc<EngineCounts>) -> PoolSettings {
    PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, counts: counts.clone(), ..PoolSettings::default() }
}

/// Runs `test` on a tokio runtime whose threads send their events to the capture that the test gets (as in
/// `faults.rs`).
fn run<Fut: Future<Output = ()>>(test: impl FnOnce(Arc<Capturing>) -> Fut) {
    let events = Arc::new(Capturing::start());
    let dispatch = events.dispatch().clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            // The guard lives as long as the thread: each thread of the runtime keeps this dispatcher.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
        .unwrap();
    runtime.block_on(test(Arc::clone(&events)));
    drop(runtime);
    drop(events);
}

/// Blocks on the blocking pool until a call made the request `text` once.
async fn requested(pool: &Arc<Pool>, text: String) {
    let pool = pool.clone();
    ferrobase_log::spawn_blocking(move || pool.wait_for_requests_for_tests(&text, 1)).await.unwrap();
}

/// Sends `ops` as the write `id` of `client`, whose hook waits at the gate `gate`. When the hook waits there, the
/// clock of the limits moves past the record and the commit limit (100 ms) and the gate opens: the turn of the answer
/// starts past the limit. Gives the answer.
async fn write_past_the_limit(built: &Built, client: &mut Client, id: &str, gate: &str, ops: Value) -> Value {
    built.pool.gate_hooks_for_tests(gate);
    let write = client.write(id, ops);
    let end_the_wait = async {
        requested(&built.pool, format!("wait:{gate}")).await;
        built.timer.advance(Duration::from_millis(200));
        built.pool.open_for_tests(gate);
    };
    let (answer, ()) = tokio::join!(write, end_the_wait);
    answer
}

/// The facts that each test asserts at its end: the server serves a next write, no runtime was kept, and the log has
/// no `runtime_kept` and no `kept_runtimes_full`.
async fn assert_serves_and_kept_none(client: &mut Client, owner: &str, counts: &EngineCounts, log: &Capturing) {
    let next = client
        .write("next", json!([{ "op": "insert", "collection": "notes/prefs", "row": { "id": test_id("next"), "owner": owner } }]))
        .await;
    assert_eq!(next["ok"], true, "the server serves the next write: {next}");
    assert_eq!(counts.kept(), 0, "runtimes kept aside");
    assert!(log.named("runtime_kept").is_empty(), "{:?}", log.named("runtime_kept"));
    assert!(log.named("kept_runtimes_full").is_empty(), "{:?}", log.named("kept_runtimes_full"));
}

/// The insert of a batch of `BATCH` notes of `owner`; the first one names the gate `gate`.
fn batch(write: usize, gate: &str, owner: &str) -> Value {
    let rows: Vec<Value> = (0..BATCH)
        .map(|at| {
            let title = if at == 0 { format!("gate:{gate}") } else { format!("row {at} {}", "x".repeat(40)) };
            let id = test_id(&format!("w{write}r{at}"));
            json!({ "op": "insert", "collection": "notes/notes", "row": { "id": id, "title": title, "owner": owner, "data": { "at": at, "labels": ["a", "b"] } } })
        })
        .collect();
    Value::Array(rows)
}

/// The insert of one row of preferences of `owner` with a `json` field of `{}` of about `LARGE_JSON_BYTES` bytes. A
/// `tag` names the gate where its hook waits; with no tag the hook does nothing.
fn large_prefs(id: &str, owner: &str, tag: Option<&str>) -> Value {
    let data = Value::Array(vec![json!({}); LARGE_JSON_BYTES / 3]);
    json!([{ "op": "insert", "collection": "notes/prefs", "row": { "id": test_id(id), "owner": owner, "tag": tag, "data": data } }])
}

/// The case of TinyCld (pin 6fcd7676): writes of 500 rows into a collection whose `beforeCommit` hook reads the store
/// and passes the commit limit, each one ending in `hook_timeout`, twenty times in a row.
#[test]
fn twenty_batches_of_500_rows_that_end_in_hook_timeout_keep_no_runtime() {
    run(|log| async move {
        let counts = EngineCounts::new();
        let built = start_built("kept_timeouts", settings(&counts), JobSettings::for_pool(&settings(&counts))).await;
        let alice = test_id("alice");
        let mut client = Client::connect(built.server.port, &alice).await;
        for write in 0..WRITES {
            let gate = format!("batch-{write}");
            let answer = write_past_the_limit(&built, &mut client, &format!("w{write}"), &gate, batch(write, &gate, &alice)).await;
            assert_eq!(answer["error"]["code"], "hook_timeout", "write {write}: {answer}");
        }
        assert_serves_and_kept_none(&mut client, &alice, &counts, &log).await;
    });
}

/// TinyCld's screen case: a reorder that updates a few hundred rows in one transaction, with an audit hook that writes
/// one entry for each row in the same commit limit. The writes come with 5 s between them: the count of kept runtimes
/// only grows in the life of the process, so spread timeouts add up to the bound as fast ones do.
#[test]
fn twenty_spread_update_batches_with_an_audit_hook_that_end_in_hook_timeout_keep_no_runtime() {
    run(|log| async move {
        const ROWS: usize = 350;
        let counts = EngineCounts::new();
        let built = start_built("kept_timeouts", settings(&counts), JobSettings::for_pool(&settings(&counts))).await;
        let alice = test_id("alice");
        let mut client = Client::connect(built.server.port, &alice).await;
        let rows: Vec<Value> = (0..ROWS)
            .map(|at| json!({ "op": "insert", "collection": "notes/notes", "row": { "id": test_id(&format!("rule{at}")), "title": format!("rule {at}"), "owner": alice } }))
            .collect();
        let created = client.write("create", Value::Array(rows)).await;
        assert_eq!(created["ok"], true, "{created}");
        for write in 0..WRITES {
            built.timer.advance(Duration::from_secs(5));
            built.clock.advance(Duration::from_secs(5));
            let gate = format!("reorder-{write}");
            let ops: Vec<Value> = (0..ROWS)
                .map(|at| {
                    let title = if at == 0 { format!("gate:{gate}") } else { format!("rule {at} at {write}") };
                    json!({ "op": "update", "collection": "notes/notes", "id": test_id(&format!("rule{at}")), "set": { "title": title } })
                })
                .collect();
            let answer = write_past_the_limit(&built, &mut client, &format!("w{write}"), &gate, Value::Array(ops)).await;
            assert_eq!(answer["error"]["code"], "hook_timeout", "write {write}: {answer}");
        }
        assert_serves_and_kept_none(&mut client, &alice, &counts, &log).await;
    });
}

/// A guest (the lowest role, which writes only its own rows) writes its row of preferences with about 900 KiB of `{}`
/// in a `json` field; the `before` hook reads the store and passes the record limit. Twenty times in a row.
#[test]
fn a_guest_whose_large_json_writes_end_in_hook_timeout_twenty_times_keeps_no_runtime() {
    run(|log| async move {
        let counts = EngineCounts::new();
        let built = start_built("kept_timeouts", settings(&counts), JobSettings::for_pool(&settings(&counts))).await;
        let gina = test_id("gina");
        built.server.add_user_with_role(&gina, "guest");
        let mut client = Client::connect(built.server.port, &gina).await;
        for write in 0..WRITES {
            let gate = format!("prefs-{write}");
            let ops = large_prefs(&format!("p{write}"), &gina, Some(&format!("gate:{gate}")));
            let answer = write_past_the_limit(&built, &mut client, &format!("w{write}"), &gate, ops).await;
            assert_eq!(answer["error"]["code"], "hook_timeout", "write {write}: {answer}");
        }
        assert_serves_and_kept_none(&mut client, &gina, &counts, &log).await;
    });
}

/// TinyCld's measured case: an empty `before` hook, and a row with a large `json` of `{}`. The copy of the row into the
/// hook (its JSON text, the parse and the freeze of the context) can use up the record limit on its own, so the
/// interrupt comes inside the copy. This test runs on the real clocks: a write ends `ok` or in `hook_timeout`, as the
/// speed of the machine gives; in each case no runtime is kept. It is a check of the whole path only: the strict case
/// (a budget that each copy passes) is `an_empty_before_hook_that_ends_inside_the_copy_of_a_large_record_keeps_no_runtime`
/// in `crates/ferrobase-js/tests/kept_timeouts.rs`.
#[test]
fn a_member_whose_large_json_writes_meet_an_empty_before_hook_keeps_no_runtime() {
    run(|log| async move {
        let counts = EngineCounts::new();
        let app = server_code::fixture_copy("kept_timeouts");
        let bundle = server_code::built_bundle(app.path()).await;
        let schema = server_code::compiled_schema(app.path()).await;
        let timer: Arc<dyn HookTimer> = Arc::new(SystemTimer);
        let clock = Arc::new(TestClock::at(START_MS));
        let (server, _pool) = ferrobase_sync::test_support::start_with_bundle(&schema, bundle, settings(&counts), clock, timer).await;
        let bob = test_id("bob");
        let mut client = Client::connect(server.port, &bob).await;
        let mut timeouts = 0;
        for write in 0..WRITES {
            let answer = client.write(&format!("w{write}"), large_prefs(&format!("p{write}"), &bob, None)).await;
            if answer["ok"] != true {
                assert_eq!(answer["error"]["code"], "hook_timeout", "write {write}: {answer}");
                timeouts += 1;
            }
        }
        println!("hook_timeout in {timeouts} of {WRITES} writes");
        assert_serves_and_kept_none(&mut client, &bob, &counts, &log).await;
    });
}
