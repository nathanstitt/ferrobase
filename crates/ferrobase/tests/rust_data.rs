//! The data handles of a Rust package in `serve` (plan dav-1b, Task 7): the routes of the test package `fbtest` call
//! `PackageContext::as_user` and `PackageContext::system`, and the JS package `crm` (a peer of `fbtest`) has the rules,
//! the guard and the hooks that each write must run (fact B5).
//!
//! Test rules: no sleep, no poll, no time bound but `HANG_GUARD` on a failure path, no random input. A test waits on the
//! ready line and on stderr lines (through a channel). Each data directory is a private (0700) tempdir.
use crate::common;

use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::{Receiver, channel};

use common::{PUBLIC_URL, Server, auth_json, example_copy, ferrobase_test};
use ferrobase_sync::test_support::{HANG_GUARD, test_id};
use serde_json::{Value, json};

/// The schema of `crm`: deals that their owner reads and writes, and a log that only server code writes.
const CRM_SCHEMA: &str = "import { and, collection, defineSchema, eq, or, relation, text, user } from '@ferrobase/client/schema'
export default defineSchema({
    deals: collection({
        fields: {
            owner: relation('users', { required: true, onDelete: 'cascade' }),
            title: text({ required: true }),
        },
        rules: {
            read: (deal) => eq(deal.owner, user.id),
            create: (deal) => eq(deal.owner, user.id),
            update: (deal) => eq(deal.owner, user.id),
            delete: (deal) => eq(deal.owner, user.id),
        },
    }),
    log: collection({
        fields: { deal: text({ required: true }) },
        rules: { read: () => and(), create: () => or(), update: () => or(), delete: () => or() },
    }),
})
";

const CRM_MIGRATION: &str = "-- ferrobase migration, format 1
-- up
CREATE TABLE \"crm_deals\" (
    \"id\" TEXT PRIMARY KEY NOT NULL,
    \"owner\" TEXT NOT NULL REFERENCES \"users\"(\"id\") ON DELETE CASCADE,
    \"title\" TEXT NOT NULL,
    \"_version\" INTEGER NOT NULL DEFAULT 1,
    \"_seq\" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX \"ix_crm_deals:_seq\" ON \"crm_deals\" (\"_seq\");
CREATE TABLE \"crm_log\" (
    \"id\" TEXT PRIMARY KEY NOT NULL,
    \"deal\" TEXT NOT NULL,
    \"_version\" INTEGER NOT NULL DEFAULT 1,
    \"_seq\" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX \"ix_crm_log:_seq\" ON \"crm_log\" (\"_seq\");
-- down
-- This step loses the data of: crm_deals, crm_log
DROP TABLE \"crm_deals\";
DROP TABLE \"crm_log\";
";

/// The server code of `crm`: a guard that refuses the title `no`, a `before` hook that sets the title to upper case, an
/// `after` hook that writes a log row (with the id of the deal) and then logs one line, and the labels of `fbtest`.
const CRM_SERVER: &str = "import { hooks, registries, reject } from 'ferrobase:server'
registries.provide('fbtest.labels', 'crm/deals')
registries.provide('fbtest.labels', 'other/stuff')
registries.provide('fbtest.labels', 'crm/log')
hooks.guard('crm/deals', 'create', async ({ values }) => {
    if (values.title === 'no') throw reject('crm_no', 'No deal is named no', { field: 'title' })
})
hooks.before('crm/deals', 'create', ({ record }) => {
    record.title = record.title.toUpperCase()
})
hooks.after('crm/deals', 'create', async ({ record, db }) => {
    await db.create('crm/log', { id: record.id, deal: record.id })
    console.info('crm_after_done ' + record.id)
})
";

const OTHER_SCHEMA: &str = "import { and, collection, defineSchema, text } from '@ferrobase/client/schema'
export default defineSchema({
    stuff: collection({
        fields: { title: text({ required: true }) },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),
})
";

const OTHER_MIGRATION: &str = "-- ferrobase migration, format 1
-- up
CREATE TABLE \"other_stuff\" (
    \"id\" TEXT PRIMARY KEY NOT NULL,
    \"title\" TEXT NOT NULL,
    \"_version\" INTEGER NOT NULL DEFAULT 1,
    \"_seq\" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX \"ix_other_stuff:_seq\" ON \"other_stuff\" (\"_seq\");
-- down
-- This step loses the data of: other_stuff
DROP TABLE \"other_stuff\";
";

/// Writes the JS package `name` with its manifest, schema and migration, and its server code when `server` is given.
fn write_package(app: &Path, name: &str, peers: &str, schema: &str, migration: &str, server: Option<&str>) {
    let dir = app.join("packages").join(name);
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    let server_field = if server.is_some() { ", server: 'server/index.ts'" } else { "" };
    let manifest = format!(
        "export default {{ name: '{name}', version: '1.0.0', description: 'Test package {name}', peerVersions: {{ ferrobase: '*'{peers} }}{server_field} }}\n"
    );
    std::fs::write(dir.join("manifest.ts"), manifest).unwrap();
    std::fs::write(dir.join("schema.ts"), schema).unwrap();
    std::fs::write(dir.join("migrations/0001_init.sql"), migration).unwrap();
    if let Some(code) = server {
        std::fs::create_dir_all(dir.join("server")).unwrap();
        std::fs::write(dir.join("server/index.ts"), code).unwrap();
    }
}

/// The app: the example, `crm` (a peer of `fbtest`) and `other` (no peer).
fn app() -> tempfile::TempDir {
    let app = example_copy();
    write_package(app.path(), "crm", ", fbtest: '*'", CRM_SCHEMA, CRM_MIGRATION, Some(CRM_SERVER));
    write_package(app.path(), "other", "", OTHER_SCHEMA, OTHER_MIGRATION, None);
    app
}

/// A running server, its stderr lines (through a channel) and its data directory.
struct Running {
    server: Server,
    lines: Receiver<String>,
    data: tempfile::TempDir,
    app: tempfile::TempDir,
}

impl Running {
    /// Waits for the next stderr line that holds `needle`; the lines before it are dropped.
    fn wait_for(&self, needle: &str) -> String {
        loop {
            let line = self.lines.recv_timeout(HANG_GUARD).unwrap_or_else(|_| panic!("no stderr line with {needle}"));
            if line.contains(needle) {
                return line;
            }
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.server.url)
    }
}

/// Starts `ferrobase-test serve` of the app with the token of `fbtest` (so it is active), and makes alice and bob.
fn start() -> Running {
    let running = launch(app(), ferrobase_testlog::private_tempdir());
    for name in ["alice", "bob"] {
        let email = format!("{name}@example.test");
        let created = auth_json(
            running.data.path(),
            &["create-user", "--id", &test_id(name), "--email", &email, "--role", "member", "--password-stdin"],
            "a long password of a test user\n",
        );
        assert_eq!(created["ok"], true, "{created}");
    }
    running
}

/// Starts `ferrobase-test serve` of `app` on `data` with the token of `fbtest`, and waits for its ready line. A start that
/// fails panics with its stderr.
fn launch(app: tempfile::TempDir, data: tempfile::TempDir) -> Running {
    let mut command = ferrobase_test(&[
        "serve",
        "--app",
        app.path().to_str().unwrap(),
        "--data",
        data.path().to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
    ]);
    command.env("RUST_LOG", "info").env("FERROBASE_PKG_FBTEST_TOKEN", "t1");
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (send, lines) = channel();
    ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| {
        // The start failed: its stderr says why. The stream ends with the process.
        let log: Vec<String> = std::iter::from_fn(|| lines.recv_timeout(HANG_GUARD).ok()).collect();
        panic!("no ready line: {line:?}\n{}", log.join("\n"))
    });
    assert_eq!(ready["event"], "ready", "{ready}");
    let server = Server { child, url: ready["url"].as_str().unwrap().to_string() };
    Running { server, lines, data, app }
}

fn answer(result: Result<ureq::Response, ureq::Error>) -> (u16, Value) {
    let response = match result {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{error}"),
    };
    let status = response.status();
    let text = response.into_string().unwrap();
    (status, serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON ({status}): {text}")))
}

/// The user of a body: `null` is the system.
fn who(user: Option<&str>) -> Value {
    user.map_or(Value::Null, |name| json!(test_id(name)))
}

/// `POST /api/fbtest/data/write` as `user` (`None`: the system), with `version` when given.
fn write(running: &Running, user: Option<&str>, op: Value, version: Option<i64>) -> (u16, Value) {
    let mut body = json!({ "user": who(user), "role": "member", "op": op });
    if let Some(version) = version {
        body["version"] = json!(version);
    }
    post(running, "/api/fbtest/data/write", &body)
}

fn post(running: &Running, path: &str, body: &Value) -> (u16, Value) {
    answer(ureq::post(&running.url(path)).set("Content-Type", "application/json").send_string(&body.to_string()))
}

fn insert(running: &Running, user: Option<&str>, collection: &str, row: Value) -> (u16, Value) {
    write(running, user, json!({ "type": "insert", "collection": collection, "row": row }), None)
}

/// `GET /api/fbtest/data/get` as `user` (`None`: the system).
fn get(running: &Running, user: Option<&str>, collection: &str, id: &str) -> (u16, Value) {
    let mut request = ureq::get(&running.url("/api/fbtest/data/get")).query("collection", collection).query("id", id);
    if let Some(name) = user {
        request = request.query("user", &test_id(name)).query("role", "member");
    }
    answer(request.call())
}

/// `POST /api/fbtest/data/can` as `user`; the answer `allowed`.
fn can(running: &Running, user: &str, check: &str, collection: &str, id: &str, row: Value) -> (u16, Value) {
    let body = json!({ "user": test_id(user), "role": "member", "check": check, "collection": collection, "id": id, "row": row });
    post(running, "/api/fbtest/data/can", &body)
}

fn deal(owner: &str, id: &str, title: &str) -> Value {
    json!({ "id": test_id(id), "owner": test_id(owner), "title": title })
}

/// The `_meta.seq` of the database of `data`, read from the file (a static statement).
fn seq(data: &Path) -> i64 {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |row| row.get(0)).unwrap()
}

/// K1: a system write of a deal of bob passes with no rule (bob is not the caller), runs the `before` hook (upper case)
/// and the `after` hook, whose row a later read sees.
#[test]
fn system_writes_with_hooks_and_no_rules() {
    let running = start();
    let (status, body) = insert(&running, None, "crm/deals", deal("bob", "k1-deal", "b"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["rows"][0]["title"], "B", "{body}");
    let id = test_id("k1-deal");
    running.wait_for(&format!("crm_after_done {id}"));
    let (status, body) = get(&running, None, "crm/log", &id);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["row"]["deal"], json!(id), "{body}");
}

/// K2 (fact B5): a write as alice runs the guard, the rules and the hooks of `crm`; a read as bob does not see her deal.
#[test]
fn as_user_runs_guards_rules_and_hooks() {
    let running = start();
    let (status, body) = insert(&running, Some("alice"), "crm/deals", deal("alice", "k2-a", "a"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["rows"][0]["title"], "A", "{body}");
    let id = test_id("k2-a");
    running.wait_for(&format!("crm_after_done {id}"));
    assert_eq!(get(&running, None, "crm/log", &id).1["row"]["deal"], json!(id), "the after hook's row is seen");

    let (status, body) = insert(&running, Some("alice"), "crm/deals", deal("alice", "k2-no", "no"));
    assert!((400..500).contains(&status), "{status} {body}");
    assert_eq!((body["error"]["kind"].as_str(), body["error"]["code"].as_str()), (Some("hook"), Some("crm_no")), "{body}");
    assert_eq!(get(&running, None, "crm/deals", &test_id("k2-no")).1["row"], Value::Null, "the guard wrote no row");

    let (status, body) = insert(&running, Some("alice"), "crm/deals", deal("bob", "k2-bob", "x"));
    assert!((400..500).contains(&status), "{status} {body}");
    assert_eq!(body["error"]["kind"], "rule", "{body}");
    assert_eq!(get(&running, None, "crm/deals", &test_id("k2-bob")).1["row"], Value::Null, "the rule wrote no row");

    let (status, body) = get(&running, Some("bob"), "crm/deals", &id);
    assert_eq!((status, &body["row"]), (200, &Value::Null), "{body}");
    // The twin: alice reads her own deal.
    assert_eq!(get(&running, Some("alice"), "crm/deals", &id).1["row"]["title"], "A");
}

/// K3: an update with the version that alice read is `stale` after another write changed the row; the twin with the
/// current version passes.
#[test]
fn a_stale_version_is_refused() {
    let running = start();
    let id = test_id("k3-deal");
    assert_eq!(insert(&running, Some("alice"), "crm/deals", deal("alice", "k3-deal", "a")).0, 200);
    let read = get(&running, Some("alice"), "crm/deals", &id).1;
    let old = read["row"]["_version"].as_i64().unwrap_or_else(|| panic!("a version: {read}"));
    let update = |title: &str| json!({ "type": "update", "collection": "crm/deals", "id": id, "set": { "title": title } });

    // A web write: another writer (here the system) changes the row.
    let (status, body) = write(&running, None, update("web"), None);
    assert_eq!(status, 200, "{body}");

    let (status, body) = write(&running, Some("alice"), update("mine"), Some(old));
    assert!((400..500).contains(&status), "{status} {body}");
    assert_eq!((body["error"]["kind"].as_str(), body["error"]["code"].as_str()), (Some("stale"), Some("stale")), "{body}");
    assert_eq!(get(&running, None, "crm/deals", &id).1["row"]["title"], "web", "the stale write changed nothing");

    let current = get(&running, Some("alice"), "crm/deals", &id).1["row"]["_version"].as_i64().unwrap();
    assert_ne!(current, old);
    let (status, body) = write(&running, Some("alice"), update("mine"), Some(current));
    assert_eq!(status, 200, "{body}");
    assert_eq!(get(&running, None, "crm/deals", &id).1["row"]["title"], "mine");
}

/// K4: the four checks answer for alice (the owner) and bob, and write nothing.
#[test]
fn can_checks_answer_without_writes() {
    let running = start();
    let id = test_id("k4-deal");
    let before_write = seq(running.data.path());
    assert_eq!(insert(&running, Some("alice"), "crm/deals", deal("alice", "k4-deal", "a")).0, 200);
    running.wait_for(&format!("crm_after_done {id}"));
    let before = seq(running.data.path());
    assert!(before > before_write, "a write moves the seq that this test reads");

    let cases = [
        ("alice", "read", json!(null), true),
        ("alice", "create", deal("alice", "k4-new", "n"), true),
        ("alice", "update", json!({ "title": "t" }), true),
        ("alice", "delete", json!(null), true),
        ("bob", "read", json!(null), false),
        ("bob", "create", deal("alice", "k4-new", "n"), false),
        ("bob", "create", deal("bob", "k4-new", "n"), true),
        ("bob", "update", json!({ "title": "t" }), false),
        ("bob", "delete", json!(null), false),
    ];
    for (user, check, row, expected) in cases {
        let (status, body) = can(&running, user, check, "crm/deals", &id, row);
        assert_eq!((status, &body["allowed"]), (200, &json!(expected)), "{user} {check}: {body}");
    }
    assert_eq!(seq(running.data.path()), before, "a check writes nothing");
}

/// K5 (ruling 9 (b)): `fbtest` reaches `crm/deals`, which a label of `crm` (a package that names `fbtest` as a peer) names;
/// `other/stuff`, which the same package's label names but `other` owns, is `Address`.
#[test]
fn the_entry_collection_is_reachable_and_others_are_not() {
    let running = start();
    assert_eq!(insert(&running, Some("alice"), "crm/deals", deal("alice", "k5-deal", "a")).0, 200);
    let (status, body) = get(&running, None, "crm/deals", &test_id("k5-deal"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["row"]["title"], "A", "{body}");

    let (status, body) = get(&running, None, "other/stuff", &test_id("k5-stuff"));
    assert!((400..500).contains(&status), "{status} {body}");
    assert_eq!((body["error"]["kind"].as_str(), body["error"]["code"].as_str()), (Some("address"), Some("collection_not_addressable")));
    let (status, body) = insert(&running, None, "other/stuff", json!({ "id": test_id("k5-stuff"), "title": "s" }));
    assert_eq!((status, body["error"]["kind"].as_str()), (403, Some("address")), "{body}");
}

/// Sets `ferrobase.packages` of the `package.json` of `app` to `names`.
fn name_packages(app: &Path, names: &[&str]) {
    let file = app.join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(names);
    std::fs::write(file, package.to_string()).unwrap();
}

/// The row that `fbstartprobe` writes at its start (`ferrobase_pkg_fbtest::START_ROW`).
const START_ROW: &str = "01KSTARTPR0BE0000000000000";

/// K6 (fix round 1): a Rust package writes through `system()` in its `start`, on a start that changed the set of packages
/// (a `base_set` operation). The write passes, so the server starts and the row is stored.
#[test]
fn a_package_writes_in_its_start_after_a_set_change() {
    let app = example_copy();
    name_packages(app.path(), &["fbtest"]);
    let first = launch(app, ferrobase_testlog::private_tempdir());
    let Running { server, data, app, .. } = first;
    drop(server);

    name_packages(app.path(), &["fbtest", "fbstartprobe"]);
    let running = launch(app, data);
    running.wait_for("base_set_done");
    running.wait_for(&format!("fbstartprobe_wrote {START_ROW}"));
    let (status, body) = get(&running, None, "fbtest/items", START_ROW);
    assert_eq!((status, &body["row"]["title"]), (200, &json!("start")), "{body}");
}

/// The `writeResult` of a sync write of `ops` by the user `name` (the record API of the web app).
fn sync_write(running: &Running, name: &str, ops: Value) -> Value {
    let answer = auth_json(running.data.path(), &["token", "--user", &test_id(name)], "");
    assert_eq!(answer["ok"], true, "no token for {name}");
    let token = answer["result"]["accessToken"].as_str().unwrap_or_default().to_string();
    let port = running.server.port();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let (mut client, ready) = ferrobase_sync::test_support::Client::connect_with_token(port, &token).await;
        assert_eq!(ready["t"], "ready", "the sync socket of {name} did not get ready: {ready}");
        tokio::time::timeout(HANG_GUARD, client.write("write", ops)).await.expect("no writeResult of the write")
    })
}

/// The reason of the refusal of a sync write (`null` for a write that passed).
fn sync_reason(answer: &Value) -> &Value {
    &answer["error"]["reason"]
}

/// K8 (plan dav-4, Task 3c, condition 3): the JS guard of `crm` and the Rust guard of `fbtest` both run on `crm/deals`
/// (which a `fbtest.labels` value of `crm` maps to `fbtest`), on a write of the user handle of a Rust package and on a
/// sync write: the refusal of each is seen, and the twin passes both. No refused row is stored. The guard of `fbtest`
/// does not run on `other/stuff`, which `fbtest` may not address, nor on the core `users`, and no guard runs for a
/// system write. The JS guards of a batch run before its Rust guards.
#[test]
fn a_js_guard_and_a_rust_guard_both_run() {
    use ferrobase_pkg_fbtest::{GUARD_REASON, GUARD_TITLE};
    let running = start();
    let refused_by = |status: u16, body: &Value| {
        assert!((400..500).contains(&status), "{status} {body}");
        assert_eq!(body["error"]["kind"], "hook", "{body}");
        body["error"]["code"].as_str().unwrap_or_default().to_string()
    };
    let (status, body) = insert(&running, Some("alice"), "crm/deals", deal("alice", "k8-js", "no"));
    assert_eq!(refused_by(status, &body), "crm_no");
    let (status, body) = insert(&running, Some("alice"), "crm/deals", deal("alice", "k8-rust", GUARD_TITLE));
    assert_eq!(refused_by(status, &body), GUARD_REASON);
    let (status, body) = insert(&running, Some("alice"), "crm/deals", deal("alice", "k8-ok", "ok"));
    assert_eq!(status, 200, "the twin: {body}");

    let sync_insert = |key: &str, title: &str| {
        sync_write(&running, "alice", json!([{ "op": "insert", "collection": "crm/deals", "row": deal("alice", key, title) }]))
    };
    assert_eq!(sync_reason(&sync_insert("k8-sjs", "no")), "crm_no");
    assert_eq!(sync_reason(&sync_insert("k8-srust", GUARD_TITLE)), GUARD_REASON);
    let twin = sync_insert("k8-sok", "ok");
    assert!(twin["error"].is_null(), "the sync twin: {twin}");
    let update = json!([{ "op": "update", "collection": "crm/deals", "id": test_id("k8-sok"), "set": { "title": GUARD_TITLE } }]);
    assert_eq!(sync_reason(&sync_write(&running, "alice", update)), GUARD_REASON, "an update runs the guard too");
    for key in ["k8-js", "k8-rust", "k8-sjs", "k8-srust"] {
        assert_eq!(get(&running, None, "crm/deals", &test_id(key)).1["row"], Value::Null, "{key}: a refused write stored no row");
    }
    assert_eq!(get(&running, None, "crm/deals", &test_id("k8-sok")).1["row"]["title"], "OK", "the refused update changed nothing");

    let stuff = json!([{ "op": "insert", "collection": "other/stuff", "row": { "id": test_id("k8-stuff"), "title": GUARD_TITLE } }]);
    let stuff = sync_write(&running, "alice", stuff);
    assert!(stuff["error"].is_null(), "fbtest may not address other/stuff, so its guard does not run: {stuff}");
    let (status, body) = insert(&running, None, "crm/deals", deal("bob", "k8-system", GUARD_TITLE));
    assert_eq!(status, 200, "no guard runs for a system write: {body}");

    // Fix round 1, item 7: the JS guards of a batch run before the Rust guards. The first op is refused only by the
    // Rust guard and the second only by the JS guard: the answer is the JS refusal.
    let both = json!([
        { "op": "insert", "collection": "crm/deals", "row": deal("alice", "k8-both-rust", GUARD_TITLE) },
        { "op": "insert", "collection": "crm/deals", "row": deal("alice", "k8-both-js", "no") },
    ]);
    assert_eq!(sync_reason(&sync_write(&running, "alice", both)), "crm_no", "the JS guards run first");

    // Fix round 1, item 3: a guard never covers a core collection. The guard of `fbtest` refuses the name `fbtest-no`
    // on each collection that it covers, and the core collection `users` has a `name`: Alice sets it on her own row.
    // The guards run before the rules (a refusal of a guard comes first), so the answer is the update rule of `users`,
    // not the guard.
    let name = json!([{ "op": "update", "collection": "users", "id": test_id("alice"), "set": { "name": GUARD_TITLE } }]);
    let name = sync_write(&running, "alice", name);
    assert_eq!(name["error"]["code"], "rule_denied", "no guard of a Rust package runs on a core collection: {name}");
}

/// K7 (fix round 1): an empty user id is a bad request in each route; it never reaches `as_user`. The twin: the id of a
/// user passes.
#[test]
fn an_empty_user_id_is_refused() {
    let running = start();
    let id = test_id("k7-deal");
    let (status, body) =
        write(&running, Some("alice"), json!({ "type": "insert", "collection": "crm/deals", "row": deal("alice", "k7-deal", "a") }), None);
    assert_eq!(status, 200, "{body}");

    let row = deal("alice", "k7-other", "b");
    let (status, body) =
        post(&running, "/api/fbtest/data/write", &json!({ "user": "", "op": { "type": "insert", "collection": "crm/deals", "row": row } }));
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("fbtest_empty_user")), "{body}");
    assert_eq!(get(&running, None, "crm/deals", &test_id("k7-other")).1["row"], Value::Null, "no row is written");

    let (status, body) =
        post(&running, "/api/fbtest/data/can", &json!({ "user": "", "check": "read", "collection": "crm/deals", "id": id }));
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("fbtest_empty_user")), "{body}");

    let query = ureq::get(&running.url("/api/fbtest/data/get")).query("collection", "crm/deals").query("id", &id).query("user", "");
    let (status, body) = answer(query.call());
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("fbtest_empty_user")), "{body}");

    // The twin: alice's id reads her deal.
    assert_eq!(get(&running, Some("alice"), "crm/deals", &id).1["row"]["title"], "A");
}
