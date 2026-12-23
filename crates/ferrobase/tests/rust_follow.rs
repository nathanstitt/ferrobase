//! The follow handle of a Rust package on a real binary (plan mail-1b, Task 6, rulings 11 and 12): the routes `follow` of
//! the test package `fbtest` start a task that calls `cx.follow(after).next()` on `ferrobase-test serve` and keep each
//! batch. A follow gives the changes of the package's own collections and of `user_groups` and `group_members`, not of
//! `users`; with no change, `next` waits for a commit. The tests of the read are in
//! `crates/ferrobase-data/tests/follow.rs`.
//!
//! Test rules: no sleep, no poll, no time bound but `HANG_GUARD` on a failure path, no random input. A test waits on the
//! ready line, on the answer of a socket and on the follow route, which answers when the task reached the counts that the
//! query names.
use crate::common;

use std::path::Path;

use common::{PUBLIC_URL, Server, auth_json, example_copy, ferrobase_test, start_command, token_for};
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

/// `ferrobase-test serve` with `fbtest` active, the roles `owner, admin, member` and the managers `owner, admin`.
fn start(app: &Path, data: &Path) -> Server {
    let (app, data) = (app.to_str().expect("a path"), data.to_str().expect("a path"));
    let mut command = ferrobase_test(&["serve", "--app", app, "--data", data, "--port", "0", "--public-url", PUBLIC_URL]);
    command.args(["--set", "auth.roles=owner,admin,member", "--set", "auth.managerRoles=owner,admin"]);
    start_command(command.env("FERROBASE_PKG_FBTEST_TOKEN", "t1"))
}

/// The status and the JSON body of `<method> <path>` with `body`. The request runs on the blocking pool; it fails the test
/// when it hangs for `HANG_GUARD`.
async fn call(server: &Server, method: &'static str, path: String, body: Option<Value>) -> (u16, Value) {
    let url = format!("{}{path}", server.url);
    ferrobase_log::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new().timeout(HANG_GUARD).build();
        let request = agent.request(method, &url);
        let sent = match body {
            Some(body) => request.set("Content-Type", "application/json").send_string(&body.to_string()),
            None => request.call(),
        };
        let response = match sent {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(error) => panic!("the request did not get an answer: {error}"),
        };
        let status = response.status();
        let text = response.into_string().expect("the body");
        (status, serde_json::from_str(&text).expect("a JSON body"))
    })
    .await
    .expect("the request task")
}

/// Starts a follow of `fbtest` from the newest number and gives that number.
async fn follow_from_now(server: &Server) -> u64 {
    let (status, body) = call(server, "POST", "/api/fbtest/follow".into(), Some(json!({}))).await;
    assert_eq!(status, 200, "{body}");
    body["after"].as_u64().expect("a number")
}

/// What the follow task did, when it called `next` `calls` times and its last batch is through `through`.
async fn seen(server: &Server, calls: u64, through: u64) -> Value {
    let (status, body) = call(server, "GET", format!("/api/fbtest/follow?calls={calls}&through={through}"), None).await;
    assert_eq!(status, 200, "{body}");
    assert!(body["error"].is_null(), "the follow failed: {body}");
    body
}

/// A socket of the user with the test id of `name`.
async fn socket(server: &Server, data: &Path, name: &str) -> Client {
    let token = token_for(data, name);
    let (client, ready) = Client::connect_with_token_resuming(server.port(), &token, None).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client
}

/// Makes the user `name` (email `<name>@example.test`) with `role`.
fn create(data: &Path, name: &str, role: &str) {
    let email = format!("{name}@example.test");
    let created = auth_json(
        data,
        &["create-user", "--id", &test_id(name), "--email", &email, "--role", role, "--password-stdin"],
        "a long password of a test user\n",
    );
    assert_eq!(created["ok"], true, "{created}");
}

/// Writes `ops` through `client` and gives the sequence number of the commit.
async fn write(client: &mut Client, id: &str, ops: Value) -> u64 {
    let answer = client.write(id, ops).await;
    assert_eq!(answer["ok"], true, "{answer}");
    answer["seq"].as_u64().expect("the seq of the write")
}

/// The (collection, id) of each change of each batch.
fn changes(seen: &Value) -> Vec<(String, String)> {
    let batches = seen["batches"].as_array().expect("batches");
    batches
        .iter()
        .flat_map(|batch| batch["changes"].as_array().expect("changes").iter())
        .map(|change| (change["collection"].as_str().expect("a collection").to_string(), change["id"].as_str().expect("an id").to_string()))
        .collect()
}

/// F5 `a_package_follows_group_writes`: fbtest follows from the newest number; an admin adds bob to a group through sync,
/// the operator changes the role of bob, and the admin writes an item. The batches have the `group_members` row and the item,
/// and no change of `users`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_package_follows_group_writes() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    let server = start(app.path(), data.path());
    create(data.path(), "admin", "admin");
    let mut boss = socket(&server, data.path(), "admin").await;
    // Bob is made before the follow starts. A role change closes his sessions, so the admin writes the item.
    token_for(data.path(), "bob");
    let group = json!([{"op": "insert", "collection": "user_groups", "row": {"id": test_id("team-a"), "name": "team-a"}}]);
    write(&mut boss, "w1", group).await;

    follow_from_now(&server).await;
    let membership = json!([{"op": "insert", "collection": "group_members",
        "row": {"id": test_id("m-bob"), "group_id": test_id("team-a"), "user": test_id("bob")}}]);
    write(&mut boss, "w2", membership).await;
    let role = auth_json(data.path(), &["set-role", "--user", "bob@example.test", "--role", "admin"], "");
    assert_eq!(role["ok"], true, "{role}");
    let item = json!([{"op": "insert", "collection": "fbtest/items", "row": {"id": test_id("item-1"), "title": "one"}}]);
    let last = write(&mut boss, "w3", item).await;

    let seen = seen(&server, 1, last).await;
    let changes = changes(&seen);
    assert!(changes.contains(&("group_members".to_string(), test_id("m-bob"))), "the membership: {changes:?}");
    assert!(changes.contains(&("fbtest/items".to_string(), test_id("item-1"))), "the item: {changes:?}");
    assert!(changes.iter().all(|(collection, _)| collection != "users"), "no change of users: {changes:?}");
    assert!(!changes.iter().any(|(_, id)| *id == test_id("team-a")), "the group was written before the follow: {changes:?}");
}

/// The (collection, id) of each change of each batch that is a delete.
fn deletes(seen: &Value) -> Vec<(String, String)> {
    let batches = seen["batches"].as_array().expect("batches");
    batches
        .iter()
        .flat_map(|batch| batch["changes"].as_array().expect("changes").iter())
        .filter(|change| change["deleted"] == true)
        .map(|change| (change["collection"].as_str().expect("a collection").to_string(), change["id"].as_str().expect("an id").to_string()))
        .collect()
}

/// F12 (final wave of mail-1b, item 8, ruling R37): with the core migrations of the binary, the delete of a user (the
/// command `auth delete-user`, which keeps the row in the state "deleted" and deletes its memberships in its write; 1c
/// spec 6a) and the delete of a group (a sync write, by the foreign key) remove their memberships, and the follow of
/// fbtest sees each membership go. The twin: a membership of a user and a group that stay is not in a batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_package_follows_cascade_deletes_of_memberships() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    let server = start(app.path(), data.path());
    create(data.path(), "admin", "admin");
    let mut boss = socket(&server, data.path(), "admin").await;
    for name in ["bob", "cara"] {
        token_for(data.path(), name);
    }
    let made = json!([
        {"op": "insert", "collection": "user_groups", "row": {"id": test_id("team-a"), "name": "team-a"}},
        {"op": "insert", "collection": "user_groups", "row": {"id": test_id("team-b"), "name": "team-b"}},
        {"op": "insert", "collection": "group_members", "row": {"id": test_id("m-bob"), "group_id": test_id("team-a"), "user": test_id("bob")}},
        {"op": "insert", "collection": "group_members", "row": {"id": test_id("m-cara"), "group_id": test_id("team-b"), "user": test_id("cara")}},
        {"op": "insert", "collection": "group_members", "row": {"id": test_id("m-kept"), "group_id": test_id("team-a"), "user": test_id("cara")}}
    ]);
    write(&mut boss, "w1", made).await;

    follow_from_now(&server).await;
    let deleted = auth_json(data.path(), &["delete-user", "--user", &test_id("bob")], "");
    assert_eq!(deleted["ok"], true, "{deleted}");
    let group = json!([{"op": "delete", "collection": "user_groups", "id": test_id("team-b")}]);
    let last = write(&mut boss, "w2", group).await;

    let seen = seen(&server, 1, last).await;
    let mut deletes = deletes(&seen);
    deletes.sort();
    let mut expected = vec![
        ("group_members".to_string(), test_id("m-bob")),
        ("group_members".to_string(), test_id("m-cara")),
        ("user_groups".to_string(), test_id("team-b")),
    ];
    expected.sort();
    assert_eq!(deletes, expected, "the deletes of the follow");
    assert!(!changes(&seen).iter().any(|(_, id)| *id == test_id("m-kept")), "the twin: the kept membership is not in a batch");
}

/// F6 `follow_waits_for_a_commit`: with no new change, `next` does not return: the route sees the task in its first call
/// of `next` with no batch. The test writes an item after it sees that; the first batch then holds the item.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follow_waits_for_a_commit() {
    let (app, data) = (fbtest_app(), ferrobase_testlog::private_tempdir());
    let server = start(app.path(), data.path());
    let mut bob = socket(&server, data.path(), "bob").await;

    follow_from_now(&server).await;
    let waiting = seen(&server, 1, 0).await;
    assert_eq!(waiting["calls"], 1, "{waiting}");
    assert_eq!(waiting["batches"], json!([]), "next returned with no change: {waiting}");

    let item = json!([{"op": "insert", "collection": "fbtest/items", "row": {"id": test_id("item-1"), "title": "one"}}]);
    let seq = write(&mut bob, "w1", item).await;
    let seen = seen(&server, 1, seq).await;
    let batches = seen["batches"].as_array().expect("batches");
    assert_eq!(batches.len(), 1, "{seen}");
    assert_eq!(changes(&seen), vec![("fbtest/items".to_string(), test_id("item-1"))]);
}
