//! Fact U7 (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, sections 15 and 22): `ferrobase dev` starts its
//! backend again in the process while sync clients are connected. The hub closes each socket with 1012 and waits for
//! each connection task, the database stops its writer thread, the same data directory opens again under a new hub on
//! the same listener, and a client resumes its session and gets a delta.
use ferrobase_data::{Hooks, HooksFactory, NoHooks, User, WriteError};
use ferrobase_sync::{
    server::CLOSE_SERVICE_RESTART,
    test_support::{Client, TestServer, start, test_id},
};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const NOTES: &str = "notes/notes";

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn alice() -> User {
    User { id: test_id("alice").into(), role: "member".into() }
}

fn note(id: &str, title: &str) -> Value {
    json!([{"op": "insert", "collection": NOTES, "row": {"id": test_id(id), "title": title}}])
}

/// The next frame that is not a `change` or a `commit` of the live feed.
async fn answer(client: &mut Client) -> Value {
    loop {
        let frame = client.next().await;
        if frame["t"] != "change" && frame["t"] != "commit" {
            return frame;
        }
    }
}

#[tokio::test]
async fn close_all_closes_each_socket_with_1012_and_ends_each_task() {
    let server = start(SCHEMA, no_hooks()).await;
    let mut first = Client::connect(server.port, &test_id("alice")).await;
    let mut second = Client::connect(server.port, &test_id("bob")).await;
    let mut before_hello = Client::connect_raw(server.port).await;
    server.hub.until("three open sockets", |hub| hub.open_sockets() == 3).await;
    assert_eq!(server.hub.connection_count(), 2);

    server.hub.close_all(CLOSE_SERVICE_RESTART, "backend_restart").await;
    // Each connection task has ended when the call returns: no wait.
    assert_eq!((server.hub.open_sockets(), server.hub.connection_count()), (0, 0));
    for client in [&mut first, &mut second, &mut before_hello] {
        assert_eq!(client.read_close().await, Some((1012, "backend_restart".into())));
    }
}

#[tokio::test]
async fn after_shutdown_the_same_directory_opens_and_a_client_resumes_with_deltas() {
    let mut server: TestServer = start(SCHEMA, no_hooks()).await;
    server.write_as(&alice(), note("n1", "one")).unwrap();
    let (mut client, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    let session = ready["session"].as_str().unwrap().to_string();
    client.send(json!({"t": "sub", "id": "s", "collection": NOTES, "where": null})).await;
    let snapshot = answer(&mut client).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    let held = snapshot["seq"].as_u64().unwrap();
    let written = server.write_as(&alice(), note("n2", "two")).unwrap();

    server.restart_in_process().await;
    assert_eq!(client.read_close().await, Some((CLOSE_SERVICE_RESTART, "backend_restart".into())));

    let port = server.port;
    let (mut client, ready) = Client::connect_resuming(port, &test_id("alice"), Some(&session)).await;
    assert_eq!(ready["resumed"], true, "{ready}");
    assert_eq!(ready["seq"].as_u64(), Some(written), "{ready}");
    client.send(json!({"t": "sub", "id": "s", "collection": NOTES, "where": null, "since": held})).await;
    let delta = answer(&mut client).await;
    assert_eq!(delta["t"], "delta", "{delta}");
    let rows: Vec<&str> = delta["rows"].as_array().unwrap().iter().map(|row| row["title"].as_str().unwrap()).collect();
    assert_eq!(rows, ["two"], "{delta}");

    // The new hub gets the commits of the database that it opened: the live feed goes on.
    server.write_as(&alice(), note("n3", "three")).unwrap();
    let change = client.next().await;
    assert_eq!((change["t"].as_str(), change["row"]["title"].as_str()), (Some("change"), Some("three")), "{change}");
}

#[tokio::test]
async fn a_write_after_shutdown_is_stopped_and_a_read_works() {
    let server = start(SCHEMA, no_hooks()).await;
    let seq = server.write_as(&alice(), note("n1", "one")).unwrap();
    server.database.shutdown();
    match server.write_as(&alice(), note("n2", "two")) {
        Err(WriteError::Storage(message)) => assert!(message.contains("stopped"), "{message}"),
        other => panic!("a write after shutdown must fail as stopped: {other:?}"),
    }
    assert_eq!(server.database.seq().unwrap(), seq);
    // A second call does nothing.
    server.database.shutdown();
}

#[tokio::test]
async fn a_socket_that_upgrades_during_close_all_is_closed_too() {
    let server = start(SCHEMA, no_hooks()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    // Each connection task waits at its end until the guard goes, so `close_all` stays in its wait for the tasks.
    let ends = server.hub.hold_task_ends().await;
    let hub = server.hub.clone();
    let closing = tokio::spawn(async move { hub.close_all(CLOSE_SERVICE_RESTART, "backend_restart").await });
    // The connection gave its places back before its close frame: `close_all` has begun.
    server.hub.until("the socket closed", |hub| hub.open_sockets() == 0).await;
    let late = Client::try_connect_raw(server.port, None).await;
    assert!(!closing.is_finished(), "close_all must still wait for the held task");
    assert!(matches!(late, Err(503)), "an upgrade during close_all must get 503, never a socket");
    drop(ends);
    closing.await.unwrap();
    assert_eq!(client.read_close().await, Some((CLOSE_SERVICE_RESTART, "backend_restart".into())));
}
