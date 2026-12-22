//! The record audit log (design `docs/specs/2026-12-22-audit-core-design.md`) on a real binary: the test package `fbtest`
//! registers `items` with the field `title`, and each commit that changes an item writes one row of the core collection
//! `audit` in the same transaction.
//!
//! Test rules: no sleep, no poll, no time bound but `HANG_GUARD` on a failure path, no random input. A test waits on the
//! ready line and on the answers of a socket and of a route. Each data directory is a private (0700) tempdir.
use crate::common;

use std::collections::BTreeMap;
use std::path::Path;

use common::{PUBLIC_URL, Server, example_copy, ferrobase_test, start_command, token_for};
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use serde_json::{Value, json};

/// The app of the example with `fbtest` installed.
fn fbtest_app() -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("package.json")).expect("JSON");
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).expect("package.json");
    app
}

/// `ferrobase-test serve` with `fbtest` active.
fn start(app: &Path, data: &Path) -> Server {
    let (app, data) = (app.to_str().expect("a path"), data.to_str().expect("a path"));
    let mut command = ferrobase_test(&["serve", "--app", app, "--data", data, "--port", "0", "--public-url", PUBLIC_URL]);
    start_command(command.env("FERROBASE_PKG_FBTEST_TOKEN", "t1"))
}

/// A socket of the user with the test id of `name`.
async fn socket(server: &Server, data: &Path, name: &str) -> Client {
    let token = token_for(data, name);
    let (client, ready) = Client::connect_with_token_resuming(server.port(), &token, None).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client
}

/// Writes `ops` through `client` and gives the sequence number of the commit.
async fn write(client: &mut Client, id: &str, ops: Value) -> u64 {
    let answer = client.write(id, ops).await;
    assert_eq!(answer["ok"], true, "{answer}");
    answer["seq"].as_u64().expect("the seq of the write")
}

/// Each row of `audit`, as server code with full authority reads it (the route `find` of `fbtest`, with no user).
async fn audit_rows(server: &Server) -> Vec<Value> {
    let url = format!("{}/api/fbtest/data/find?collection=audit", server.url);
    let body = ferrobase_log::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new().timeout(HANG_GUARD).build();
        let response = match agent.get(&url).call() {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(error) => panic!("the request did not get an answer: {error}"),
        };
        let status = response.status();
        let text = response.into_string().expect("the body");
        assert_eq!(status, 200, "{text}");
        serde_json::from_str::<Value>(&text).expect("a JSON body")
    })
    .await
    .expect("the request task");
    body["rows"].as_array().expect("rows").clone()
}

/// The `_seq` of each row of `audit` by id, read from the data file (a row of a read has no `_seq`).
fn audit_seqs(data: &Path) -> BTreeMap<String, u64> {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open");
    let mut statement = conn.prepare("SELECT id, _seq FROM audit").expect("prepare");
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).expect("query").collect::<Result<_, _>>().expect("rows")
}

/// A1 (Task 1): alice creates an item and changes its title through sync. `audit` has one row for each commit: `create`
/// with `[null, "first"]` and `update` with `["first", "second"]`, both by the user alice, each with the `_seq` of its
/// commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_update_writes_an_audit_row() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    let server = start(app.path(), data.path());
    let mut alice = socket(&server, data.path(), "alice").await;
    let item = test_id("item-1");

    let created =
        write(&mut alice, "w1", json!([{"op": "insert", "collection": "fbtest/items", "row": {"id": item, "title": "first"}}])).await;
    let updated =
        write(&mut alice, "w2", json!([{"op": "update", "collection": "fbtest/items", "id": item, "set": {"title": "second"}}])).await;

    let rows = audit_rows(&server).await;
    let seqs = audit_seqs(data.path());
    let mut by_seq: Vec<(u64, &Value)> = rows.iter().map(|row| (seqs[row["id"].as_str().expect("id")], row)).collect();
    by_seq.sort_by_key(|(seq, _)| *seq);
    assert_eq!(
        by_seq.iter().map(|(seq, row)| (*seq, row["op"].clone())).collect::<Vec<_>>(),
        [(created, json!("create")), (updated, json!("update"))]
    );
    let seen: Vec<Value> = by_seq
        .iter()
        .map(|(_, row)| {
            json!({
                "op": row["op"], "collection": row["collection"], "record": row["record"], "parent": row["parent"],
                "actor_kind": row["actor_kind"], "actor": row["actor"], "changes": row["changes"],
            })
        })
        .collect();
    let row = |op: &str, changes: Value| {
        json!({
            "op": op, "collection": "fbtest/items", "record": item, "parent": null,
            "actor_kind": "user", "actor": test_id("alice"), "changes": changes,
        })
    };
    assert_eq!(seen, vec![row("create", json!({"title": [null, "first"]})), row("update", json!({"title": ["first", "second"]}))]);
}
