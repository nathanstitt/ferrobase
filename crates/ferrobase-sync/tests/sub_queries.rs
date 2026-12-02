//! The bound on the queries of `sub` (`SUB_QUERY_PERMITS`): many `sub` frames that arrive at once run
//! only a few queries at a time, and every one is answered.
use std::time::Duration;

use ferrobase_data::{Hooks, HooksFactory, NoHooks};
use ferrobase_sync::{
    server::SUB_QUERY_PERMITS,
    test_support::{Client, PROJECTS_SCHEMA, start_with_sub_queries},
};
use serde_json::json;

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
