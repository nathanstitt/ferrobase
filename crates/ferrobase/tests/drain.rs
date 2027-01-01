//! The drain of a delete (`drain: true` on a `setNull` relation) on a running server: the delete of a client is
//! answered at once, the server nulls the rows in chunks with the hooks of the app, and the row goes with the last
//! step. The test waits on the sync socket for the delete of the row; it does not sleep.

use std::{path::Path, time::Duration};

use ferrobase_data::test_id;
use ferrobase_sync::test_support::Client;
use serde_json::{Value, json};

use crate::common::{self, example_copy, start_app_with};

/// A wait for an event that does not come within this time is a hang: the test fails. It is not a limit of the code.
const HANG_GUARD: Duration = Duration::from_secs(120);

/// The chunk of the test (`--writes-drain-chunk-rows`).
const CHUNK: usize = 10;

/// The links of the folder: two full chunks, and 5 rows for the last step.
const LINKS: usize = 25;

/// Subscribes `client` to `collection` with no filter and gives the rows of its snapshot.
async fn snapshot(client: &mut Client, sub: &str, collection: &str) -> Vec<Value> {
    client.send(json!({ "t": "sub", "id": sub, "collection": collection, "where": null })).await;
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let message = client.next().await;
            if message["t"] == "snapshot" && message["sub"] == sub {
                return message["rows"].as_array().cloned().unwrap_or_default();
            }
        }
    })
    .await
    .expect("no snapshot")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_of_a_client_drains_in_steps_with_the_hooks_of_the_app() {
    let app = example_copy();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/drain/packages/drn");
    common::copy_dir(&fixture, &app.path().join("packages/drn"));
    let data = ferrobase_testlog::private_tempdir();
    let server = start_app_with(app.path(), data.path(), &["--writes-drain-chunk-rows", &CHUNK.to_string()]);
    let (mut client, _) = common::connect_as(server.port(), data.path(), "ann", None).await;

    let folder = test_id("folder");
    let mut ops = vec![json!({"op": "insert", "collection": "drn/folders", "row": {"id": folder, "name": "inbox"}})];
    ops.extend(
        (0..LINKS)
            .map(|n| json!({"op": "insert", "collection": "drn/links", "row": {"id": test_id(&format!("link{n}")), "folder": folder}})),
    );
    let made = client.write("make", Value::Array(ops)).await;
    assert_eq!(made["ok"], true, "{}", made["error"]);
    assert_eq!(snapshot(&mut client, "folders", "drn/folders").await.len(), 1);

    // The delete is accepted: its answer is success, and the folder is still there.
    let deleted = client.write("delete", json!([{"op": "delete", "collection": "drn/folders", "id": folder}])).await;
    assert_eq!(deleted["ok"], true, "{}", deleted["error"]);

    let accepted = deleted["seq"].as_u64().expect("the answer of an accepted delete has a seq");

    // The folder goes with the last step of the drain. The commit of the accept comes first, with no delete of the
    // folder: a client settles its delete call on that commit, and shows the folder again until the last step.
    let commits = tokio::time::timeout(HANG_GUARD, async {
        let mut commits = Vec::new();
        loop {
            let frame = client.next().await;
            if frame["t"] == "commit" {
                commits.push(frame["seq"].as_u64().expect("a commit has a seq"));
            }
            if frame["t"] == "change" && frame["sub"] == "folders" && frame["event"] == "delete" {
                assert_eq!(frame["id"], folder.as_str(), "{frame}");
                return commits;
            }
        }
    })
    .await
    .expect("the folder was not deleted: the drain did not end");
    assert!(commits.contains(&accepted), "the commit {accepted} of the accept came before the delete of the folder: {commits:?}");

    let links = snapshot(&mut client, "links", "drn/links").await;
    assert_eq!(links.len(), LINKS);
    for link in &links {
        assert_eq!(link["folder"], Value::Null, "{link}");
        assert_eq!(link["_version"], 2, "each link changed one time: {link}");
    }
    // The `beforeCommit` hook of the links ran for each step, with the links of that step.
    let mut counts: Vec<u64> =
        snapshot(&mut client, "marks", "drn/marks").await.iter().map(|mark| mark["count"].as_u64().expect("a count")).collect();
    counts.sort_unstable();
    assert_eq!(counts, vec![5, 10, 10]);
}
