//! The boards fixture (docs/specs/2026-12-06-js-runtime-3-design.md, section 16.3; plan 2, Task 9): eight cases of real
//! server code, each a hook of `crates/ferrobase-js/tests/fixtures/boards/packages/notes/server/index.ts`, each with a test that goes
//! through the sync server with real client frames. The fixture is built in process (plan 1, D9).
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. The pool's limits are held; the jobs have a
//! `TestClock`. A test waits on the answer of its write, on a frame, or on `Jobs::idle()`; `HANG_GUARD` is a failure
//! path only.
#[path = "common/server_code.rs"]
#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod server_code;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ferrobase_data::{Authority, CollectionName, Value};
use ferrobase_js::{JobSettings, PoolSettings, RegistrationKind};
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use serde_json::json;
use server_code::{Built, fixture_copy_of, start_built_at};

/// The fixture app (spec 16.3 names this path).
fn boards_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-js/tests/fixtures/boards")
}

fn settings() -> PoolSettings {
    PoolSettings { write_runtimes: 4, server_sessions: 2, shared_threads: 1, ..PoolSettings::default() }
}

/// The fixture's server with the project `p1`, whose members are alice, bob and carol; carol has the role `owner` of
/// the users table (the readers of a card's secret), and is the project's owner.
async fn start() -> Built {
    let built = start_built_at(&boards_dir(), settings(), JobSettings::for_pool(&settings())).await;
    built.server.add_user_with_role(&test_id("carol"), "owner");
    built.server.add_users(&[test_id("dave")]);
    let member = |id: &str, user: &str, role: &str| {
        json!({ "op": "insert", "collection": "notes/members", "row": {
            "id": test_id(id), "project": test_id("p1"), "user": test_id(user), "role": role
        } })
    };
    // The setup is not a case: it is written with full authority.
    built
        .server
        .write_full(json!([
            { "op": "insert", "collection": "notes/projects", "row": { "id": test_id("p1"), "name": "Board" } },
            member("m-alice", "alice", "member"),
            member("m-bob", "bob", "member"),
            member("m-carol", "carol", "owner"),
            member("m-dave", "dave", "member"),
        ]))
        .unwrap();
    built
}

async fn connect(built: &Built, user: &str) -> Client {
    Client::connect(built.server.port, &test_id(user)).await
}

/// The answer of a write of `client`, with the hang guard.
async fn write(client: &mut Client, id: &str, ops: serde_json::Value) -> serde_json::Value {
    tokio::time::timeout(HANG_GUARD, client.write(id, ops)).await.unwrap_or_else(|_| panic!("no write result for {id}"))
}

fn insert(collection: &str, row: serde_json::Value) -> serde_json::Value {
    json!([{ "op": "insert", "collection": collection, "row": row }])
}

fn update(collection: &str, id: &str, set: serde_json::Value) -> serde_json::Value {
    json!([{ "op": "update", "collection": collection, "id": test_id(id), "set": set }])
}

fn delete(collection: &str, id: &str) -> serde_json::Value {
    json!([{ "op": "delete", "collection": collection, "id": test_id(id) }])
}

fn card(id: &str, title: &str) -> serde_json::Value {
    insert("notes/cards", json!({ "id": test_id(id), "project": test_id("p1"), "title": title }))
}

/// The stored rows of `collection`, by id (full authority).
fn stored(built: &Built, collection: &str) -> BTreeMap<String, BTreeMap<String, Value>> {
    let collection = CollectionName::parse(collection).unwrap();
    built
        .server
        .database
        .find_records(&Authority::Full, &collection, None, &[], None)
        .unwrap()
        .into_iter()
        .map(|row| {
            let id = match row.get("id") {
                Some(Value::Text(id)) => id.clone(),
                other => panic!("a row with the id {other:?}"),
            };
            (id, row.into_iter().collect())
        })
        .collect()
}

fn text_of(row: &BTreeMap<String, Value>, field: &str) -> String {
    match row.get(field) {
        Some(Value::Text(text)) => text.clone(),
        other => panic!("{field} is {other:?}"),
    }
}

fn int_of(row: &BTreeMap<String, Value>, field: &str) -> i64 {
    match row.get(field) {
        Some(Value::Int(value)) => *value,
        other => panic!("{field} is {other:?}"),
    }
}

/// Subscribes `client` to `collection` with no filter and gives the rows of its snapshot.
async fn snapshot(client: &mut Client, sub: &str, collection: &str) -> Vec<serde_json::Value> {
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

fn is_uuid(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    parts.iter().map(|part| part.len()).collect::<Vec<_>>() == [8, 4, 4, 4, 12]
        && parts.iter().all(|part| part.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Case 1: a `before` hook fills the secret of a new card; a secret that the client sent is replaced; a member who is
/// not an owner does not get the field, an owner does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn case_1_fill_a_secret_on_create() {
    let built = start().await;
    let mut alice = connect(&built, "alice").await;
    let sent = insert("notes/cards", json!({ "id": test_id("c1"), "project": test_id("p1"), "title": "One", "secret": "mine" }));
    let answer = write(&mut alice, "w1", sent).await;
    assert!(answer["error"].is_null(), "{answer}");
    let secret = text_of(&stored(&built, "notes/cards")[&test_id("c1")], "secret");
    assert!(is_uuid(&secret), "the stored secret is not a UUID: {secret}");
    let mut bob = connect(&built, "bob").await;
    let seen_by_bob = snapshot(&mut bob, "s1", "notes/cards").await;
    assert_eq!(seen_by_bob.len(), 1, "{seen_by_bob:?}");
    assert!(seen_by_bob[0].get("secret").is_none(), "a member who is not an owner got the secret: {seen_by_bob:?}");
    let mut carol = connect(&built, "carol").await;
    let seen_by_carol = snapshot(&mut carol, "s1", "notes/cards").await;
    assert_eq!(seen_by_carol[0]["secret"], json!(secret), "{seen_by_carol:?}");
}

/// Case 2: the slug of a card follows its title, after the create and after an update of the title.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn case_2_compute_a_field_from_another() {
    let built = start().await;
    let mut alice = connect(&built, "alice").await;
    assert!(write(&mut alice, "w1", card("c1", "Hello World")).await["error"].is_null());
    assert_eq!(text_of(&stored(&built, "notes/cards")[&test_id("c1")], "slug"), "hello-world");
    let renamed = write(&mut alice, "w2", update("notes/cards", "c1", json!({ "title": "Next  Big Thing!" }))).await;
    assert!(renamed["error"].is_null(), "{renamed}");
    assert_eq!(text_of(&stored(&built, "notes/cards")[&test_id("c1")], "slug"), "next-big-thing");
}

/// Case 3: the delete of the only owner of a project is rejected with `last_owner`, and so is an update that takes its
/// role away; with a second owner the delete passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn case_3_refuse_to_remove_the_last_owner() {
    let built = start().await;
    let mut carol = connect(&built, "carol").await;
    let refused = write(&mut carol, "w1", delete("notes/members", "m-carol")).await;
    assert_eq!(refused["error"]["code"], "rejected", "{refused}");
    assert_eq!(refused["error"]["reason"], "last_owner", "{refused}");
    let demoted = write(&mut carol, "w2", update("notes/members", "m-carol", json!({ "role": "member" }))).await;
    assert_eq!(demoted["error"]["reason"], "last_owner", "{demoted}");
    let promoted = write(&mut carol, "w3", update("notes/members", "m-alice", json!({ "role": "owner" }))).await;
    assert!(promoted["error"].is_null(), "{promoted}");
    let removed = write(&mut carol, "w4", delete("notes/members", "m-carol")).await;
    assert!(removed["error"].is_null(), "{removed}");
    assert!(!stored(&built, "notes/members").contains_key(&test_id("m-carol")));
}

/// Case 4: a folder moved under its own grandchild is rejected with `folder_cycle` and the field `parent` (a recursive
/// CTE over `parent`); a legal move passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn case_4_reject_a_folder_move_that_makes_a_cycle() {
    let built = start().await;
    let mut alice = connect(&built, "alice").await;
    let folder = |id: &str, parent: Option<&str>| {
        json!({ "op": "insert", "collection": "notes/folders", "row": {
            "id": test_id(id), "project": test_id("p1"), "parent": parent.map(test_id), "name": id
        } })
    };
    let made = write(&mut alice, "w1", json!([folder("a", None), folder("b", Some("a")), folder("c", Some("b")), folder("d", None)])).await;
    assert!(made["error"].is_null(), "{made}");
    let cycle = write(&mut alice, "w2", update("notes/folders", "a", json!({ "parent": test_id("c") }))).await;
    assert_eq!(cycle["error"]["code"], "rejected", "{cycle}");
    assert_eq!(cycle["error"]["reason"], "folder_cycle", "{cycle}");
    assert_eq!(cycle["error"]["field"], "parent", "{cycle}");
    let legal = write(&mut alice, "w3", update("notes/folders", "c", json!({ "parent": test_id("d") }))).await;
    assert!(legal["error"].is_null(), "{legal}");
    assert_eq!(text_of(&stored(&built, "notes/folders")[&test_id("c")], "parent"), test_id("d"));
}

/// Case 5: 20 cards from 4 clients at one time (4 tasks of 5 writes each, each write awaited): the numbers are 1 to 20
/// with no gap and no repeat, and the project's next number is 21.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_5_a_card_number_for_each_project() {
    let built = start().await;
    let port = built.server.port;
    let mut tasks = Vec::new();
    for user in ["alice", "bob", "carol", "dave"] {
        tasks.push(ferrobase_log::spawn(async move {
            let mut client = Client::connect(port, &test_id(user)).await;
            for n in 0..5 {
                let id = format!("{user}-{n}");
                let answer = write(&mut client, &id, card(&id, &format!("Card {id}"))).await;
                assert!(answer["error"].is_null(), "{answer}");
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let mut numbers: Vec<i64> = stored(&built, "notes/cards").values().map(|row| int_of(row, "number")).collect();
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=20).collect::<Vec<i64>>());
    assert_eq!(int_of(&stored(&built, "notes/projects")[&test_id("p1")], "next_card_number"), 21);
}

/// Case 6: the delete of a posted entry is rejected with `entry_posted`; an entry that is not posted is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn case_6_refuse_to_delete_a_posted_entry() {
    let built = start().await;
    let mut alice = connect(&built, "alice").await;
    let entry = |id: &str, posted: bool| json!({ "op": "insert", "collection": "notes/entries", "row": { "id": test_id(id), "project": test_id("p1"), "posted": posted } });
    assert!(write(&mut alice, "w1", json!([entry("posted", true), entry("draft", false)])).await["error"].is_null());
    let refused = write(&mut alice, "w2", delete("notes/entries", "posted")).await;
    assert_eq!(refused["error"]["code"], "rejected", "{refused}");
    assert_eq!(refused["error"]["reason"], "entry_posted", "{refused}");
    let deleted = write(&mut alice, "w3", delete("notes/entries", "draft")).await;
    assert!(deleted["error"].is_null(), "{deleted}");
    let entries = stored(&built, "notes/entries");
    assert!(entries.contains_key(&test_id("posted")) && !entries.contains_key(&test_id("draft")), "{entries:?}");
}

/// Case 7: a batch that inserts three lines gives the entry its new total in the same commit: the change frames of the
/// client's subscription, up to the `commit` of the write, hold the entry with the total.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn case_7_restate_an_entry_in_before_commit() {
    let built = start().await;
    let mut alice = connect(&built, "alice").await;
    let made = insert("notes/entries", json!({ "id": test_id("e1"), "project": test_id("p1") }));
    assert!(write(&mut alice, "w1", made).await["error"].is_null());
    let before = snapshot(&mut alice, "s1", "notes/entries").await;
    assert_eq!(before[0]["total"], json!(0), "{before:?}");
    let line = |id: &str, amount: i64| json!({ "op": "insert", "collection": "notes/lines", "row": { "id": test_id(id), "entry": test_id("e1"), "amount": amount } });
    let answer = write(&mut alice, "w2", json!([line("l1", 5), line("l2", 7), line("l3", 30)])).await;
    assert!(answer["error"].is_null(), "{answer}");
    let seq = answer["seq"].as_u64().unwrap();
    let frames = tokio::time::timeout(HANG_GUARD, async {
        let mut frames = Vec::new();
        loop {
            let message = alice.next().await;
            let done = message["t"] == "commit" && message["seq"].as_u64() == Some(seq);
            frames.push(message);
            if done {
                return frames;
            }
        }
    })
    .await
    .expect("no commit frame");
    let text = serde_json::to_string(&frames).unwrap();
    assert!(text.contains(&test_id("e1")) && text.contains("\"total\":42"), "the frames of the commit: {text}");
    assert_eq!(int_of(&stored(&built, "notes/entries")[&test_id("e1")], "total"), 42);
}

/// The rows of `_jobs`.
fn job_rows(built: &Built) -> i64 {
    built.server.database.read_for_tests(|conn| conn.query_row("SELECT count(*) FROM _jobs", [], |row| row.get(0))).unwrap()
}

/// Case 8: a `before` hook enqueues a job; after `Jobs::idle()` the job wrote one notice for the card. A create that a
/// later hook rejects (an empty title) leaves no job row: the enqueue is part of the rolled-back transaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn case_8_enqueue_a_job_in_a_before_hook() {
    let built = start().await;
    let mut alice = connect(&built, "alice").await;
    let rejected = write(&mut alice, "w1", card("blank", "  ")).await;
    assert_eq!(rejected["error"]["reason"], "title_required", "{rejected}");
    assert_eq!(job_rows(&built), 0, "a rejected create left a job row");
    assert!(write(&mut alice, "w2", card("c1", "One")).await["error"].is_null());
    tokio::time::timeout(HANG_GUARD, built.jobs.idle()).await.expect("the jobs did not become idle");
    let notices: Vec<String> = stored(&built, "notes/notices").values().map(|row| text_of(row, "card")).collect();
    assert_eq!(notices, [test_id("c1")]);
    assert_eq!(job_rows(&built), 0, "the done job left its row");
}

/// Each case has its hook: the registrations of each collection of the table, so that a test cannot pass with a hook
/// that is not registered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_case_has_its_hook() {
    let built = start().await;
    let registrations = built.pool.registrations();
    let mut counts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for registration in &registrations.all {
        let (key, what) = match (&registration.collection, &registration.job) {
            (Some(collection), _) => (collection.to_string(), format!("{:?} {:?}", registration.kind, registration.operation)),
            (None, Some(job)) => ("job".to_string(), job.clone()),
            (None, None) => panic!("a registration with no collection and no job: {registration:?}"),
        };
        counts.entry(key).or_default().push(what);
    }
    let expected: BTreeMap<String, Vec<String>> = [
        (
            "notes/cards",
            vec![
                "Before Some(Create)", // case 1: the secret
                "Before Some(Create)", // case 5: the number
                "Before Some(Create)", // case 8: the job
                "Before Some(Create)", // case 2: the slug (and the title)
                "Before Some(Update)", // case 2: the slug
            ],
        ),
        ("notes/members", vec!["Before Some(Delete)", "Before Some(Update)"]), // case 3
        ("notes/folders", vec!["Before Some(Update)"]),                        // case 4
        ("notes/entries", vec!["Before Some(Delete)"]),                        // case 6
        ("notes/lines", vec!["BeforeCommit None"]),                            // case 7
        ("job", vec!["card-notice"]),                                          // case 8
    ]
    .into_iter()
    .map(|(key, values)| (key.to_string(), values.into_iter().map(str::to_string).collect()))
    .collect();
    assert_eq!(counts, expected);
    assert!(registrations.all.iter().all(|registration| registration.kind != RegistrationKind::After), "no after hook");
}

/// `tsc --noEmit` on the fixture passes: its server code fits the declarations and its generated files, which
/// `ferrobase types` wrote and which are committed. The example's `tsc` runs on a copy with the example's
/// `node_modules` (see `types_command.rs` for why not through pnpm).
#[test]
fn the_fixture_passes_tsc() {
    let app = fixture_copy_of(&boards_dir());
    let binary = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules/.bin/tsc");
    assert!(binary.is_file(), "example/node_modules has no tsc: run `pnpm install` in example/ (this test does not skip)");
    let output = std::process::Command::new(binary).args(["--noEmit", "--pretty", "false"]).current_dir(app.path()).output().unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
