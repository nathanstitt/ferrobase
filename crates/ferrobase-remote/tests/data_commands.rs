//! The client side of `call`, `route` and `file` (plan remote-cli-1, Task 15) against the fake server: what is sent,
//! what is never sent, and what a cut gives.

use std::collections::BTreeSet;

use ferrobase_remote::Env;
use serde_json::{Value, json};

use crate::{
    fake_server::{FakeServer, Reply},
    support::{Buffer, streams},
};

/// The output of one run.
struct Ran {
    code: u8,
    stdout: Buffer,
    stderr: String,
}

impl Ran {
    /// The one JSON document of stdout.
    fn document(&self) -> Value {
        serde_json::from_slice(&self.stdout.bytes()).unwrap_or_else(|_| panic!("stdout is not one document; stderr: {}", self.stderr))
    }
}

/// `ferrobase remote <args>` with the pair of the environment for `server`.
async fn run_on(server: &FakeServer, args: &[&str]) -> Ran {
    let (io, stdout, stderr) = streams();
    let url = server.url();
    let env = Env::from_pairs(&[("FERROBASE_REMOTE_URL", url.as_str()), ("FERROBASE_REMOTE_TOKEN", "a-test-token-0123456789")]);
    let code = ferrobase_remote::run(args.iter().map(Into::into).collect(), env, io).await;
    Ran { code, stdout, stderr: stderr.text() }
}

/// A route path is below `/api/<package>/` and not below `/api/ferrobase/`, also after its dot segments: each other
/// path is `usage` with no connection. Twin: a package path is sent once, and the text answer is the `body`.
#[tokio::test]
async fn a_route_path_is_below_a_package() {
    let server = FakeServer::start(vec![]).await;
    for path in ["/api/ferrobase/v1/records/query", "/api/rmt/../ferrobase/v1/call/a.b", "/api/notes", "/health", "/api//x"] {
        let ran = run_on(&server, &["route", "POST", path, "--json"]).await;
        assert_eq!((ran.code, ran.document()["error"]["code"].as_str()), (2, Some("usage")), "{path}: {}", ran.stderr);
    }
    assert_eq!(server.connections(), 0, "a refused path makes no connection");

    let server = FakeServer::start(vec![Reply::raw(200, &[("content-type", "text/plain")], b"hello")]).await;
    let ran = run_on(&server, &["route", "GET", "/api/notes/export", "--json"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let doc = ran.document();
    assert_eq!((&doc["status"], &doc["contentType"], &doc["body"]), (&json!(200), &json!("text/plain"), &json!("hello")), "{doc}");
    let paths: Vec<String> = server.requests().iter().map(|seen| seen.path.clone()).collect();
    assert_eq!(paths, ["/api/notes/export"]);
}

/// Bytes that are not UTF-8 are `bodyBase64`; `--output -` writes the bytes on stdout with no document.
#[tokio::test]
async fn a_binary_route_answer() {
    let bytes: &[u8] = &[0xff, 0x00, 0x41];
    let server = FakeServer::start(vec![
        Reply::raw(200, &[("content-type", "application/octet-stream")], bytes),
        Reply::raw(200, &[("content-type", "application/octet-stream")], bytes),
    ])
    .await;
    let ran = run_on(&server, &["route", "GET", "/api/notes/blob", "--json"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let doc = ran.document();
    assert_eq!((&doc["bodyBase64"], doc.get("body")), (&json!("/wBB"), None), "{doc}");

    let ran = run_on(&server, &["route", "GET", "/api/notes/blob", "--output", "-"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout.bytes(), bytes, "the bytes only, with no document");
}

/// The text output of a route body escapes DEL and the C1 controls (ruling 25), as it escapes the C0 controls; `--json`
/// keeps the text as it is.
#[tokio::test]
async fn the_text_output_escapes_each_control() {
    let text = "a\u{7f}b\u{9b}c\u{1b}d";
    let answer = || Reply::raw(200, &[("content-type", "text/plain")], text.as_bytes());
    let server = FakeServer::start(vec![answer(), answer()]).await;
    let ran = run_on(&server, &["route", "GET", "/api/notes/text"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let shown = ran.stdout.text();
    for raw in ['\u{7f}', '\u{9b}', '\u{1b}'] {
        assert!(!shown.contains(raw), "the text output has {raw:?}: {shown:?}");
    }
    assert!(shown.contains("\\u{7f}") && shown.contains("\\u{9b}"), "{shown:?}");

    let ran = run_on(&server, &["route", "GET", "/api/notes/text", "--json"]).await;
    assert_eq!(ran.document()["body"], json!(text));
}

/// A call, a route `POST` and an upload are never sent again: a cut after the send is exit 9 `unknown_outcome` with one
/// request. The call sends its arguments as the JSON body; the upload sends its name in `X-File-Name`, escaped.
#[tokio::test]
async fn a_cut_call_route_or_upload_is_unknown() {
    let dir = ferrobase_testlog::private_tempdir();
    let source = dir.path().join("a b.txt");
    std::fs::write(&source, b"some bytes").unwrap();
    let source = source.to_str().unwrap().to_owned();
    let cases: [&[&str]; 3] = [
        &["call", "rmt.touch", "--data", r#"{"a":1}"#, "--json"],
        &["route", "POST", "/api/notes/export", "--body", "x", "--json"],
        &["file", "upload", &source, "--json"],
    ];
    for args in cases {
        let server = FakeServer::start(vec![Reply::Cut, Reply::Cut, Reply::Cut]).await;
        let ran = run_on(&server, args).await;
        assert_eq!((ran.code, ran.document()["error"]["code"].as_str()), (9, Some("unknown_outcome")), "{args:?}: {}", ran.stderr);
        let requests = server.requests();
        assert_eq!(requests.len(), 1, "{args:?}: never sent again");
        let seen = &requests[0];
        match args[0] {
            "call" => {
                assert_eq!(seen.path, "/api/ferrobase/v1/call/rmt.touch");
                assert_eq!(serde_json::from_slice::<Value>(&seen.body).ok(), Some(json!({"a": 1})));
            }
            "file" => {
                assert_eq!((seen.path.as_str(), seen.header("x-file-name")), ("/api/ferrobase/v1/files", Some("a%20b.txt")));
                assert_eq!(seen.body, b"some bytes");
            }
            _ => assert_eq!((seen.method.as_str(), seen.body.as_slice()), ("POST", b"x".as_slice())),
        }
    }
}

/// Owner decision D13: a route answer gives the `Ferrobase-Seq` of the server as `seq` (null with no header); an error
/// gives the `seq` of its body, or of its header, in the error document. A failed call gives the `seq` of its body.
#[tokio::test]
async fn the_seq_of_an_answer_is_in_the_document() {
    let server = FakeServer::start(vec![
        Reply::raw(200, &[("content-type", "text/plain"), ("ferrobase-seq", "7")], b"done"),
        Reply::raw(200, &[("content-type", "text/plain")], b"done"),
        Reply::raw(409, &[("content-type", "application/json"), ("ferrobase-seq", "8")], br#"{"error":{"code":"conflict","message":"m"}}"#),
        Reply::raw(500, &[("content-type", "application/json")], br#"{"error":{"code":"server_error","message":"m","seq":9}}"#),
    ])
    .await;
    let ran = run_on(&server, &["route", "POST", "/api/notes/export", "--json"]).await;
    assert_eq!((ran.code, &ran.document()["seq"]), (0, &json!(7)), "{}", ran.stderr);
    let ran = run_on(&server, &["route", "POST", "/api/notes/export", "--json"]).await;
    assert_eq!((ran.code, &ran.document()["seq"]), (0, &Value::Null), "{}", ran.stderr);
    let ran = run_on(&server, &["route", "POST", "/api/notes/export", "--json"]).await;
    assert_eq!(ran.document()["error"]["seq"], json!(8), "the seq of the header of an error: {}", ran.stderr);
    let ran = run_on(&server, &["route", "POST", "/api/notes/export", "--json"]).await;
    assert_eq!(ran.document()["error"]["seq"], json!(9), "the seq of the body of an error: {}", ran.stderr);

    let body = json!({"error": {"code": "rejected", "message": "m", "seq": 11}});
    let server = FakeServer::start(vec![Reply::json(422, &body, "r1")]).await;
    let ran = run_on(&server, &["call", "rmt.touch", "--json"]).await;
    assert_eq!(ran.document()["error"]["seq"], json!(11), "{}", ran.stderr);
}

/// A `--data` whose JSON has a serde_json token key is `usage` with no connection: the CLI does not parse a value of the
/// argument a second time. Twin: the token as a string value is sent as it is.
#[tokio::test]
async fn call_data_with_a_token_key_is_usage() {
    let server = FakeServer::start(vec![Reply::Cut]).await;
    let ran = run_on(&server, &["call", "rmt.touch", "--data", r#"{"a":{"$serde_json::private::RawValue":"[1]"}}"#, "--json"]).await;
    assert_eq!((ran.code, ran.document()["error"]["code"].as_str()), (2, Some("usage")), "{}", ran.stderr);
    assert_eq!(server.connections(), 0, "a refused --data makes no connection");

    let server = FakeServer::start(vec![Reply::Cut]).await;
    let ran = run_on(&server, &["call", "rmt.touch", "--data", r#"{"a":"$serde_json::private::RawValue"}"#, "--json"]).await;
    assert_eq!(ran.code, 9, "the twin is sent: {}", ran.stderr);
    let requests = server.requests();
    assert_eq!(serde_json::from_slice::<Value>(&requests[0].body).ok(), Some(json!({"a": "$serde_json::private::RawValue"})));

    // A key that only looks like the token (a space at its end) is an ordinary key, sent as it is.
    let server = FakeServer::start(vec![Reply::Cut]).await;
    let ran = run_on(&server, &["call", "rmt.touch", "--data", r#"{"a":{"$serde_json::private::RawValue ":"[1]"}}"#, "--json"]).await;
    assert_eq!(ran.code, 9, "the near-miss key is sent: {}", ran.stderr);
    let requests = server.requests();
    assert_eq!(serde_json::from_slice::<Value>(&requests[0].body).ok(), Some(json!({"a": {"$serde_json::private::RawValue ": "[1]"}})));
}

/// The names of the files in `dir`.
fn names_in(dir: &std::path::Path) -> BTreeSet<String> {
    std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

/// A download that fails leaves no file and no temp file; an `--output` that exists is `file_exists` before any
/// request. Twin: a download to a new file writes the bytes, and no temp file is left.
#[tokio::test]
async fn a_failed_download_leaves_no_file() {
    let dir = ferrobase_testlog::private_tempdir();
    let target = dir.path().join("got.bin");
    let target_text = target.to_str().unwrap();
    let missing = json!({"error": {"code": "not_found", "message": "no such file"}});
    let server = FakeServer::start(vec![Reply::json(404, &missing, "r1")]).await;
    let ran = run_on(&server, &["file", "download", "01ABC", "--output", target_text, "--json"]).await;
    assert_eq!((ran.code, ran.document()["error"]["code"].as_str()), (6, Some("not_found")), "{}", ran.stderr);
    assert_eq!(names_in(dir.path()), BTreeSet::new(), "no file and no temp file");

    std::fs::write(&target, b"mine").unwrap();
    let server = FakeServer::start(vec![]).await;
    let ran = run_on(&server, &["file", "download", "01ABC", "--output", target_text, "--json"]).await;
    assert_eq!((ran.code, ran.document()["error"]["code"].as_str()), (1, Some("file_exists")), "{}", ran.stderr);
    assert_eq!(server.connections(), 0, "no request for a target that exists");
    assert_eq!(std::fs::read(&target).unwrap(), b"mine");

    let other = dir.path().join("new.bin");
    let disposition = ("content-disposition", "attachment; filename=\"n.bin\"; filename*=UTF-8''n.bin");
    let server = FakeServer::start(vec![Reply::raw(200, &[("content-type", "application/pdf"), disposition], b"%PDF")]).await;
    let ran = run_on(&server, &["file", "download", "01ABC", "--output", other.to_str().unwrap(), "--json"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let doc = ran.document();
    assert_eq!(doc["file"], json!({"id": "01ABC", "name": "n.bin", "size": 4, "type": "application/pdf"}), "{doc}");
    assert_eq!(std::fs::read(&other).unwrap(), b"%PDF");
    assert_eq!(names_in(dir.path()), BTreeSet::from(["got.bin".to_owned(), "new.bin".to_owned()]), "no temp file is left");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(&other).unwrap().permissions().mode() & 0o777, 0o600, "the file is private");
    }
}
