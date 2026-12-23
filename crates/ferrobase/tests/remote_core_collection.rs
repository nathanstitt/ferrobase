//! Spec test 14 (plan remote-cli-1, Task 13, Q4): a core collection has no package part in its address (`users`, the
//! form of `CollectionName::parse`), on `GET records/users/<id>` and on `records/query`.

use crate::remote_support::{RemoteApp, document, run};

/// Q4: `record get users <own id>` gives the row of the user, and `record list users` works with a token of the scope
/// `read` only (`login --read-only`).
#[test]
fn a_core_collection_is_read_by_its_name() {
    let app = RemoteApp::start();
    let home = ferrobase_testlog::private_tempdir();
    let login = app.login(home.path(), "main", "ann", &["--read-only"]);
    assert_eq!(login.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&login.stderr));
    let id = RemoteApp::user_id("ann");

    let got = run(&mut app.remote(home.path(), &["record", "get", "users", &id, "--json"]));
    assert_eq!(got.status.code(), Some(0), "get: {}", String::from_utf8_lossy(&got.stderr));
    assert_eq!(document(&got)["record"]["id"], id.as_str(), "{}", document(&got));

    let listed = run(&mut app.remote(home.path(), &["record", "list", "users", "--json"]));
    assert_eq!(listed.status.code(), Some(0), "list: {}", String::from_utf8_lossy(&listed.stderr));
    let doc = document(&listed);
    let records = doc["records"].as_array().unwrap_or_else(|| panic!("no records: {doc}"));
    assert!(records.iter().any(|record| record["id"] == id.as_str()), "the list holds the user: {doc}");
}
