//! `ferrobase data new-id --data <dir>`: a new random database id, so that no client resumes (spec section 8).
use crate::common;

use std::path::Path;

use common::{connect_as, example_copy, exit_output, ferrobase, start_app};
use serde_json::{Value, json};

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The id as the database holds it: the 8 bytes of `_meta('database_id')`, as 16 hex characters.
fn stored_id(data: &Path) -> String {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let id: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |row| row.get(0)).unwrap();
    format!("{:016x}", u64::from_le_bytes(id.to_le_bytes()))
}

/// Connects as `alice`, resuming `resume`, and returns the `session` and `resumed` of `ready`.
async fn session_of(port: u16, data: &Path, resume: Option<&str>) -> (String, bool) {
    let (_client, ready) = connect_as(port, data, "alice", resume).await;
    (ready["session"].as_str().unwrap().to_string(), ready["resumed"].as_bool().unwrap())
}

#[tokio::test]
async fn after_new_id_no_client_resumes_and_the_old_id_is_printed() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    let (before, resumed) = {
        let server = start_app(app.path(), data.path());
        let first = session_of(server.port(), data.path(), None).await;
        assert!(!first.1);
        // While the server runs, the command is refused and changes nothing.
        let refused = exit_output(&mut ferrobase(&["data", "new-id", "--data", text(data.path())]));
        assert_eq!(refused.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains("another ferrobase server") && stderr.contains(text(data.path())), "{stderr}");
        first
    };
    assert!(!resumed);
    let old = stored_id(data.path());
    // Control: a restart with the same id lets the client resume.
    {
        let server = start_app(app.path(), data.path());
        assert_eq!(session_of(server.port(), data.path(), Some(&before)).await, (before.clone(), true));
    }
    let output = ferrobase(&["data", "new-id", "--data", text(data.path())]).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let new = stored_id(data.path());
    assert_ne!(old, new);
    assert_eq!(String::from_utf8(output.stdout).unwrap(), format!("old id {old}\nnew id {new}\n"));
    let server = start_app(app.path(), data.path());
    let (after, resumed) = session_of(server.port(), data.path(), Some(&before)).await;
    assert!(!resumed, "a session of the old id must not resume");
    assert_ne!(after, before);
}

/// The connection of `data new-id` has `recursive_triggers` on (spec section 6.2): a trigger that the test adds on
/// `_meta` records the value of the pragma when the command writes the new id.
#[test]
fn the_connection_of_new_id_has_recursive_triggers_on() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let file = data.path().join("db/data.sqlite");
    ferrobase_data::connection::open(&file)
        .unwrap()
        .execute_batch(
            "CREATE TABLE probe (value INTEGER);
            CREATE TRIGGER probe_new_id AFTER UPDATE ON _meta BEGIN
                INSERT INTO probe SELECT recursive_triggers FROM pragma_recursive_triggers;
            END;",
        )
        .unwrap();
    let output = ferrobase(&["data", "new-id", "--data", text(data.path())]).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let conn = ferrobase_data::connection::open(&file).unwrap();
    let values: Vec<i64> =
        conn.prepare("SELECT value FROM probe").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(values, [1], "one write of the id, with recursive triggers on");
}

#[test]
fn json_prints_one_document_and_a_missing_database_is_an_error_that_makes_nothing() {
    let empty = ferrobase_testlog::private_tempdir();
    let missing = ferrobase(&["data", "new-id", "--data", text(empty.path()), "--json"]).output().unwrap();
    assert_eq!(missing.status.code(), Some(1));
    let document: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(document["status"], "error");
    assert!(document["message"].as_str().unwrap().contains("db/data.sqlite"), "{document}");
    assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0, "the command makes nothing");

    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let old = stored_id(data.path());
    let changed = ferrobase(&["data", "new-id", "--data", text(data.path()), "--json"]).output().unwrap();
    assert_eq!(changed.status.code(), Some(0), "{}", String::from_utf8_lossy(&changed.stderr));
    let document: Value = serde_json::from_slice(&changed.stdout).unwrap();
    assert_eq!(document, json!({"status": "changed", "old": old, "new": stored_id(data.path())}));
    assert_ne!(document["old"], document["new"]);
}
