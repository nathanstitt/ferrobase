//! Spec test 15 (plan remote-cli-1, Task 14, W6-W9; rulings 4-6): a dry run runs the guards and the hooks and commits
//! nothing; it has no key, so a later real write runs the guard again; a real write needs a key of the form.

use std::collections::BTreeSet;

use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

use crate::remote_support::{RemoteApp, document, guard_lines_until, request, run, signed_in_home, write_request};

/// The `--data` of an item of ann with `title`.
fn item(title: &str) -> String {
    json!({"title": title, "owner": RemoteApp::user_id("ann")}).to_string()
}

/// The rows of `_jobs`, read from the database file in read-only mode while the server runs.
fn jobs(app: &RemoteApp) -> i64 {
    let path = app.data.path().join("db/data.sqlite");
    let connection = ferrobase_data::connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    connection.query_row("SELECT count(*) FROM _jobs", [], |row| row.get(0)).unwrap()
}

/// The ids of the items that `token` reads, and the `seq` of the page.
fn items_and_seq(app: &RemoteApp, token: &str) -> (BTreeSet<String>, u64) {
    let (status, page) =
        request(app.url(), "POST", "/api/ferrobase/v1/records/query", Some(token), Some(&json!({"collection": "rmt/items"})));
    assert_eq!(status, 200, "{page}");
    let records = page["records"].as_array().unwrap_or_else(|| panic!("no records: {page}"));
    let ids = records.iter().map(|record| record["id"].as_str().expect("an id").to_owned()).collect();
    (ids, page["seq"].as_u64().expect("a seq"))
}

/// W6: a dry run of an item with the title `with-job` gives `dryRun: true` and the value of the `before` hook; no row,
/// no new `_jobs` row, and the `seq` of a following read is unchanged. Twin: the real write adds the row and the job.
#[test]
fn a_dry_run_commits_nothing() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let reader = app.scoped_token("ann", &["read"]);
    let (ids, seq) = items_and_seq(&app, &reader);
    let jobs_before = jobs(&app);

    let output = run(&mut app.remote(home.path(), &["record", "create", "rmt/items", "--data", &item("with-job"), "--dry-run", "--json"]));
    assert_eq!(output.status.code(), Some(0), "dry run: {}", String::from_utf8_lossy(&output.stderr));
    let doc = document(&output);
    assert_eq!((&doc["dryRun"], &doc["record"]["stamp"]), (&json!(true), &json!("before")), "{doc}");
    assert!(doc.get("seq").is_none(), "a dry run has no seq: {doc}");
    assert_eq!(items_and_seq(&app, &reader), (ids.clone(), seq), "no row and no commit");
    assert_eq!(jobs(&app), jobs_before, "no job");

    let real = run(&mut app.remote(home.path(), &["record", "create", "rmt/items", "--data", &item("with-job"), "--json"]));
    assert_eq!(real.status.code(), Some(0), "the real write: {}", String::from_utf8_lossy(&real.stderr));
    let (after, later) = items_and_seq(&app, &reader);
    assert!(later > seq, "the real write commits");
    let mut expected = ids;
    expected.insert(document(&real)["id"].as_str().expect("the id").to_owned());
    assert_eq!(after, expected, "the new row");
    assert!(jobs(&app) > jobs_before, "the real write enqueues the job");
}

/// W7: the titles `guard-no` (the guard) and `commit-no` (the `beforeCommit` hook) give the same code with and without
/// `--dry-run`.
#[test]
fn a_dry_run_gives_the_code_of_the_write() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    for title in ["guard-no", "commit-no"] {
        let data = item(title);
        let dry = run(&mut app.remote(home.path(), &["record", "create", "rmt/items", "--data", &data, "--dry-run", "--json"]));
        let real = run(&mut app.remote(home.path(), &["record", "create", "rmt/items", "--data", &data, "--json"]));
        let (dry_doc, real_doc) = (document(&dry), document(&real));
        assert_eq!(real.status.code(), Some(7), "{title}: {real_doc}");
        assert_eq!(dry.status.code(), real.status.code(), "{title}: {dry_doc}");
        assert_eq!(dry_doc["error"]["code"], real_doc["error"]["code"], "{title}");
        assert_eq!(real_doc["error"]["code"], "rejected", "{title}: {real_doc}");
    }
}

/// W8: after a refused dry run, a real write runs the guard again (one more line of the guard of `rmt/items` on the
/// stderr of the server) and is refused; a real write of a passing title commits.
#[test]
fn a_dry_run_stores_no_refusal() {
    let (app, lines) = RemoteApp::start_logged();
    let home = signed_in_home(&app, "ann", &[]);
    let refused = item("guard-no");
    let dry = run(&mut app.remote(home.path(), &["record", "create", "rmt/items", "--data", &refused, "--dry-run", "--json"]));
    assert_eq!(document(&dry)["error"]["code"], "rejected", "{}", document(&dry));
    let (guards, line) = guard_lines_until(&lines, "records.write");
    assert_eq!(guards, 1, "the guard of the dry run: {line}");

    let real = run(&mut app.remote(home.path(), &["record", "create", "rmt/items", "--data", &refused, "--json"]));
    assert_eq!(document(&real)["error"]["code"], "rejected", "{}", document(&real));
    let (guards, line) = guard_lines_until(&lines, "records.write");
    assert_eq!(guards, 1, "the real write runs the guard again: {line}");

    let passing = run(&mut app.remote(home.path(), &["record", "create", "rmt/items", "--data", &item("w8"), "--json"]));
    assert_eq!(passing.status.code(), Some(0), "a passing title: {}", String::from_utf8_lossy(&passing.stderr));
}

/// W9 (ruling 6): `--dry-run --idempotency-key` is a usage error; a direct dry run with the header is
/// `invalid_request`; a direct real write with no key, or with a key of 15 characters, is `invalid_request` and writes
/// no row. Twin: the same write with a key of 16 characters commits.
#[test]
fn the_key_rules_of_a_write() {
    let app = RemoteApp::start();
    let home = signed_in_home(&app, "ann", &[]);
    let args = ["record", "create", "rmt/items", "--data", &item("w9"), "--dry-run", "--idempotency-key", "w9-key-0123456789", "--json"];
    let usage = run(&mut app.remote(home.path(), &args));
    assert_eq!(usage.status.code(), Some(2), "{}", String::from_utf8_lossy(&usage.stderr));
    assert_eq!(document(&usage)["error"]["code"], "usage", "{}", document(&usage));

    let token = app.scoped_token("ann", &["read", "write"]);
    let id = test_id("w9item");
    let insert = json!([{"op": "insert", "collection": "rmt/items", "row": {"id": id, "title": "w9", "owner": RemoteApp::user_id("ann")}}]);
    let code = |answer: &Value| answer["error"]["code"].as_str().map(str::to_owned);
    let (status, answer) = write_request(app.url(), &token, Some("w9-key-0123456789"), &json!({"ops": insert, "dryRun": true}));
    assert_eq!((status, code(&answer).as_deref()), (400, Some("invalid_request")), "a dry run with a key: {answer}");
    let (status, answer) = write_request(app.url(), &token, None, &json!({"ops": insert}));
    assert_eq!((status, code(&answer).as_deref()), (400, Some("invalid_request")), "no key: {answer}");
    let (status, answer) = write_request(app.url(), &token, Some("0123456789abcde"), &json!({"ops": insert}));
    assert_eq!((status, code(&answer).as_deref()), (400, Some("invalid_request")), "a key of 15 characters: {answer}");
    assert_eq!(items_and_seq(&app, &token).0, BTreeSet::new(), "no row");

    let (status, answer) = write_request(app.url(), &token, Some("0123456789abcdef"), &json!({"ops": insert}));
    assert_eq!(status, 200, "a key of 16 characters: {answer}");
    assert_eq!(items_and_seq(&app, &token).0, BTreeSet::from([id]), "the row");
}
