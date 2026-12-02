//! The bound on the queries of `sub` (`SUB_QUERY_PERMITS`): many `sub` frames that arrive at once run
//! only a few queries at a time, and every one is answered.
use std::time::Duration;

use ferrobase_data::{Hooks, HooksFactory, NoHooks, User};
use ferrobase_sync::{
    limits::{HubConfig, Limits},
    server::{CLOSE_TRY_AGAIN, SUB_QUERY_PERMITS},
    test_support::{Client, Held, PROJECTS_SCHEMA, TestServer, start_with_config, start_with_sub_queries},
};
use serde_json::{Value, json};

/// `notes`: every user reads and creates every row.
const NOTES_SCHEMA: &str = r#"{
    "formatVersion": 2,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": null, "delete": null }
        }
    }
}"#;

fn alice() -> User {
    User { id: "alice".into(), role: "member".into() }
}

fn insert(index: usize) -> Value {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": format!("n{index:05}"), "title": "t"}}])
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
        clients.push(Client::connect(server.port, "alice").await);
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
    let mut client = Client::connect(server.port, "alice").await;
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
}

/// The own queue of a waiting connection has a bound (8 times the commit buffer): a connection that is
/// never served is still closed with `fell_behind`.
#[tokio::test]
async fn a_waiting_connection_whose_queue_passes_its_bound_is_closed_with_fell_behind() {
    const BUFFER: usize = 2;
    let config = HubConfig { limits: Limits { sub_queries: 1, commit_buffer: BUFFER, ..Limits::default() }, ..HubConfig::default() };
    let server = start_with_config(NOTES_SCHEMA, no_hooks(), config).await;
    let mut client = Client::connect(server.port, "alice").await;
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
