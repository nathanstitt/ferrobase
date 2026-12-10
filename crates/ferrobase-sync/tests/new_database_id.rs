//! A keyed write that a client sends again after the server got a new database id (a data directory restored
//! by hand, then `ferrobase data new-id`) is applied one time (sync 2c spec, section 12): the write keys are
//! stored with the rows, so a key that the restored file holds gives its stored answer, and a key that the
//! restored file lost runs one time.
use std::path::PathBuf;

use ferrobase_data::{Hooks, HooksFactory, NoHooks, User, replace_database_id};
use ferrobase_sync::test_support::{Client, TEST_SCHEMA_VERSION, TestServer, start, test_id};
use serde_json::{Value as Json, json};

const SCHEMA: &str = r#"{
    "formatVersion": 4,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": {
                "read": {},
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": { "owner": { "_eq": { "_user": "id" } } },
                "delete": { "owner": { "_eq": { "_user": "id" } } }
            }
        }
    }
}"#;

const KEY: &str = "0123456789abcdef0123456789abcdef";

async fn serve() -> TestServer {
    let hooks: HooksFactory = Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>);
    start(SCHEMA, hooks).await
}

fn insert() -> Json {
    json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "a", "owner": test_id("alice")}}])
}

fn rows(server: &TestServer) -> usize {
    let user = User { id: test_id("alice").into(), role: "member".into() };
    server.rows_of(&user, "notes/notes", &Json::Null).unwrap().len()
}

/// Stops the server (after a restore of `restore`, when given), gives the database a new id as
/// `ferrobase data new-id` does, and starts the server again. Every client must have gone.
async fn new_id(server: TestServer, restore: Option<PathBuf>) -> TestServer {
    let server = server.restart(TEST_SCHEMA_VERSION, restore).await;
    let before = server.database.database_id().unwrap();
    server.database.with_writer(|conn| replace_database_id(conn).map(|_| ())).unwrap().unwrap();
    let server = server.restart(TEST_SCHEMA_VERSION, None).await;
    assert_ne!(server.database.database_id().unwrap(), before);
    server
}

#[tokio::test]
async fn a_resend_after_a_new_database_id_gets_the_stored_answer_when_the_commit_is_kept() {
    let server = serve().await;
    let (mut alice, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    let session = ready["session"].as_str().unwrap().to_string();
    let first = alice.write_keyed("w1", KEY, insert()).await;
    assert_eq!(first["ok"], true, "{first}");
    let seq = first["seq"].as_u64().unwrap();
    drop(alice);
    let server = new_id(server, None).await;
    let (mut again, ready) = Client::connect_resuming(server.port, &test_id("alice"), Some(&session)).await;
    assert_eq!(ready["resumed"], false, "a new database id ends the session: {ready}");
    let resent = again.write_keyed("w2", KEY, insert()).await;
    assert_eq!((resent["ok"].as_bool(), resent["seq"].as_u64()), (Some(true), Some(seq)), "{resent}");
    assert_eq!(rows(&server), 1);
}

#[tokio::test]
async fn a_resend_after_a_new_database_id_runs_one_time_when_the_commit_is_lost() {
    let server = serve().await;
    let backup = server.backup();
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    let first = alice.write_keyed("w1", KEY, insert()).await;
    assert_eq!(first["ok"], true, "{first}");
    drop(alice);
    let server = new_id(server, Some(backup)).await;
    // Positive control: the restore lost the commit (and its key).
    assert_eq!(rows(&server), 0);
    let mut again = Client::connect(server.port, &test_id("alice")).await;
    let resent = again.write_keyed("w2", KEY, insert()).await;
    assert_eq!(resent["ok"], true, "{resent}");
    // The same frame a third time.
    let third = again.write_keyed("w2", KEY, insert()).await;
    assert_eq!((third["ok"].as_bool(), third["seq"].as_u64()), (Some(true), resent["seq"].as_u64()), "{third}");
    assert_eq!(rows(&server), 1);
}
