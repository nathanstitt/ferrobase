//! The bound on the queries of `sub` (`SUB_QUERY_PERMITS`): many `sub` frames that arrive at once run
//! only a few queries at a time, and every one is answered.
use std::time::Duration;

use ferrobase_data::{Hooks, HooksFactory, NoHooks, User};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    server::{CLOSE_TRY_AGAIN, SUB_QUERY_PERMITS},
    test_support::{Client, Held, PROJECTS_SCHEMA, TestServer, start_with_config, start_with_sub_queries, test_id},
};
use serde_json::{Value, json};

/// `notes`: every user reads and creates every row.
const NOTES_SCHEMA: &str = r#"{
    "formatVersion": 5,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

fn alice() -> User {
    User { id: test_id("alice").into(), role: "member".into() }
}

fn insert(index: usize) -> Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(&format!("n{index:05}")), "title": "t"}}])
}

/// Waits (for an event, with a generous limit) until `done` is true.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// Writes the inserts `from..to` as one commit each, on a blocking thread, and returns the last seq.
async fn write_range(server: &TestServer, from: usize, to: usize) -> u64 {
    let database = server.database.clone();
    tokio::task::spawn_blocking(move || {
        let mut last = 0;
        for index in from..to {
            let ops: Vec<ferrobase_sync::protocol::WriteOp> = serde_json::from_value(insert(index)).unwrap();
            let ops = ops.into_iter().map(|op| ferrobase_data::Op::try_from(op).unwrap()).collect();
            last = database.write(&alice(), ops).unwrap();
        }
        last
    })
    .await
    .unwrap()
}

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

#[test]
fn the_default_is_8() {
    assert_eq!(SUB_QUERY_PERMITS, 8);
}

/// Six clients send a `sub` while every permit is taken: all six wait (none runs), and when the permits
/// come back all six get their snapshot, with at most the limit of queries at once.
#[tokio::test]
async fn no_more_subscription_queries_run_than_the_limit_and_all_are_answered() {
    const LIMIT: usize = 2;
    const CLIENTS: usize = 6;
    let server = start_with_sub_queries(PROJECTS_SCHEMA, no_hooks(), LIMIT).await;
    let mut clients = Vec::new();
    for _ in 0..CLIENTS {
        clients.push(Client::connect(server.port, &test_id("alice")).await);
    }
    let held = server.hub.hold_sub_permits().await;
    for (index, client) in clients.iter_mut().enumerate() {
        client.send(json!({"t": "sub", "id": format!("s{index}"), "collection": "notes/projects", "where": null})).await;
    }
    // Wait for the event, not for a time: every `sub` has reached the permit.
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.hub.sub_queries().waiting < CLIENTS {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the six sub frames reach the permit");
    assert_eq!(server.hub.sub_queries().running, 0, "no query runs while the permits are taken");
    drop(held);
    for (index, client) in clients.iter_mut().enumerate() {
        let answer = client.next().await;
        assert_eq!((answer["t"].as_str(), answer["sub"].as_str()), (Some("snapshot"), Some(format!("s{index}").as_str())), "{answer}");
    }
    let counts = server.hub.sub_queries();
    assert_eq!((counts.waiting, counts.running), (0, 0));
    assert!(counts.peak >= 1 && counts.peak <= LIMIT, "{counts:?}");
}

/// A connection whose `sub` waits for a permit while 5000 commits happen keeps receiving them into its
/// own queue: the hub does not drop it, and after the answer its other subscription gets every change, in
/// order, and holds the rows of a new snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_waits_for_a_permit_takes_its_commits_and_its_other_subscription_misses_none() {
    const COMMITS: usize = 5000;
    let config = HubConfig { limits: Limits { sub_queries: 1, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(NOTES_SCHEMA, no_hooks(), config).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    client.send(json!({"t": "sub", "id": "a", "collection": "notes/notes", "where": null})).await;
    held.apply(&client.next().await);
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "b", "collection": "notes/notes", "where": null})).await;
    until("the sub waits", || server.hub.sub_queries().waiting == 1).await;
    let mut last = 0;
    // In steps of 500, each below the channel's 1024: the connection must take them into its own queue.
    for step in 0..COMMITS / 500 {
        last = write_range(&server, step * 500, (step + 1) * 500).await;
        let written = (step + 1) * 500;
        until("the waiting connection takes the commits into its queue", || server.hub.sub_queries().queued_commits == written).await;
        assert_eq!(server.hub.connection_count(), 1, "the hub dropped the waiting connection");
    }
    drop(permits);
    let frames = client.apply_until_commit(&mut held, last).await;
    let changes = frames.iter().filter(|frame| frame["t"] == "change" && frame["sub"] == "a").count();
    assert_eq!(changes, COMMITS, "the other subscription got every change");
    let now = server.rows_of(&alice(), "notes/notes", &Value::Null).unwrap();
    assert_eq!(held.subs["a"], now);
    assert_eq!(held.subs["b"], now);
    assert_eq!(server.hub.sub_queries().queued_commits, 0);
    // The queued commits go out one commit at a time: no send carries more than the frames of one commit
    // (a change and the commit marker here), so the frames of 5000 commits are never in memory at once.
    assert!(server.hub.sub_queries().peak_frames_per_send <= 2, "{:?}", server.hub.sub_queries());
}

/// The own queue of a waiting connection has a bound (8 times the commit buffer): a connection that is
/// never served is still closed with `fell_behind`.
#[tokio::test]
async fn a_waiting_connection_whose_queue_passes_its_bound_is_closed_with_fell_behind() {
    const BUFFER: usize = 2;
    let config = HubConfig { limits: Limits { sub_queries: 1, commit_buffer: BUFFER, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(NOTES_SCHEMA, no_hooks(), config).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let _permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "b", "collection": "notes/notes", "where": null})).await;
    until("the sub waits", || server.hub.sub_queries().waiting == 1).await;
    for index in 0..BUFFER * 8 {
        server.write_as(&alice(), insert(index)).unwrap();
        until("the connection takes the commit", || server.hub.sub_queries().queued_commits == index + 1).await;
    }
    server.write_as(&alice(), insert(BUFFER * 8)).unwrap();
    let (code, reason) = client.read_close().await.expect("a close frame");
    assert_eq!((code, reason.as_str()), (CLOSE_TRY_AGAIN, "fell_behind"));
    until("the queue is empty again", || server.hub.sub_queries().queued_commits == 0).await;
}

/// While its `sub` waits for a permit, the connection still reads its socket: a `ping` gets its `pong` at
/// once, and the other frames (an `unsub` of another subscription, a `write`) are kept in order and handled
/// after the answer, behind the commits that came during the wait.
#[tokio::test]
async fn during_a_permit_wait_a_ping_gets_its_pong_and_other_frames_are_handled_in_order_after_the_answer() {
    let config = HubConfig { limits: Limits { sub_queries: 1, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(NOTES_SCHEMA, no_hooks(), config).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(json!({"t": "sub", "id": "a", "collection": "notes/notes", "where": null})).await;
    assert_eq!(client.next().await["t"], "snapshot");
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "b", "collection": "notes/notes", "where": null})).await;
    until("the sub waits", || server.hub.sub_queries().waiting == 1).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}), "no pong during the wait");
    let first = server.write_as(&alice(), insert(1)).unwrap();
    // A commit in the connection's channel and a frame have no promised order (spec section 9.4): the commit
    // is in the connection's queue before the frames come, so it goes before them.
    until("the connection takes the commit", || server.hub.sub_queries().queued_commits == 1).await;
    client.send(json!({"t": "unsub", "id": "a"})).await;
    client.send(json!({"t": "write", "id": "w1", "key": "0123456789abcdef0", "ops": insert(2)})).await;
    // The client gets nothing else while the query waits.
    client.expect_nothing_before_pong().await;
    drop(permits);
    let mut seen = Vec::new();
    while seen.last() != Some(&("commit".to_string(), first + 1)) {
        let frame = client.next().await;
        seen.push((frame["t"].as_str().unwrap().to_string(), if frame["t"] == "commit" { frame["seq"].as_u64().unwrap() } else { 0 }));
        if frame["t"] == "change" {
            assert_eq!(frame["sub"], if frame["seq"] == first { "a" } else { "b" }, "{frame}");
        }
    }
    let kinds: Vec<&str> = seen.iter().map(|(kind, _)| kind.as_str()).collect();
    // The answer, then the commit of the wait (a change of `a` only: `b`'s snapshot holds it), then the
    // `unsub` of `a` (no frame) and the write, then the write's commit (a change of `b` only).
    assert_eq!(kinds, ["snapshot", "change", "commit", "writeResult", "change", "commit"], "{seen:?}");
}

/// A client that follows the client's keepalive rule (a `ping` after a silence, and the socket counted dead
/// when no frame comes within the pong time) keeps its socket through a permit wait that lasts many times
/// that rule's time, and gets its answer.
#[tokio::test]
async fn a_client_with_the_keepalive_rule_of_the_client_stays_through_a_long_permit_wait() {
    const PING_AFTER: Duration = Duration::from_millis(150);
    const PONG_TIMEOUT: Duration = Duration::from_millis(100);
    let config = HubConfig { limits: Limits { sub_queries: 1, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(NOTES_SCHEMA, no_hooks(), config).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "b", "collection": "notes/notes", "where": null})).await;
    let started = std::time::Instant::now();
    let mut pings = 0;
    while started.elapsed() < 8 * (PING_AFTER + PONG_TIMEOUT) {
        if let Some(frame) = client.next_within(PING_AFTER).await {
            panic!("no answer can come while the permits are held: {frame}");
        }
        client.send(json!({"t": "ping"})).await;
        pings += 1;
        assert_eq!(
            client.next_within(PONG_TIMEOUT).await,
            Some(json!({"t": "pong"})),
            "the client would drop its socket after ping {pings}"
        );
    }
    drop(permits);
    assert_eq!(client.next().await["t"], "snapshot");
}

/// A binary frame during a permit wait is refused in its arrival order: after the frames that came
/// before it, not ahead of them.
#[tokio::test]
async fn a_binary_frame_during_a_permit_wait_is_refused_in_its_order() {
    let config = HubConfig { limits: Limits { sub_queries: 1, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(NOTES_SCHEMA, no_hooks(), config).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "b", "collection": "notes/notes", "where": null})).await;
    until("the sub waits", || server.hub.sub_queries().waiting == 1).await;
    client.send(json!({"t": "write", "id": "w1", "key": "0123456789abcdef0", "ops": insert(1)})).await;
    client.send_binary(vec![1, 2, 3]).await;
    client.expect_nothing_before_pong().await;
    drop(permits);
    let mut kinds = Vec::new();
    for _ in 0..5 {
        let frame = client.next().await;
        kinds.push(format!(
            "{}{}",
            frame["t"].as_str().unwrap(),
            frame["code"].as_str().map(|code| format!(" {code}")).unwrap_or_default()
        ));
    }
    // The answer, the write that came before the binary frame, then the refusal of the binary frame (it came
    // before the write's commit was made), then the write's commit.
    assert_eq!(kinds, ["snapshot", "writeResult", "error invalid_message", "change", "commit"]);
}

/// Fact for Part B (spec section 17 item 7): a frame that arrives while the pending query slot is busy waits
/// in the connection's queue of frames, in its arrival order, whatever its type. A second `sub` behind a
/// waiting `sub` takes the slot only after the first answer, and a frame behind the second `sub` (here a
/// `keys`, which protocol 3 does not know) is handled only after the second answer. So a `keys` that the
/// client sends after its `sub` is never handled before that `sub`, with no change of the client's order.
#[tokio::test]
async fn keys_item7_a_frame_behind_a_waiting_sub_is_queued_and_handled_after_that_sub_in_arrival_order() {
    let config = HubConfig { limits: Limits { sub_queries: 1, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(NOTES_SCHEMA, no_hooks(), config).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let permits = server.hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "b", "collection": "notes/notes", "where": null})).await;
    until("the sub waits", || server.hub.sub_queries().waiting == 1).await;
    client.send(json!({"t": "sub", "id": "c", "collection": "notes/notes", "where": null})).await;
    client.send(json!({"t": "keys", "sub": "c", "n": 1, "add": [test_id("n1")]})).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await, json!({"t": "pong"}), "the ping is answered while the sub waits");
    // Only the first `sub` reached the permit: the second waits in the queue of frames, not for the permit.
    assert_eq!(server.hub.sub_queries().waiting, 1);
    drop(permits);
    let mut seen = Vec::new();
    for _ in 0..3 {
        let frame = client.next().await;
        seen.push(format!("{} {}", frame["t"].as_str().unwrap(), frame["sub"].as_str().or(frame["code"].as_str()).unwrap_or_default()));
    }
    assert_eq!(seen, ["snapshot b", "snapshot c", "error invalid_message"]);
}
