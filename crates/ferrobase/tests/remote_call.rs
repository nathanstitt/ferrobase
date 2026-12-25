//! Spec test of `call` (plan remote-cli-1, Task 15, F1 and F6; ruling 30): a call needs `read`, and a function that
//! can write needs `write` too; a token with only `write` calls no function and downloads no file, and its upload gives
//! only the keys of its own file.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::remote_support::{RemoteApp, document, env_remote, request_raw, run, signed_in_home};

/// The ids of the items of the user `name`, as a read+write token of that user lists them.
fn item_ids(app: &RemoteApp, name: &str) -> BTreeSet<String> {
    let home = ferrobase_testlog::private_tempdir();
    let reader = app.scoped_token(name, &["read"]);
    let list = run(&mut env_remote(app, home.path(), &reader, &["record", "list", "rmt/items", "--json"]));
    assert_eq!(list.status.code(), Some(0), "list: {}", String::from_utf8_lossy(&list.stderr));
    let doc = document(&list);
    let records = doc["records"].as_array().unwrap_or_else(|| panic!("the document has no records: {doc}"));
    records.iter().map(|record| record["id"].as_str().expect("each record has an id").to_owned()).collect()
}

/// The exit code and the document of `output`.
fn outcome(output: &std::process::Output) -> (Option<i32>, Value) {
    (output.status.code(), document(output))
}

/// F1: with a `--read-only` login, `call rmt.echo` gives its arguments, and `call rmt.touch` and `call rmt.peek` (scope
/// `write`, no write) are exit 5 with no row; with a read+write login, `call rmt.peek` gives its value and `call
/// rmt.touch` makes a row; an unknown function is exit 6.
#[test]
fn a_call_needs_the_scope_of_its_function() {
    let app = RemoteApp::start();
    let reader = signed_in_home(&app, "ann", &["--read-only"]);
    let echo = run(&mut app.remote(reader.path(), &["call", "rmt.echo", "--data", r#"{"a":1}"#, "--json"]));
    let (code, doc) = outcome(&echo);
    assert_eq!(code, Some(0), "echo with read: {doc}");
    assert_eq!((&doc["value"], &doc["seq"]), (&json!({"a": 1}), &Value::Null), "{doc}");

    let touch = run(&mut app.remote(reader.path(), &["call", "rmt.touch", "--json"]));
    let (code, doc) = outcome(&touch);
    assert_eq!((code, doc["error"]["code"].as_str()), (Some(5), Some("insufficient_scope")), "touch with read: {doc}");
    assert_eq!(item_ids(&app, "ann"), BTreeSet::new(), "the refused call wrote no row");
    // `rmt.peek` has the scope `write` and writes nothing: only the check of its scope refuses it.
    let peek = run(&mut app.remote(reader.path(), &["call", "rmt.peek", "--json"]));
    let (code, doc) = outcome(&peek);
    assert_eq!((code, doc["error"]["code"].as_str()), (Some(5), Some("insufficient_scope")), "peek with read: {doc}");

    let writer = signed_in_home(&app, "ann", &[]);
    let peek = run(&mut app.remote(writer.path(), &["call", "rmt.peek", "--json"]));
    let (code, doc) = outcome(&peek);
    assert_eq!((code, &doc["value"]), (Some(0), &json!({"peeked": true})), "peek with read+write: {doc}");
    let touch = run(&mut app.remote(writer.path(), &["call", "rmt.touch", "--json"]));
    let (code, doc) = outcome(&touch);
    assert_eq!(code, Some(0), "touch with read+write: {doc}");
    let id = doc["value"]["id"].as_str().unwrap_or_else(|| panic!("rmt.touch gives the id: {doc}")).to_owned();
    assert!(doc["seq"].is_u64(), "the call wrote, so it has a seq: {doc}");
    assert_eq!(item_ids(&app, "ann"), BTreeSet::from([id]));

    let unknown = run(&mut app.remote(writer.path(), &["call", "rmt.nothing", "--json"]));
    let (code, doc) = outcome(&unknown);
    assert_eq!((code, doc["error"]["code"].as_str()), (Some(6), Some("unknown_function")), "{doc}");
}

/// F6 (ruling 30): with a token of the scope `write` only, `call rmt.touch` and `call rmt.echo` are exit 5 and no row
/// exists; an unknown name is exit 5 too, so it tells nothing; `file download` of its own file is exit 5. Twins: its
/// `file upload` passes and gives only the keys of its own file, and a token with `read` downloads that file.
#[test]
fn a_write_only_token_calls_nothing() {
    let app = RemoteApp::start();
    let home = ferrobase_testlog::private_tempdir();
    let writer = app.scoped_token("ann", &["write"]);
    for name in ["rmt.touch", "rmt.echo", "rmt.nothing"] {
        let output = run(&mut env_remote(&app, home.path(), &writer, &["call", name, "--data", "{}", "--json"]));
        let (code, doc) = outcome(&output);
        assert_eq!((code, doc["error"]["code"].as_str()), (Some(5), Some("insufficient_scope")), "{name}: {doc}");
    }
    assert_eq!(item_ids(&app, "ann"), BTreeSet::new(), "no call of the write-only token wrote");

    let source = home.path().join("own.txt");
    std::fs::write(&source, b"the bytes of ann").unwrap();
    let path = source.to_str().expect("a UTF-8 path");
    let upload = run(&mut env_remote(&app, home.path(), &writer, &["file", "upload", path, "--json"]));
    let (code, doc) = outcome(&upload);
    assert_eq!(code, Some(0), "upload with write: {doc}");
    let keys: BTreeSet<&str> = doc["file"].as_object().map_or_default(|file| file.keys().map(String::as_str).collect());
    assert_eq!(keys, BTreeSet::from(["id", "name", "size", "type"]), "{doc}");
    assert_eq!((&doc["file"]["name"], &doc["file"]["size"]), (&json!("own.txt"), &json!(16)), "{doc}");
    let id = doc["file"]["id"].as_str().expect("an id").to_owned();

    let target = home.path().join("got.txt");
    let target_text = target.to_str().expect("a UTF-8 path");
    let refused = run(&mut env_remote(&app, home.path(), &writer, &["file", "download", &id, "--output", target_text, "--json"]));
    let (code, doc) = outcome(&refused);
    assert_eq!((code, doc["error"]["code"].as_str()), (Some(5), Some("insufficient_scope")), "download with write: {doc}");
    assert!(doc["error"]["requestId"].as_str().is_some(), "the error document has the request id of the server: {doc}");
    assert!(!target.exists(), "a refused download writes no file");

    let both = app.scoped_token("ann", &["read", "write"]);
    let download = run(&mut env_remote(&app, home.path(), &both, &["file", "download", &id, "--output", target_text, "--json"]));
    assert_eq!(download.status.code(), Some(0), "download with read+write: {}", document(&download));
    assert_eq!(std::fs::read(&target).unwrap(), b"the bytes of ann");
}

/// M3 of the final review (one id for each request): a call that fails with `500 server_error` (a plain throw) has in
/// its body the id of its `X-Request-Id`. Twins: the 422 of a call that throws a `reject` and the 404 of an unknown
/// function have no `requestId` in their bodies (only a 500 has it).
#[test]
fn a_failed_call_has_the_id_of_its_header() {
    let app = RemoteApp::start();
    let reader = app.scoped_token("ann", &["read"]);
    let (status, header, body) = request_raw(app.url(), "POST", "/api/ferrobase/v1/call/rmt.fail", Some(&reader), b"{}");
    assert_eq!((status, body["error"]["code"].as_str()), (500, Some("server_error")), "{body}");
    assert!(header.is_some(), "the 500 has X-Request-Id");
    assert_eq!(body["error"]["requestId"].as_str(), header.as_deref(), "the body and the header have one id: {body}");

    let refused = br#"{"reject": true}"#;
    let (status, header, body) = request_raw(app.url(), "POST", "/api/ferrobase/v1/call/rmt.fail", Some(&reader), refused);
    assert_eq!((status, body["error"]["code"].as_str()), (422, Some("rejected")), "{body}");
    assert!(header.is_some(), "the 422 has X-Request-Id");
    assert_eq!(body["error"].get("requestId"), None, "a 422 has no requestId in its body: {body}");

    let (status, header, body) = request_raw(app.url(), "POST", "/api/ferrobase/v1/call/rmt.nothing", Some(&reader), b"{}");
    assert_eq!((status, body["error"]["code"].as_str()), (404, Some("unknown_function")), "{body}");
    assert!(header.is_some(), "the 404 has X-Request-Id");
    assert_eq!(body["error"].get("requestId"), None, "a 404 has no requestId in its body: {body}");
}

/// Owner ruling (5) of Task 5: a call that commits and then fails has in its error body `seq`, the seq of its commit
/// (the seq of a read right after it), for a plain throw (500) and for a `reject` (422). Twin: a call that fails with no
/// commit has no `seq` key.
#[test]
fn a_call_that_fails_after_a_commit_has_its_seq() {
    let app = RemoteApp::start();
    let token = app.scoped_token("ann", &["read", "write"]);
    let call = "/api/ferrobase/v1/call/rmt.touchThenFail";
    for (args, status, code) in [(&b"{}"[..], 500, "server_error"), (&br#"{"reject": true}"#[..], 422, "rejected")] {
        let (got, _, body) = request_raw(app.url(), "POST", call, Some(&token), args);
        assert_eq!((got, body["error"]["code"].as_str()), (status, Some(code)), "{body}");
        let query = br#"{"collection": "rmt/items"}"#;
        let (_, _, read) = request_raw(app.url(), "POST", "/api/ferrobase/v1/records/query", Some(&token), query);
        assert_eq!(body["error"]["seq"], read["seq"], "the seq of the commit of the call: {body} {read}");
        assert!(read["seq"].is_u64(), "{read}");
    }
    let (status, _, body) = request_raw(app.url(), "POST", "/api/ferrobase/v1/call/rmt.fail", Some(&token), b"{}");
    assert_eq!(status, 500, "{body}");
    assert_eq!(body["error"].get("seq"), None, "no commit, no seq key: {body}");
}
