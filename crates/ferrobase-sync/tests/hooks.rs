//! A client batch runs its guards and hooks on the pool of server code (docs/specs/2026-12-06-js-runtime-3-design.md,
//! sections 8.4, 8.9, 9.1 and 14.2; Task 14), through real client frames.
//!
//! Test rules: no assertion on an upper bound of elapsed time, no poll with a deadline, no sleep. A test waits on a frame,
//! on a gate of the pool, on a request that the pool recorded, or on `Pool::wait_for_counts`. A check that passes because
//! a step did not run is a failed check: each test also proves that the step ran.
use crate::events;

use std::{path::Path, sync::Arc, time::Duration};

use ferrobase_data::User;
use ferrobase_js::{Pool, PoolCounts, PoolSettings};
use ferrobase_sync::{
    auth::SessionKind,
    test_support::{Client, TestAuthenticator, TestServer, fresh_key, start, start_with_bundle, start_with_pool, test_id},
};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": {},
                "create": {},
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        },
        "authors": {
            "fields": { "name": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const BUNDLE: &str = r"
import { hooks, reject } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', ({ user, values }) => {
    if (values.owner !== user.id) throw reject('forged_owner', 'The owner must be the caller', { field: 'owner' })
})
hooks.before('notes/notes', 'create', ({ record }) => {
    record.title = record.title.trim()
    if (!record.title) throw reject('title_required', 'A note needs a title', { field: 'title' })
    if (record.title === 'boom') throw new Error('secret detail')
})
";

fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

/// The row of a note with the test id of `id`, owned by the user with the test id of `owner`.
fn note(id: &str, title: &str, owner: &str) -> Value {
    json!({"id": test_id(id), "title": title, "owner": test_id(owner)})
}

fn insert(id: &str, title: &str, owner: &str) -> Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": note(id, title, owner)}])
}

fn author(id: &str) -> Value {
    json!([{"op": "insert", "collection": "notes/authors", "row": {"id": test_id(id), "name": "ann"}}])
}

/// The settings of a test: `write_runtimes` write runtimes, one shared thread, and a wait of one hour for a write
/// runtime (a test that wants `server_busy` sets `queue_limit` to 0, or holds the queue full). The server sessions are
/// the default for the write runtimes: always fewer (review 7 of 3a, item 6).
fn settings(write_runtimes: usize) -> PoolSettings {
    PoolSettings {
        write_runtimes,
        server_sessions: ferrobase_js::default_server_sessions(write_runtimes),
        shared_threads: 1,
        queue_wait: Duration::from_secs(3600),
        ..PoolSettings::default()
    }
}

/// Blocks on the blocking pool until `done` is true for the counts of `pool`.
async fn counts(pool: &Arc<Pool>, done: impl Fn(&PoolCounts) -> bool + Send + 'static) {
    let pool = pool.clone();
    ferrobase_spawn::spawn_blocking(move || pool.wait_for_counts(done)).await.unwrap();
}

/// Blocks on the blocking pool until a hook made the request `text`.
async fn requested(pool: &Arc<Pool>, text: &'static str) {
    let pool = pool.clone();
    ferrobase_spawn::spawn_blocking(move || pool.wait_for_request_for_tests(text)).await.unwrap();
}

/// Reads until the `writeResult` of `id`.
async fn result_of(client: &mut Client, id: &str) -> Value {
    loop {
        let message = client.next().await;
        if message["t"] == "writeResult" && message["id"] == id {
            return message;
        }
    }
}

/// The number of `log.info('ran', title)` events of server code with this title.
fn ran(title: &str) -> usize {
    events::with_field("context", "ran").iter().filter(|event| event.fields.get("message").is_some_and(|text| text == title)).count()
}

/// The rows of `_writes` with the code `code`.
fn stored_with_code(server: &TestServer, code: &'static str) -> i64 {
    server
        .database
        .with_writer(move |conn| conn.query_row("SELECT count(*) FROM _writes WHERE code = ?1", [code], |row| row.get(0)).unwrap())
        .unwrap()
}

#[tokio::test]
async fn a_rejection_has_the_shape_of_a_validation_error_and_a_throw_has_no_detail() {
    let (server, _pool) = start_with_pool(SCHEMA, BUNDLE, PoolSettings::default()).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let rejected = alice.write("w1", insert("n1", "   ", "alice")).await;
    assert_eq!(
        rejected["error"],
        json!({"code": "rejected", "reason": "title_required", "message": "A note needs a title", "field": "title"}),
        "{rejected}"
    );
    let thrown = alice.write("w2", insert("n2", "boom", "alice")).await;
    assert_eq!(thrown["error"], json!({"code": "server_error", "message": "the server could not do this write"}), "{thrown}");
    let forged = alice.write("w3", insert("n3", "x", "bob")).await;
    assert_eq!(forged["error"]["reason"], "forged_owner", "{forged}");
    assert_eq!(forged["error"]["field"], "owner", "{forged}");
    let good = alice.write("w4", insert("n4", "  hi  ", "alice")).await;
    assert_eq!(good["ok"], true, "{good}");
    let rows = server.rows_of(&user("alice"), "notes/notes", &json!({})).unwrap();
    assert_eq!(rows[&test_id("n4")]["title"], "hi");
    assert_eq!(rows.len(), 1, "only the good write stored a row: {rows:?}");
}

#[tokio::test]
async fn a_stored_rejection_answers_a_repeat_with_no_hook_call() {
    let bundle = r"
import { hooks, reject } from 'ferrobase:server'
let guards = 0
let befores = 0
hooks.guard('notes/notes', 'create', ({ values }) => {
    if (values.title === 'guard') {
        guards += 1
        throw reject('no_guard', 'guard ' + guards)
    }
})
hooks.before('notes/notes', 'create', ({ record }) => {
    if (record.title === 'reject') {
        befores += 1
        throw reject('no_before', 'before ' + befores)
    }
})
";
    let (server, _pool) = start_with_pool(SCHEMA, bundle, settings(1)).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    for (title, prefix) in [("reject", "before"), ("guard", "guard")] {
        let key = fresh_key();
        let first = alice.write_keyed("w1", &key, insert("n1", title, "alice")).await;
        assert_eq!(first["error"]["message"], format!("{prefix} 1"), "{first}");
        assert_eq!(first["error"]["code"], "rejected", "{first}");
        let again = alice.write_keyed("w2", &key, insert("n1", title, "alice")).await;
        assert_eq!(again["error"], first["error"], "the repeat gets the stored answer: {again}");
        // A new key runs the hook again: its count changes the message, so the repeat above ran no hook.
        let other = alice.write("w3", insert("n1", title, "alice")).await;
        assert_eq!(other["error"]["message"], format!("{prefix} 2"), "{other}");
    }
    assert_eq!(stored_with_code(&server, "rejected"), 4);
}

/// A held timer that only the test moves: no hook limit ends by real time.
struct HeldTimer {
    offset: std::sync::Mutex<Duration>,
    base: std::time::Instant,
}

impl HeldTimer {
    fn new() -> Arc<HeldTimer> {
        Arc::new(HeldTimer { offset: std::sync::Mutex::default(), base: std::time::Instant::now() })
    }

    fn advance(&self, by: Duration) {
        *self.offset.lock().unwrap() += by;
    }
}

impl ferrobase_data::HookTimer for HeldTimer {
    fn now(&self) -> std::time::Instant {
        self.base + *self.offset.lock().unwrap()
    }

    /// Moves with the wall clock on a runtime thread (named `ferrobase-js`) only: the CPU clock of a serving thread does
    /// not move, so a move counts once.
    fn thread_cpu(&self) -> Option<Duration> {
        let on_runtime = std::thread::current().name().is_some_and(|name| name.starts_with("ferrobase-js"));
        Some(if on_runtime { *self.offset.lock().unwrap() } else { Duration::ZERO })
    }

    fn held(&self) -> bool {
        true
    }
}

/// The hook limits are held (a timer that the test moves): the loop of `loop-14` ends when the test moves the timer
/// past the record limit (100 ms) after the hook marked its start, and never by real time. With real time, the repeat
/// could find the time of its hook used up before the call (the runtime was made again after the first loop), and
/// then its hook did not run (a failure on a loaded machine).
#[tokio::test]
async fn a_server_error_a_timeout_and_busy_are_not_stored() {
    events::start();
    let bundle = r"
import { hooks, log } from 'ferrobase:server'
hooks.before('notes/notes', 'create', ({ record }) => {
    log.info('ran', record.title)
    if (record.title === 'boom-14') throw new Error('boom')
    if (record.title === 'loop-14') { __test.mark('loop-14'); for (;;) {} }
})
";
    let settings = PoolSettings { queue_limit: 0, ..settings(1) };
    let timer = HeldTimer::new();
    let bundle = ferrobase_js::Bundle::single(ferrobase_data::PackageName::parse("notes").unwrap(), bundle, None, "test-server");
    let (server, pool) = start_with_bundle(SCHEMA, bundle, settings, Arc::new(ferrobase_data::SystemClock), timer.clone()).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    for (title, code) in [("boom-14", "server_error"), ("loop-14", "hook_timeout")] {
        let key = fresh_key();
        for (attempt, id) in [(1, "w1"), (2, "w2")] {
            let write = alice.write_keyed(id, &key, insert("n1", title, "alice"));
            let end_the_loop = async {
                if title == "loop-14" {
                    let waiter = pool.clone();
                    ferrobase_spawn::spawn_blocking(move || waiter.wait_for_requests_for_tests("mark:loop-14", attempt)).await.unwrap();
                    // Past the record limit, and below the grace of a thread (2 s), so that the interrupt ends the call.
                    timer.advance(Duration::from_millis(200));
                }
            };
            let (answer, ()) = tokio::join!(write, end_the_loop);
            assert_eq!(answer["error"]["code"], code, "{answer}");
            assert_eq!(ran(title), attempt, "{title}: the repeat ran the hook again only when the refusal was not stored");
        }
    }
    let key = fresh_key();
    let held = pool.lease().unwrap();
    let busy = alice.write_keyed("w3", &key, insert("n1", "busy-14", "alice")).await;
    assert_eq!(busy["error"], json!({"code": "server_busy", "message": "the server is busy; send the write again"}), "{busy}");
    assert_eq!(ran("busy-14"), 0);
    drop(held);
    let again = alice.write_keyed("w4", &key, insert("n1", "busy-14", "alice")).await;
    assert_eq!(again["ok"], true, "{again}");
    assert_eq!(ran("busy-14"), 1, "the repeat got a session and ran the hook");
    for code in ["server_error", "hook_timeout", "server_busy"] {
        assert_eq!(stored_with_code(&server, code), 0, "{code}");
    }
}

#[tokio::test]
async fn a_guard_runs_before_the_row_rule() {
    let bundle = r"
import { hooks, reject } from 'ferrobase:server'
hooks.guard('notes/notes', 'update', ({ user, old }) => {
    if (old && old.owner !== user.id) throw reject('not_owner', 'Only the owner changes a note')
})
";
    let (server, _pool) = start_with_pool(SCHEMA, bundle, settings(1)).await;
    server.write_full(insert("n1", "x", "alice")).unwrap();
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    let update = json!([{"op": "update", "collection": "notes/notes", "id": test_id("n1"), "set": {"title": "y"}}]);
    let refused = bob.write("w1", update.clone()).await;
    assert_eq!(refused["error"]["code"], "rejected", "{refused}");
    assert_eq!(refused["error"]["reason"], "not_owner", "{refused}");
    // With no guard the row rule refuses the same write: the guard came first.
    let (plain, _pool) = start_with_pool(SCHEMA, "import { hooks } from 'ferrobase:server'\n", settings(1)).await;
    plain.write_full(insert("n1", "x", "alice")).unwrap();
    let mut bob = Client::connect(plain.port, &test_id("bob")).await;
    assert_eq!(bob.write("w1", update).await["error"]["code"], "rule_denied");
}

/// The `old` of a guard is the row after the earlier ops of the batch (plan dav-4, Task 3c, fix round 1, item 8): an
/// update of a row that the batch makes gets the row of the insert, and an update of a stored row gets the stored row.
#[tokio::test]
async fn a_guard_gets_old_after_the_earlier_ops_of_the_batch() {
    let bundle = r"
import { hooks, reject } from 'ferrobase:server'
const seen = []
hooks.guard('notes/notes', 'update', ({ values, old }) => {
    seen.push(old ? old.title : 'null')
    if (values.title === 'end') throw reject('seen', seen.join(','))
})
";
    let (server, _pool) = start_with_pool(SCHEMA, bundle, settings(1)).await;
    server.write_full(insert("n1", "stored", "alice")).unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let batch = json!([
        {"op": "insert", "collection": "notes/notes", "row": note("n2", "x", "alice")},
        {"op": "update", "collection": "notes/notes", "id": test_id("n2"), "set": {"title": "a"}},
        {"op": "update", "collection": "notes/notes", "id": test_id("n1"), "set": {"title": "end"}},
    ]);
    let result = alice.write("w1", batch).await;
    assert_eq!(result["error"]["message"], "x,stored", "{result}");
}

/// Plan dav-4, Task 3c, fix round 1, item 8: a JS guard that keeps the title `pinned` of a note sees the title that an
/// earlier op of the same batch set. A batch that sets `pinned` and then another title is refused; before the fix each
/// op got the stored row and both passed. The twins: the same batch on a note whose title another
/// batch pinned is refused too, and a batch that sets two titles with no `pinned` passes.
#[tokio::test]
async fn a_guard_sees_the_state_that_two_ops_of_one_batch_reach() {
    let bundle = r"
import { hooks, reject } from 'ferrobase:server'
hooks.guard('notes/notes', 'update', ({ values, old }) => {
    if (old && old.title === 'pinned' && values.title !== undefined) throw reject('pinned', 'The title is pinned')
})
";
    let (server, _pool) = start_with_pool(SCHEMA, bundle, settings(1)).await;
    server.write_full(insert("n1", "stored", "alice")).unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let set = |title: &str| json!({"op": "update", "collection": "notes/notes", "id": test_id("n1"), "set": {"title": title}});
    let refused = alice.write("w1", json!([set("pinned"), set("free")])).await;
    assert_eq!(refused["error"]["reason"], "pinned", "{refused}");
    let twin = alice.write("w2", json!([set("a"), set("b")])).await;
    assert_eq!(twin["ok"], true, "the twin: {twin}");
    let pinned = alice.write("w3", json!([set("pinned")])).await;
    assert_eq!(pinned["ok"], true, "{pinned}");
    let refused = alice.write("w4", json!([set("free")])).await;
    assert_eq!(refused["error"]["reason"], "pinned", "a pinned title in another batch: {refused}");
}

#[tokio::test]
async fn a_batch_with_no_hooked_collection_takes_no_runtime() {
    let settings = PoolSettings { queue_limit: 0, ..settings(2) };
    let (server, pool) = start_with_pool(SCHEMA, BUNDLE, settings).await;
    let held = [pool.lease().unwrap(), pool.lease().unwrap()];
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    // The write runtimes are all held: a hooked write gets no session.
    let hooked = alice.write("w1", insert("n1", "x", "alice")).await;
    assert_eq!(hooked["error"]["code"], "server_busy", "{hooked}");
    let plain = alice.write("w2", author("a1")).await;
    assert_eq!(plain["ok"], true, "{plain}");
    drop(held);
}

/// `start_with_pool` attaches the pool, so the commits store the `after` runs of the pool (plan g88, ruling 4), and the
/// after runner of the test runs them: a client write runs its `after` hook, and the subscription of the client gets the
/// row that the hook wrote. The module has no build, so the fourth argument of `hooks.after` is the hash that the
/// fingerprint step of the build would give (ruling B of g88): any 64 lowercase hex digits do here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_write_runs_its_after_hook_and_the_hub_gets_the_commit_of_the_hook() {
    let bundle = "import { hooks, db } from 'ferrobase:server'
hooks.after('notes/notes', 'create', async ({ record }) => {
    await db.create('notes/authors', { name: `after:${record.title}` })
}, '0000000000000000000000000000000000000000000000000000000000000001')
";
    // Two write runtimes: a bundle with an `after` hook needs a server session (review 8 of 3a, item 3).
    let (server, pool) = start_with_pool(SCHEMA, bundle, settings(2)).await;
    let after = ferrobase_js::Jobs::start(pool.clone(), server.database.clone(), ferrobase_js::JobSettings::for_after(pool.settings()))
        .expect("the after runner starts");
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    alice.send(json!({"t": "sub", "id": "s1", "collection": "notes/authors", "where": null})).await;
    let snapshot = loop {
        let message = alice.next().await;
        if message["t"] == "snapshot" {
            break message;
        }
    };
    assert_eq!(snapshot["rows"], json!([]), "{snapshot}");
    let written = alice.write("w1", insert("n1", "hi", "alice")).await;
    assert_eq!(written["ok"], true, "{written}");
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, after.idle()).await.expect("the after runs settle");
    loop {
        let message = alice.next().await;
        if message.to_string().contains("after:hi") {
            break;
        }
    }
}

// A test that starts many servers (the property tests of Task 15 start one for each case) must get back the files and
// threads of each: a dropped server stops its listener, and with it the hub's hold on the pool and the database.
#[tokio::test]
async fn a_dropped_test_server_lets_its_pool_and_database_go() {
    let (server, held) = start_with_pool(SCHEMA, BUNDLE, settings(1)).await;
    let pool = Arc::downgrade(&held);
    let database = Arc::downgrade(&server.database);
    drop((server, held));
    // The cancel of the listener's task comes on a later turn of the runtime: the loop gives it that turn.
    tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, async {
        while pool.upgrade().is_some() || database.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a dropped test server keeps its pool or its database");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn back_pressure() {
    let bundle = r"
import { hooks } from 'ferrobase:server'
hooks.before('notes/notes', 'create', async ({ record }) => {
    if (record.title === 'hold') await __test.wait('g')
})
";
    let settings = PoolSettings { queue_limit: 1, ..settings(2) };
    let (server, pool) = start_with_pool(SCHEMA, bundle, settings).await;
    pool.gate_hooks_for_tests("g");
    let mut clients = Vec::new();
    for _ in 0..5 {
        clients.push(Client::connect(server.port, &test_id("alice")).await);
    }
    let [a, b, c, d, e] = &mut clients[..] else { unreachable!() };
    // A holds one write runtime and the writer in its hook.
    a.send(json!({"t": "write", "id": "a", "key": fresh_key(), "ops": insert("na", "hold", "alice")})).await;
    requested(&pool, "wait:g").await;
    // B holds the other write runtime and waits for the writer.
    b.send(json!({"t": "write", "id": "b", "key": fresh_key(), "ops": insert("nb", "b", "alice")})).await;
    counts(&pool, |counts| counts.free_write == 0).await;
    // C waits in the queue.
    c.send(json!({"t": "write", "id": "c", "key": fresh_key(), "ops": insert("nc", "c", "alice")})).await;
    counts(&pool, |counts| counts.waiting_sessions == 1).await;
    // D is beyond the queue limit: refused at once, while the gate still holds A.
    let refused = d.write("d", insert("nd", "d", "alice")).await;
    assert_eq!(refused["error"]["code"], "server_busy", "{refused}");
    // E needs no runtime: it waits for the writer only.
    e.send(json!({"t": "write", "id": "e", "key": fresh_key(), "ops": author("a1")})).await;
    pool.open_for_tests("g");
    for (client, id) in [(a, "a"), (b, "b"), (c, "c"), (e, "e")] {
        let result = result_of(client, id).await;
        assert_eq!(result["ok"], true, "{id}: {result}");
    }
    assert_eq!(stored_with_code(&server, "server_busy"), 0);
}

#[tokio::test]
async fn a_repeat_of_a_keyed_write_answers_with_no_records_and_no_hook_call() {
    let bundle = r"
import { hooks } from 'ferrobase:server'
let calls = 0
hooks.before('notes/notes', 'create', ({ record }) => {
    calls += 1
    record.title = String(calls)
})
";
    let (server, _pool) = start_with_pool(SCHEMA, bundle, settings(1)).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let key = fresh_key();
    let first = alice.write_keyed("w1", &key, insert("n1", "x", "alice")).await;
    assert_eq!(first["ok"], true, "{first}");
    let again = alice.write_keyed("w2", &key, insert("n1", "x", "alice")).await;
    assert_eq!((again["ok"].clone(), again["seq"].clone()), (json!(true), first["seq"].clone()), "{again}");
    let third = alice.write("w3", insert("n2", "x", "alice")).await;
    assert_eq!(third["ok"], true, "{third}");
    let rows = server.rows_of(&user("alice"), "notes/notes", &json!({})).unwrap();
    assert_eq!((rows[&test_id("n1")]["title"].clone(), rows[&test_id("n2")]["title"].clone()), (json!("1"), json!("2")));
}

#[tokio::test]
async fn a_unique_conflict_of_one_field_names_its_field() {
    let schema = r#"{
        "formatVersion": 6,
        "collections": {
            "tags": {
                "fields": {
                    "slug": { "type": "text", "required": true },
                    "a": { "type": "text", "required": true },
                    "b": { "type": "text", "required": true }
                },
                "indexes": [{ "fields": ["slug"], "unique": true }, { "fields": ["a", "b"], "unique": true }],
                "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
            }
        }
    }"#;
    let server = start(schema).await;
    let tag = |id: &str, slug: &str, a: &str| json!([{"op": "insert", "collection": "notes/tags", "row": {"id": test_id(id), "slug": slug, "a": a, "b": "b"}}]);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(alice.write("w1", tag("t1", "s1", "a1")).await["ok"], true);
    let one = alice.write("w2", tag("t2", "s1", "a2")).await;
    assert_eq!((one["error"]["code"].clone(), one["error"]["field"].clone()), (json!("conflict"), json!("slug")), "{one}");
    let two = alice.write("w3", tag("t3", "s3", "a1")).await;
    assert_eq!(two["error"]["code"], "conflict", "{two}");
    assert!(two["error"].get("field").is_none(), "an index on two fields names no field: {two}");
    let message = two["error"]["message"].as_str().unwrap();
    assert!(message.contains("a, b"), "{message}");
}

#[tokio::test]
async fn an_older_client_gets_unsupported_protocol() {
    let server = start(SCHEMA).await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 5, "token": TestAuthenticator::token(&test_id("alice"))})).await;
    let error = client.next().await;
    assert_eq!(error["code"], "unsupported_protocol", "{error}");
    assert_eq!(error["supported"], json!({"min": 9, "max": 9}), "{error}");
}

#[tokio::test]
async fn invalid_row_names_its_field() {
    let server = start(SCHEMA).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let row = json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": 5, "owner": test_id("alice")}}]);
    let result = alice.write("w1", row).await;
    assert_eq!((result["error"]["code"].clone(), result["error"]["field"].clone()), (json!("invalid_row"), json!("title")), "{result}");
}

/// `maxBytes` of a `json` field through a client frame: `invalid_row` with the field, and no guard or `before` hook
/// runs for the refused write. The write at the limit (10 bytes of JSON text) proves that they run.
#[tokio::test]
async fn a_json_value_above_max_bytes_is_invalid_row_and_runs_no_hook() {
    let schema = r#"{
        "formatVersion": 6,
        "collections": {
            "docs": {
                "fields": {
                    "title": { "type": "text", "required": true },
                    "body": { "type": "text", "required": false, "maxBytes": 10 },
                    "data": { "type": "json", "required": false, "maxBytes": 10 }
                },
                "indexes": [],
                "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
            }
        }
    }"#;
    let bundle = "
import { hooks, log } from 'ferrobase:server'
hooks.guard('notes/docs', 'create', ({ values }) => { log.info('ran', `guard ${values.title}`) })
hooks.before('notes/docs', 'create', ({ record }) => { log.info('ran', `before ${record.title}`) })
";
    let (server, _pool) = start_with_pool(schema, bundle, PoolSettings::default()).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let doc = |id: &str, title: &str, data: &str| json!([{"op": "insert", "collection": "notes/docs", "row": {"id": test_id(id), "title": title, "data": [data]}}]);

    let refused = alice.write("w1", doc("d1", "max-bytes-long", "1234567")).await;
    assert_eq!((refused["error"]["code"].clone(), refused["error"]["field"].clone()), (json!("invalid_row"), json!("data")), "{refused}");
    assert_eq!((ran("guard max-bytes-long"), ran("before max-bytes-long")), (0, 0));
    let text = json!([{"op": "insert", "collection": "notes/docs", "row": {"id": test_id("d3"), "title": "max-bytes-text", "body": "12345678901"}}]);
    let refused = alice.write("w3", text).await;
    assert_eq!((refused["error"]["code"].clone(), refused["error"]["field"].clone()), (json!("invalid_row"), json!("body")), "{refused}");
    assert_eq!((ran("guard max-bytes-text"), ran("before max-bytes-text")), (0, 0));

    assert_eq!(alice.write("w2", doc("d2", "max-bytes-fits", "123456")).await["ok"], true);
    assert_eq!((ran("guard max-bytes-fits"), ran("before max-bytes-fits")), (1, 1));
}

/// The names of the thin slice's hook path, made at run time so that this file does not hold them.
fn removed_names() -> Vec<String> {
    [
        ["Hooks", "Factory"],
        ["No", "Hooks"],
        ["Hook", "Runtime"],
        ["define", "Hooks"],
        ["__ferrobase", "Hooks"],
        ["hook_", "rejected"],
        ["Hook", "Panicked"],
    ]
    .iter()
    .map(|parts| parts.concat())
    .collect()
}

/// Each `.rs`, `.ts` and `.js` file under `dir`, with no `node_modules`, `target` or `dist` directory.
fn source_files(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if !matches!(name.as_str(), "node_modules" | "target" | "dist") {
                source_files(&path, found);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs" || extension == "ts" || extension == "js") {
            found.push(path);
        }
    }
}

#[test]
fn the_thin_slices_hook_path_is_gone() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for dir in ["crates", "client/src", "example"] {
        source_files(&root.join(dir), &mut files);
    }
    assert!(files.len() > 100, "the walk saw {} files", files.len());
    let names = removed_names();
    let mut found = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        for name in &names {
            if text.contains(name.as_str()) {
                found.push(format!("{}: {name}", file.display()));
            }
        }
    }
    assert!(found.is_empty(), "the old hook path is still named:\n{}", found.join("\n"));
}

// ---- Task 14 fixes, item 3: no SQL text and no panic text reach the client ----

/// Server code whose first step panics: the panic text must stay in the server's log.
struct Panicking;

impl ferrobase_data::ServerCode for Panicking {
    fn session(&self, _ops: &[ferrobase_data::Op]) -> Result<Option<Box<dyn ferrobase_data::HookSession>>, ferrobase_data::Busy> {
        panic!("secret panic text of the server");
    }

    fn guard(
        &self,
        _session: &mut dyn ferrobase_data::HookSession,
        _user: &User,
        _origin: &ferrobase_data::Origin,
        _ops: &[ferrobase_data::Op],
        _old: &[Option<ferrobase_data::Row>],
    ) -> Result<(), ferrobase_data::WriteError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_storage_failure_and_a_panic_send_a_fixed_message_and_log_the_detail_with_the_request_id() {
    events::start();
    let server = start(SCHEMA).await;
    // The table of `notes/authors` is gone: the insert fails in SQLite, with the table's name in SQLite's text.
    server.database.with_writer(|conn| conn.execute_batch("DROP TABLE notes_authors")).unwrap().unwrap();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let stored = alice.write("w1", author("a1")).await;
    assert_eq!(stored["error"]["code"], "storage", "{stored}");
    assert_eq!(stored["error"]["message"], "the server could not store this write", "{stored}");
    let logged = events::with_field("code", "storage");
    assert!(
        logged.iter().any(|event| event.fields.get("request_id").is_some_and(|id| !id.is_empty())
            && event.fields.values().any(|value| value.contains("notes_authors"))),
        "no storage event with the request id and the detail: {logged:?}"
    );
    let panicking = ferrobase_sync::test_support::start_with_server_code(SCHEMA, Arc::new(Panicking)).await;
    let mut bob = Client::connect(panicking.port, &test_id("bob")).await;
    let failed = bob.write("w2", insert("n1", "x", "bob")).await;
    assert_eq!(failed["error"]["code"], "server_error", "{failed}");
    assert_eq!(failed["error"]["message"], "the server could not do this write", "{failed}");
    let logged = events::with_field("code", "server_error");
    assert!(
        logged.iter().any(|event| event.fields.get("request_id").is_some_and(|id| !id.is_empty())
            && event.fields.values().any(|value| value.contains("secret panic text"))),
        "no server_error event with the panic text: {logged:?}"
    );
}

// ---- Task 14 fixes, item 4: a stopped read before the guards is `server_busy`, and it is not stored ----

const MARKING_GUARD: &str = r"
import { hooks } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', ({ values }) => { __test.mark('guard-' + values.title) })
";

/// The reads of a keyed write with a session are, in order: the stored answer of the key, then the stored rows of the
/// ops for the guards. `script` stops one of them; the write gets `server_busy` before its guard, nothing is stored
/// with its key, and the same key then runs and commits.
async fn a_stopped_read_is_server_busy(script: &[bool], title: &'static str, mark: &'static str) {
    let (server, pool) = start_with_pool(SCHEMA, MARKING_GUARD, settings(1)).await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let key = fresh_key();
    server.database.script_reads_for_tests(script);
    alice.send(json!({"t": "write", "id": "a", "key": key, "ops": insert("n1", title, "alice")})).await;
    let busy = result_of(&mut alice, "a").await;
    assert_eq!(busy["error"]["code"], "server_busy", "{busy}");
    assert_eq!(marks(&pool, mark), 0, "the guard ran after a stopped read");
    assert_eq!(stored_with_code(&server, "server_busy"), 0);
    alice.send(json!({"t": "write", "id": "b", "key": key, "ops": insert("n1", title, "alice")})).await;
    let written = result_of(&mut alice, "b").await;
    assert_eq!(written["ok"], true, "{written}");
    assert_eq!(marks(&pool, mark), 1);
}

#[tokio::test]
async fn a_stopped_read_of_the_stored_answer_is_server_busy_and_not_stored() {
    a_stopped_read_is_server_busy(&[true], "answer", "mark:guard-answer").await;
}

#[tokio::test]
async fn a_stopped_read_of_the_stored_rows_is_server_busy_and_not_stored() {
    a_stopped_read_is_server_busy(&[false, true], "rows", "mark:guard-rows").await;
}

// ---- Task 14 fixes, item 2: the review's probes 1 and 4 as tests ----
//
// A repeat of a key that arrives while the first attempt is in the writer runs the guards again (spec 14.2: a guard
// reads only, so a second run changes nothing), and the writer commits the key one time: one row, one `before` run, one
// sequence number. The guard marks each run, so that the test knows the repeat reached the writer's queue.

const REPEAT_BUNDLE: &str = r"
import { hooks } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', ({ values }) => { __test.mark('guard-' + values.title) })
hooks.before('notes/notes', 'create', async ({ record }) => {
    __test.mark('before-' + record.title)
    await __test.wait('g')
})
";

/// The number of requests `text` that the hooks of `pool` made.
fn marks(pool: &Arc<Pool>, text: &str) -> usize {
    pool.requests_for_tests().iter().filter(|seen| *seen == text).count()
}

/// Blocks on the blocking pool until the hooks made the request `text` `count` times.
async fn marked(pool: &Arc<Pool>, text: &'static str, count: usize) {
    let pool = pool.clone();
    ferrobase_spawn::spawn_blocking(move || pool.wait_for_requests_for_tests(text, count)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_of_a_key_while_the_first_is_in_the_writer_runs_the_guards_again_and_commits_one_time() {
    let (server, pool) = start_with_pool(SCHEMA, REPEAT_BUNDLE, settings(2)).await;
    pool.gate_hooks_for_tests("g");
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    let key = fresh_key();
    a.send(json!({"t": "write", "id": "a", "key": key, "ops": insert("n1", "hold1", "alice")})).await;
    requested(&pool, "wait:g").await;
    b.send(json!({"t": "write", "id": "b", "key": key, "ops": insert("n1", "hold1", "alice")})).await;
    marked(&pool, "mark:guard-hold1", 2).await;
    pool.open_for_tests("g");
    let (first, repeat) = (result_of(&mut a, "a").await, result_of(&mut b, "b").await);
    assert_eq!((&first["ok"], &repeat["ok"]), (&json!(true), &json!(true)), "{first} {repeat}");
    assert_eq!(first["seq"], repeat["seq"]);
    assert_eq!(server.rows_of(&user("alice"), "notes/notes", &json!({})).unwrap().len(), 1);
    assert_eq!((marks(&pool, "mark:guard-hold1"), marks(&pool, "mark:before-hold1")), (2, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resend_on_a_new_socket_while_the_first_is_in_the_writer_commits_one_time() {
    let (server, pool) = start_with_pool(SCHEMA, REPEAT_BUNDLE, settings(2)).await;
    pool.gate_hooks_for_tests("g");
    let mut a = Client::connect(server.port, &test_id("alice")).await;
    let key = fresh_key();
    a.send(json!({"t": "write", "id": "a", "key": key, "ops": insert("n2", "hold2", "alice")})).await;
    requested(&pool, "wait:g").await;
    let seq = server.database.seq().unwrap();
    drop(a);
    let mut b = Client::connect(server.port, &test_id("alice")).await;
    b.send(json!({"t": "write", "id": "b", "key": key, "ops": insert("n2", "hold2", "alice")})).await;
    marked(&pool, "mark:guard-hold2", 2).await;
    pool.open_for_tests("g");
    let repeat = result_of(&mut b, "b").await;
    assert_eq!(repeat["ok"], true, "{repeat}");
    counts(&pool, |counts| counts.free_write == 2).await;
    assert_eq!(server.rows_of(&user("alice"), "notes/notes", &json!({})).unwrap().len(), 1);
    assert_eq!((marks(&pool, "mark:guard-hold2"), marks(&pool, "mark:before-hold2")), (2, 1));
    assert_eq!(server.database.seq().unwrap(), seq + 1);
}

/// Ruling 5 of the merge of 3a into 1c: the server code that a write of an API token runs is limited by the token's
/// scopes, as a route is: a token with the scope `read` only gets `insufficient_scope`, and no guard or hook of the
/// write runs. The positive control: a token with the scope `write` runs both.
#[tokio::test]
async fn the_server_code_of_a_write_of_an_api_token_is_limited_by_its_scopes() {
    let bundle = r"
import { hooks } from 'ferrobase:server'
hooks.guard('notes/notes', 'create', ({ values }) => { __test.mark('guard-' + values.title) })
hooks.before('notes/notes', 'create', ({ record }) => { __test.mark('before-' + record.title) })
";
    let (server, pool) = start_with_pool(SCHEMA, bundle, settings(1)).await;
    let alice = test_id("alice");
    let (mut reader, ready) = Client::connect_with_token(server.port, &TestAuthenticator::read_only_api_token(&alice, "t1")).await;
    assert_eq!(ready["auth"]["scopes"], json!(["read"]), "{ready}");
    reader.send(json!({"t": "write", "id": "w1", "key": fresh_key(), "ops": insert("n1", "scoped", "alice")})).await;
    let refused = loop {
        let message = reader.next().await;
        if message["id"] == "w1" {
            break message;
        }
    };
    assert_eq!((&refused["t"], &refused["error"]["code"]), (&json!("writeResult"), &json!("insufficient_scope")), "{refused}");
    let (mut writer, _) =
        Client::connect_with_token(server.port, &TestAuthenticator::token_with(&alice, SessionKind::ApiToken, false, "t2")).await;
    let written = writer.write("w2", insert("n2", "allowed", "alice")).await;
    assert_eq!(written["ok"], true, "{written}");
    assert_eq!((marks(&pool, "mark:guard-allowed"), marks(&pool, "mark:before-allowed")), (1, 1), "the control ran its server code");
    assert_eq!((marks(&pool, "mark:guard-scoped"), marks(&pool, "mark:before-scoped")), (0, 0), "no server code ran for the refused write");
    assert_eq!(server.rows_of(&user("alice"), "notes/notes", &json!({})).unwrap().len(), 1);
}
