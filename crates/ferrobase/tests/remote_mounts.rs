//! The mounts of the v1 data API (plan remote-cli-1, Task 13, Q8; fact B8): `serve`, `test-server` and `dev` serve
//! `/api/ferrobase/v1/`. A request with no bearer is 401 JSON `unauthenticated` (not the 404 of `/api/{*rest}`), an
//! unknown path is 404 JSON, and each read route needs the scope `read` (ruling 30): a token with only `write` gets
//! 403 `insufficient_scope`, and a token with `read` passes.

use std::io::{BufRead as _, BufReader};
use std::process::Stdio;

use serde_json::{Value, json};

use crate::common::{Server, ferrobase};
use crate::dev_server::{dev_copy, start_dev};
use crate::remote_support::{RemoteApp, remote_app_copy, request_raw, scoped_token_on};

/// The status and the error code of a v1 request.
fn answer(url: &str, method: &str, path: &str, token: Option<&str>, body: &Value) -> (u16, Option<String>, Value) {
    let text = if method == "GET" { Vec::new() } else { body.to_string().into_bytes() };
    let (status, id, body) = request_raw(url, method, &format!("/api/ferrobase/v1{path}"), token, &text);
    assert!(id.is_some(), "{method} {path}: the answer has X-Request-Id");
    (status, body["error"]["code"].as_str().map(str::to_owned), body)
}

/// The three read routes of the v1 API for the user of `user_id`, as (method, path, body).
fn read_routes(user_id: &str) -> [(&'static str, String, Value); 3] {
    [
        ("POST", "/records/query".to_owned(), json!({"collection": "users"})),
        ("GET", format!("/records/users/{user_id}"), Value::Null),
        ("POST", "/records/aggregate".to_owned(), json!({"collection": "users", "measures": [{"fn": "count", "as": "n"}]})),
    ]
}

/// Q8 on one server: no bearer is 401 `unauthenticated`; an unknown path with a token is 404 `not_found`; a token with
/// only `write` is 403 `insufficient_scope` on each read route, and its twin with `read` passes.
fn assert_the_mount(url: &str, read: &str, write: &str, user_id: &str) {
    let (status, code, body) = answer(url, "POST", "/records/query", None, &json!({"collection": "users"}));
    assert_eq!((status, code.as_deref()), (401, Some("unauthenticated")), "no bearer: {body}");
    let (status, code, body) = answer(url, "GET", "/no/such/path", Some(read), &Value::Null);
    assert_eq!((status, code.as_deref()), (404, Some("not_found")), "an unknown path: {body}");
    for (method, path, request) in read_routes(user_id) {
        let (status, code, body) = answer(url, method, &path, Some(write), &request);
        assert_eq!((status, code.as_deref()), (403, Some("insufficient_scope")), "{method} {path} with write: {body}");
        let (status, _, body) = answer(url, method, &path, Some(read), &request);
        assert_eq!(status, 200, "{method} {path} with read: {body}");
    }
}

/// Q8 on `serve`.
#[test]
fn serve_mounts_the_api() {
    let app = RemoteApp::start();
    let (read, write) = (app.scoped_token("ann", &["read"]), app.scoped_token("ann", &["write"]));
    assert_the_mount(app.url(), &read, &write, &RemoteApp::user_id("ann"));
}

/// Q8 on `dev` (B8: the dev harness `dev_server::start_dev` on a copy of the dev fixture). The requests with a token
/// reach `DevCallers::identity`.
#[test]
fn dev_mounts_the_api() {
    let (_dir, app, data) = dev_copy();
    let server = start_dev(&app, &data, &[]);
    let (read, write) = (scoped_token_on(&server.url, &data, "ann", &["read"]), scoped_token_on(&server.url, &data, "ann", &["write"]));
    assert_the_mount(&server.url, &read, &write, &RemoteApp::user_id("ann"));
}

/// Q8 on `test-server` (B8: it builds its router through `Instance`): a request with no bearer is 401.
#[test]
fn test_server_mounts_the_api() {
    let app = remote_app_copy();
    let tmp = ferrobase_testlog::private_tempdir();
    let mut child = ferrobase(&["test-server", "--app", app.path().to_str().unwrap()])
        .env("TMPDIR", tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    let server = Server { child, url: ready["url"].as_str().expect("the ready line has the URL").to_owned() };
    let (status, code, body) = answer(&server.url, "POST", "/records/query", None, &json!({"collection": "users"}));
    assert_eq!((status, code.as_deref()), (401, Some("unauthenticated")), "no bearer: {body}");
    let (status, code, body) = answer(&server.url, "GET", "/records/users/x", None, &Value::Null);
    assert_eq!((status, code.as_deref()), (401, Some("unauthenticated")), "no bearer: {body}");
}
