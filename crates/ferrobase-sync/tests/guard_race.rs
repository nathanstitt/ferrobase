//! Plan dav-4, Task 3d: the guards of a client batch read the last commit before the writer, so the writer checks the
//! rows that they read. Two writes that each pass a guard on the last commit cannot together store a state that the
//! guard refuses: the second one to reach the writer gets `write_conflict`, and the server runs its guards again on the
//! new state.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. A test waits on the hold after the guards
//! (`Database::hold_after_guards_for_tests`), whose waits end at the hang guard only on a failure.
use std::{sync::Arc, time::Duration};

use ferrobase_data::{Authority, CollectionName, GuardHold, Row, RowId, Value as RowValue};
use ferrobase_js::{Pool, PoolSettings};
use ferrobase_sync::test_support::{Client, HANG_GUARD, TestServer, fresh_key, start_with_pool, test_id};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "state": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// A guard that refuses an update whose row after it has the state `a` and the title `x`: each field alone is good.
const BUNDLE: &str = r"
import { hooks, reject } from 'ferrobase:server'
hooks.guard('notes/notes', 'update', ({ values, old }) => {
    const row = { ...(old ?? {}), ...values }
    if (row.state === 'a' && row.title === 'x') throw reject('bad_pair', 'The state a needs another title')
})
";

/// Two write runtimes: a held write keeps its session while the second write takes one.
fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: ferrobase_js::default_server_sessions(2),
        shared_threads: 1,
        queue_wait: Duration::from_secs(3600),
        ..PoolSettings::default()
    }
}

/// The server with the note `n1`, whose title is `free` and whose state is `b`, and its pool.
async fn server() -> (TestServer, Arc<Pool>) {
    let (server, pool) = start_with_pool(SCHEMA, BUNDLE, settings()).await;
    let note = json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "free", "state": "b"}}]);
    server.write_full(note).unwrap();
    (server, pool)
}

/// The ops of an update of `n1` with `set`.
fn update(set: Value) -> Value {
    json!([{"op": "update", "collection": "notes/notes", "id": test_id("n1"), "set": set}])
}

/// Waits until a write reaches the hold after its guards.
fn reached(hold: &GuardHold) {
    tokio::task::block_in_place(|| hold.reached.recv_timeout(HANG_GUARD)).expect("a write reaches the hold after its guards");
}

/// The `writeResult` of the write `id` of `client`.
async fn result_of(client: &mut Client, id: &str) -> Value {
    loop {
        let message = client.next().await;
        if message["t"] == "writeResult" && message["id"] == id {
            return message;
        }
    }
}

/// The title and the state of `n1` now.
fn stored(server: &TestServer) -> (Option<RowValue>, Option<RowValue>) {
    let notes = CollectionName::parse("notes/notes").unwrap();
    let row: Row = server.database.get_record(&Authority::Full, &notes, &RowId::from(test_id("n1"))).unwrap().unwrap();
    (row.get("title").cloned(), row.get("state").cloned())
}

/// W1 (alice) sets `first` on `n1` and is held after its guards; W2 (bob) sets `second` and commits; then W1 goes on.
/// Gives the answers of W1 and W2.
async fn race(server: &TestServer, first: Value, second: Value) -> (Value, Value) {
    let hold = server.database.hold_after_guards_for_tests(1);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let mut bob = Client::connect(server.port, &test_id("bob")).await;
    alice.send(json!({"t": "write", "id": "w1", "key": fresh_key(), "ops": update(first)})).await;
    reached(&hold);
    let w2 = bob.write("w2", update(second)).await;
    hold.release.send(()).unwrap();
    (result_of(&mut alice, "w1").await, w2)
}

fn text(value: &str) -> Option<RowValue> {
    Some(RowValue::Text(value.into()))
}

/// W1 sets the state `a` (the title is `free`: it passes) and is held after its guard. W2 sets the title `x` (the state
/// is `b`: it passes) and commits. Before Task 3d, W1 then committed too, and the note had the state `a` and the title
/// `x`, which the guard refuses. Now the writer refuses W1 with `write_conflict`, and its guard runs again on the new row
/// and refuses it. The twin: W2 sets the title `y`, and W1 commits after its retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_guard_runs_again_on_a_row_that_another_write_changed() {
    let (server, _pool) = server().await;
    let (w1, w2) = race(&server, json!({"state": "a"}), json!({"title": "x"})).await;
    assert_eq!(w2["ok"], true, "{w2}");
    assert_eq!(w1["error"]["reason"], "bad_pair", "the guard runs again on the new row: {w1}");
    assert_eq!(stored(&server), (text("x"), text("b")), "the refused state is not stored");

    let (twin, _twin_pool) = self::server().await;
    let (w1, w2) = race(&twin, json!({"state": "a"}), json!({"title": "y"})).await;
    assert_eq!(w2["ok"], true, "{w2}");
    assert_eq!(w1["ok"], true, "the twin commits after its retry: {w1}");
    assert_eq!(stored(&twin), (text("y"), text("a")), "both writes are stored");
}

/// The guarded row changes before each of the 3 attempts of W1 reaches the writer: W1 gets `write_conflict`, and the
/// write key stores no answer, so the same write with the same key commits when it is sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_conflicts_give_write_conflict_and_store_no_answer() {
    let (server, _pool) = server().await;
    let hold = server.database.hold_after_guards_for_tests(3);
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let key = fresh_key();
    alice.send(json!({"t": "write", "id": "w1", "key": key, "ops": update(json!({"state": "c"}))})).await;
    for attempt in 0..3 {
        // A write that is not sent again never comes back to the hold: the wait ends at the hang guard.
        let came = tokio::task::block_in_place(|| hold.reached.recv_timeout(HANG_GUARD)).is_ok();
        assert!(came, "attempt {} of W1 reaches the hold after its guards", attempt + 1);
        let between = update(json!({"title": format!("between-{attempt}")}));
        tokio::task::block_in_place(|| server.write_full(between)).unwrap();
        hold.release.send(()).unwrap();
    }
    let answer = result_of(&mut alice, "w1").await;
    assert_eq!(answer["error"]["code"], "write_conflict", "{answer}");
    assert_eq!(stored(&server), (text("between-2"), text("b")), "W1 wrote nothing");

    let again = alice.write_keyed("w1-again", &key, update(json!({"state": "c"}))).await;
    assert_eq!(again["ok"], true, "the key stored no answer: {again}");
    assert_eq!(stored(&server), (text("between-2"), text("c")));
}
