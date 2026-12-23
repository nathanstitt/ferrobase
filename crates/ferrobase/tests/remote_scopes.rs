//! Spec test 4 (plan remote-cli-1, Task 14, W1, W10, W11; ruling 30): a write needs the scope `write`; the answer of a
//! write has records only with the scope `read`; a dry run needs both.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::remote_support::{RemoteApp, document, env_remote, guard_lines_until, run, signed_in_home, write_request};

/// The `--data` of an item of the user `name` with `title`.
fn item(name: &str, title: &str) -> String {
    json!({"title": title, "owner": RemoteApp::user_id(name)}).to_string()
}

/// The ids of the records of a `record list --json` document.
fn ids_of(doc: &Value) -> BTreeSet<String> {
    let records = doc["records"].as_array().unwrap_or_else(|| panic!("the document has no records: {doc}"));
    records.iter().map(|record| record["id"].as_str().expect("each record has an id").to_owned()).collect()
}

/// W1: a `--read-only` login's `record create` is exit 5 `insufficient_scope`, and `record list` shows no row. Twin: a
/// read+write login creates the row, and `record list` shows it.
#[test]
fn a_read_only_login_cannot_create() {
    let app = RemoteApp::start();
    let reader = signed_in_home(&app, "ann", &["--read-only"]);
    let refused = run(&mut app.remote(reader.path(), &["record", "create", "rmt/items", "--data", &item("ann", "w1"), "--json"]));
    assert_eq!(refused.status.code(), Some(5), "create with read: {}", String::from_utf8_lossy(&refused.stderr));
    assert_eq!(document(&refused)["error"]["code"], "insufficient_scope", "{}", document(&refused));
    let list = run(&mut app.remote(reader.path(), &["record", "list", "rmt/items", "--json"]));
    assert_eq!(list.status.code(), Some(0), "list: {}", String::from_utf8_lossy(&list.stderr));
    assert_eq!(ids_of(&document(&list)), BTreeSet::new(), "no row was written");

    let writer = signed_in_home(&app, "ann", &[]);
    let created = run(&mut app.remote(writer.path(), &["record", "create", "rmt/items", "--data", &item("ann", "w1"), "--json"]));
    assert_eq!(created.status.code(), Some(0), "create with read+write: {}", String::from_utf8_lossy(&created.stderr));
    let id = document(&created)["id"].as_str().expect("the document has the id").to_owned();
    let list = run(&mut app.remote(reader.path(), &["record", "list", "rmt/items", "--json"]));
    assert_eq!(ids_of(&document(&list)), BTreeSet::from([id]));
}

/// W10 (ruling 30): with a token of the scope `write` only, `record create rmt/items` commits; the document has `seq`
/// and `id` and no `record`; the server answer has no `records` key; stdout has no text of the hook. Twin: a token with
/// `read` too gets the record.
#[test]
fn a_write_only_token_gets_no_records() {
    let app = RemoteApp::start();
    let home = ferrobase_testlog::private_tempdir();
    let writer = app.scoped_token("ann", &["write"]);
    let output =
        run(&mut env_remote(&app, home.path(), &writer, &["record", "create", "rmt/items", "--data", &item("ann", "w10"), "--json"]));
    assert_eq!(output.status.code(), Some(0), "create: {}", String::from_utf8_lossy(&output.stderr));
    let doc = document(&output);
    assert!(doc["seq"].is_u64() && doc["id"].is_string(), "seq and id: {doc}");
    assert!(doc.get("record").is_none(), "a write-only token gets no record: {doc}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("hidden-") && !stdout.contains("before"), "stdout holds a value of the row: {stdout}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("no read scope"), "the note on stderr");

    let insert = |id: &str| json!({"ops": [{"op": "insert", "collection": "rmt/items", "row": {"id": id, "title": "w10", "owner": RemoteApp::user_id("ann")}}]});
    let (status, answer) =
        write_request(app.url(), &writer, Some("w10-direct-key-0001"), &insert(&ferrobase_sync::test_support::test_id("w10a")));
    assert_eq!(status, 200, "{answer}");
    assert!(answer["seq"].is_u64() && answer["ids"].is_array(), "{answer}");
    assert!(answer.get("records").is_none(), "the answer has no records key: {answer}");

    let both = app.scoped_token("ann", &["read", "write"]);
    let (status, answer) =
        write_request(app.url(), &both, Some("w10-direct-key-0002"), &insert(&ferrobase_sync::test_support::test_id("w10b")));
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["records"][0]["stamp"], "before", "a token with read gets the record: {answer}");
}

/// W11 (ruling 30): `--dry-run` with a token of the scope `write` only is exit 5 `insufficient_scope`, and the guard
/// does not run. Twin: with `read` too, the dry run passes and the guard runs one time.
#[test]
fn a_write_only_dry_run_is_refused() {
    let (app, lines) = RemoteApp::start_logged();
    let home = ferrobase_testlog::private_tempdir();
    let args = ["record", "create", "rmt/items", "--data", &item("ann", "w11"), "--dry-run", "--json"];
    let writer = app.scoped_token("ann", &["write"]);
    let refused = run(&mut env_remote(&app, home.path(), &writer, &args));
    assert_eq!(refused.status.code(), Some(5), "dry run with write: {}", String::from_utf8_lossy(&refused.stderr));
    assert_eq!(document(&refused)["error"]["code"], "insufficient_scope", "{}", document(&refused));
    let (guards, line) = guard_lines_until(&lines, "records.write");
    assert_eq!(guards, 0, "the guard ran for a refused dry run: {line}");

    let both = app.scoped_token("ann", &["read", "write"]);
    let passed = run(&mut env_remote(&app, home.path(), &both, &args));
    assert_eq!(passed.status.code(), Some(0), "dry run with read+write: {}", String::from_utf8_lossy(&passed.stderr));
    assert_eq!(document(&passed)["dryRun"], true, "{}", document(&passed));
    let (guards, line) = guard_lines_until(&lines, "records.write");
    assert_eq!(guards, 1, "the guard runs for a dry run: {line}");
}
