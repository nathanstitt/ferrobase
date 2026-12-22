//! The HTTP client (Task 7, spec 2h, rulings 8 and 24): the transport rule, one origin, no redirect, the retry rules,
//! the answers, and no secret in any output. Each server is the fake server on `127.0.0.1:0`; no test uses the
//! network. A test never prints the credential.

use std::{
    future::Future,
    io::Cursor,
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_remote::{
    Exit, RemoteError,
    body::BodySource,
    http::{Answer, Client, ClientOptions, Origin, Outcome, RequestBody, RequestKind, USER_AGENT, Verbose, should_retry, wait_of},
    store::Credential,
};
use reqwest::{
    Method,
    header::{HeaderMap, HeaderValue},
};
use serde_json::json;

use crate::{
    HANG_GUARD,
    fake_server::{FakeServer, Reply},
    support::{Buffer, private_dir},
};

/// The credential of the tests. No assertion message holds it.
const TOKEN: &str = "fbt_H3sEcReTvAlUe9q2";

/// `future`, or a failed test after `HANG_GUARD` (a failure path only).
async fn guarded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("the request did not end in {HANG_GUARD:?}"))
}

/// A client of `url` with the test credential and the `--verbose` writer `verbose`.
fn client_of(url: &str, verbose: Option<Verbose>) -> Result<Client, RemoteError> {
    Client::new(ClientOptions { origin: Origin::parse(url)?, credential: Some(Credential::new(TOKEN)), verbose })
}

/// `GET path` of a new client of `url`, as `kind`.
async fn get(url: &str, path: &str, kind: RequestKind) -> Result<Answer, RemoteError> {
    let client = client_of(url, None)?;
    guarded(client.json(Method::GET, path, None, kind, HeaderMap::new())).await
}

/// The paths that `server` was asked for.
fn paths(server: &FakeServer) -> Vec<String> {
    server.requests().into_iter().map(|seen| seen.path).collect()
}

/// `result` for an assertion: the status and the body of an answer, or the code and the exit code of an error.
fn refusal(result: Result<Answer, RemoteError>) -> Result<String, (String, Exit)> {
    result.map(|answer| format!("{} {}", answer.status, answer.body)).map_err(|error| (error.code, error.exit))
}

/// The error of `result`. An answer gives the code `answered` (with the status and the body as the message), so that
/// the next assertion fails on the code.
fn error_of(result: Result<Answer, RemoteError>) -> RemoteError {
    match result {
        Ok(answer) => RemoteError::new("answered", format!("{} {}", answer.status, answer.body), Exit::Success),
        Err(error) => error,
    }
}

/// Asserts that `text` holds no part of six characters of the credential. The message never holds the text.
fn assert_no_secret(text: &str, what: &str) {
    let chars: Vec<char> = TOKEN.chars().collect();
    for window in chars.windows(6) {
        let part: String = window.iter().collect();
        assert!(!text.contains(&part), "{what} holds a part of the credential");
    }
}

/// H1: plain `http` to `0.0.0.0` is `insecure_url` before a connection (`0.0.0.0` reaches the listener on
/// `127.0.0.1`, B7, so the check alone keeps the connection away); the twin `http://127.0.0.1` connects and sends
/// the credential and the user agent.
#[tokio::test]
async fn plain_http_is_refused_before_a_connection() {
    let server = FakeServer::start(Vec::new()).await;
    let refused = get(&format!("http://0.0.0.0:{}", server.port), "/refused", RequestKind::Read).await;
    let twin = get(&server.url(), "/twin", RequestKind::Read).await;

    assert_eq!(server.connections(), 1, "the refused URL made no connection; the twin made one");
    assert_eq!(paths(&server), ["/twin"]);
    assert_eq!(refusal(refused), Err(("insecure_url".to_owned(), Exit::Usage)));
    assert_eq!(twin.map(|answer| answer.status).ok(), Some(200), "the loopback twin connects");
    let seen = &server.requests()[0];
    assert!(seen.header("authorization") == Some(&format!("Bearer {TOKEN}")), "the request has the bearer credential");
    assert_eq!(seen.header("user-agent"), Some(USER_AGENT));
    assert!(USER_AGENT.starts_with("ferrobase-remote/"), "{USER_AGENT}");
}

/// H1b: the URL rules of `Origin::parse`, each before a connection.
#[test]
fn origin_rules() {
    let ok = [
        ("https://example.com", "https://example.com"),
        ("https://example.com/", "https://example.com"),
        ("https://example.com:8443", "https://example.com:8443"),
        ("http://localhost:3000", "http://localhost:3000"),
        ("http://LOCALHOST", "http://localhost"),
        ("http://127.0.0.1:80/", "http://127.0.0.1"),
        ("http://127.0.0.2", "http://127.0.0.2"),
        ("http://[::1]:9000", "http://[::1]:9000"),
    ];
    for (url, origin) in ok {
        assert_eq!(Origin::parse(url).map(|origin| origin.to_string()).map_err(|error| error.code), Ok(origin.to_owned()), "{url}");
    }
    let refused = [
        ("http://example.com", "insecure_url"),
        ("http://0.0.0.0:3000", "insecure_url"),
        ("http://10.0.0.1", "insecure_url"),
        ("http://localhost.example.com", "insecure_url"),
        ("http://[::ffff:127.0.0.1]", "insecure_url"),
        ("https://example.com/x", "usage"),
        ("https://example.com/?a=1", "usage"),
        ("https://example.com/#top", "usage"),
        ("https://user@example.com", "usage"),
        ("https://user:pass@example.com", "usage"),
        ("ftp://example.com", "usage"),
        ("example.com", "usage"),
    ];
    for (url, code) in refused {
        match Origin::parse(url) {
            Err(error) => {
                assert_eq!((error.code.as_str(), error.exit), (code, Exit::Usage), "{url}");
                assert!(!error.message.contains(url) && !error.message.contains("user:pass"), "{url}: the message does not repeat the URL");
            }
            Ok(origin) => panic!("{url}: accepted as {origin}"),
        }
    }
}

/// H2: a 307 to another server is `redirect_refused` (exit 1), and that server gets no connection; its twin is a
/// direct request to it.
#[tokio::test]
async fn no_redirect_is_followed() {
    let other = FakeServer::start(Vec::new()).await;
    let location = format!("{}/stolen", other.url());
    let server = FakeServer::start(vec![Reply::raw(307, &[("location", &location), ("x-request-id", "req-h2")], b"")]).await;
    let redirected = get(&server.url(), "/start", RequestKind::Read).await;
    let twin = get(&other.url(), "/twin", RequestKind::Read).await;

    assert_eq!(other.connections(), 1, "the redirect made no connection to the other server; the twin made one");
    assert_eq!(paths(&other), ["/twin"]);
    let error = error_of(redirected);
    assert_eq!((error.code.as_str(), error.exit, error.status), ("redirect_refused", Exit::Failure, Some(307)));
    assert_eq!(error.request_id.as_deref(), Some("req-h2"));
    assert!(twin.is_ok(), "the twin connects");
}

/// H3: with `--verbose`, an error answer and `Debug` of the client, no output holds a part of the credential. The
/// verbose line has the method, the path, the status, the request id and the milliseconds.
#[tokio::test]
async fn the_credential_is_never_printed() {
    let body = json!({"error": {"code": "invalid_token", "message": "the token is not valid"}});
    let server = FakeServer::start(vec![Reply::json(401, &body, "req-h3")]).await;
    let stderr = Buffer::default();
    let verbose: Verbose = Arc::new(Mutex::new(stderr.clone()));
    let client = client_of(&server.url(), Some(verbose)).unwrap();
    let error = error_of(guarded(client.json(Method::GET, "/api/h3", None, RequestKind::Read, HeaderMap::new())).await);

    assert_eq!((error.code.as_str(), error.exit, error.request_id.as_deref()), ("invalid_token", Exit::SignIn, Some("req-h3")));
    assert!(server.requests()[0].header("authorization") == Some(&format!("Bearer {TOKEN}")), "the bearer went to the server");
    let line = stderr.text();
    assert!(line.starts_with("GET /api/h3 401 req-h3 ") && line.ends_with("ms\n") && line.lines().count() == 1, "{line}");
    assert_no_secret(&line, "the verbose line");
    assert_no_secret(&error.to_string(), "the error text");
    assert_no_secret(&format!("{error:?}"), "the error Debug");
    assert_no_secret(&format!("{client:?}"), "the client Debug");
    assert!(format!("{client:?}").contains("127.0.0.1"), "the Debug of the client names its origin");
}

/// H4: the retry table. A read and a keyed write are tried again after a connect failure, a cut, 429 and 503, for at
/// most 3 tries; `Once` never. A cut on the last try is `network` (8) for a read, `unknown_outcome` (9) else.
#[test]
fn retry_rules() {
    let retried = [Outcome::Connect, Outcome::Cut, Outcome::Status(429), Outcome::Status(503)];
    let final_ = [
        Outcome::Status(200),
        Outcome::Status(204),
        Outcome::Status(400),
        Outcome::Status(404),
        Outcome::Status(500),
        Outcome::Status(502),
    ];
    for kind in [RequestKind::Read, RequestKind::Keyed] {
        for outcome in retried {
            assert_eq!([1, 2, 3].map(|tries| should_retry(kind, &outcome, tries)), [true, true, false], "{kind:?} {outcome:?}");
        }
        for outcome in final_ {
            assert!(!should_retry(kind, &outcome, 1), "{kind:?} {outcome:?}");
        }
    }
    for outcome in retried.iter().chain(&final_) {
        assert!(!should_retry(RequestKind::Once, outcome, 1), "Once {outcome:?}");
    }

    let error = |outcome: Outcome, kind| outcome.error(kind).map(|error| (error.code, error.exit));
    let network = Some(("network".to_owned(), Exit::Unavailable));
    let unknown = Some(("unknown_outcome".to_owned(), Exit::Unknown));
    assert_eq!(error(Outcome::Cut, RequestKind::Read), network);
    assert_eq!(error(Outcome::Cut, RequestKind::Keyed), unknown);
    assert_eq!(error(Outcome::Cut, RequestKind::Once), unknown);
    for kind in [RequestKind::Read, RequestKind::Keyed, RequestKind::Once] {
        assert_eq!(error(Outcome::Connect, kind), network, "{kind:?}");
        assert_eq!(error(Outcome::Status(503), kind), None, "{kind:?}");
    }
}

/// A 503 that asks for no wait.
fn busy() -> Reply {
    Reply::raw(503, &[("retry-after", "0"), ("content-type", "application/json")], br#"{"error":{"code":"busy","message":"busy"}}"#)
}

/// H4 on the wire, a read: a 503 and then an answer gives the answer; three cuts give `network`.
#[tokio::test]
async fn retry_rules_of_a_read() {
    let server = FakeServer::start(vec![busy(), Reply::json(200, &json!({"ok": 1}), "req-ok")]).await;
    let answer = get(&server.url(), "/read", RequestKind::Read).await.map(|answer| answer.body);
    assert_eq!(answer.map_err(|error| error.code), Ok(json!({"ok": 1})));
    assert_eq!(paths(&server), ["/read", "/read"]);

    let cut = FakeServer::start(vec![Reply::Cut, Reply::Cut, Reply::Cut]).await;
    assert_eq!(refusal(get(&cut.url(), "/read", RequestKind::Read).await), Err(("network".to_owned(), Exit::Unavailable)));
    assert_eq!(paths(&cut), ["/read", "/read", "/read"]);
}

/// H4 on the wire, `Once`: a 503 is not sent again (the next answer of the server would be a success), and a cut is
/// `unknown_outcome`.
#[tokio::test]
async fn retry_rules_of_once() {
    let server = FakeServer::start(vec![busy()]).await;
    let error = error_of(get(&server.url(), "/call", RequestKind::Once).await);
    assert_eq!((error.code.as_str(), error.exit, error.status), ("busy", Exit::Unavailable, Some(503)));
    assert_eq!(paths(&server), ["/call"]);

    let cut = FakeServer::start(vec![Reply::Cut]).await;
    assert_eq!(refusal(get(&cut.url(), "/call", RequestKind::Once).await), Err(("unknown_outcome".to_owned(), Exit::Unknown)));
    assert_eq!(paths(&cut), ["/call"]);
}

/// H4 on the wire, `Keyed`: a 429 and then an answer gives the answer; three cuts give `unknown_outcome`, and each try
/// has the same key.
#[tokio::test]
async fn retry_rules_of_a_keyed_write() {
    let limited = Reply::raw(429, &[("retry-after", "0")], b"");
    let server = FakeServer::start(vec![limited, Reply::json(200, &json!({"seq": 4}), "req-ok")]).await;
    let client = client_of(&server.url(), None).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("idempotency-key", HeaderValue::from_static("key-h4-0123456789"));
    let answer = guarded(client.json(Method::POST, "/write", Some(json!({"ops": []})), RequestKind::Keyed, headers.clone())).await;
    assert_eq!(answer.map(|answer| answer.body).map_err(|error| error.code), Ok(json!({"seq": 4})));
    assert_eq!(paths(&server), ["/write", "/write"]);

    let cut = FakeServer::start(vec![Reply::Cut, Reply::Cut, Reply::Cut]).await;
    let client = client_of(&cut.url(), None).unwrap();
    let result = guarded(client.json(Method::POST, "/write", Some(json!({"ops": []})), RequestKind::Keyed, headers)).await;
    assert_eq!(refusal(result), Err(("unknown_outcome".to_owned(), Exit::Unknown)));
    let keys: Vec<Option<String>> = cut.requests().iter().map(|seen| seen.header("idempotency-key").map(str::to_owned)).collect();
    assert_eq!(keys, vec![Some("key-h4-0123456789".to_owned()); 3]);
    let each_try = cut.requests().iter().all(|seen| seen.method == "POST" && seen.body == br#"{"ops":[]}"#);
    assert!(each_try, "each try sends the method and the body");
}

/// H5: `Retry-After` in seconds, at most 30 s; else 1 s.
#[test]
fn wait_of_retry_after() {
    let wait = |value: Option<&'static str>| {
        let mut headers = HeaderMap::new();
        if let Some(value) = value {
            headers.insert("retry-after", HeaderValue::from_static(value));
        }
        wait_of(&headers)
    };
    assert_eq!(wait(Some("2")), Duration::from_secs(2));
    assert_eq!(wait(Some("0")), Duration::ZERO);
    assert_eq!(wait(Some("999")), Duration::from_secs(30));
    assert_eq!(wait(None), Duration::from_secs(1));
    assert_eq!(wait(Some("Wed, 21 Oct 2026 07:28:00 GMT")), Duration::from_secs(1));
    assert_eq!(wait(Some("-3")), Duration::from_secs(1));
}

/// H6: a URL, `//host` and a relative path are `usage` with no connection; the twin `/x?a=1` goes to the origin.
#[tokio::test]
async fn path_rules() {
    let server = FakeServer::start(Vec::new()).await;
    for path in ["https://evil.example/x", "//evil.example/x", "x", ""] {
        assert_eq!(refusal(get(&server.url(), path, RequestKind::Read).await), Err(("usage".to_owned(), Exit::Usage)), "{path}");
    }
    let twin = get(&server.url(), "/x?a=1", RequestKind::Read).await;
    assert!(twin.is_ok(), "the twin path connects");
    assert_eq!(server.connections(), 1, "only the twin connected");
    assert_eq!(paths(&server), ["/x?a=1"]);
}

/// H7: an error document gives its code, message and status, with `field` and `reason` in the hint; an error with no
/// JSON is `invalid_answer` with its status; a success with no JSON is `invalid_answer`; an empty success is `null`; a
/// body larger than 16 MiB is not read.
#[tokio::test]
async fn answers() {
    let refused = json!({"error": {"code": "invalid_request", "message": "a title is needed", "field": "title", "reason": "required"}});
    let large = vec![b' '; 16 * 1024 * 1024 + 1];
    let server = FakeServer::start(vec![
        Reply::json(422, &refused, "req-422"),
        Reply::raw(502, &[("content-type", "text/html"), ("x-request-id", "req-502")], b"<html>bad gateway</html>"),
        Reply::raw(200, &[("content-type", "text/plain")], b"not json"),
        Reply::raw(204, &[], b""),
        Reply::raw(200, &[("content-type", "application/json")], &large),
    ])
    .await;
    let url = server.url();

    let error = error_of(get(&url, "/a", RequestKind::Read).await);
    assert_eq!(
        (error.code.as_str(), error.message.as_str(), error.status, error.exit),
        ("invalid_request", "a title is needed", Some(422), Exit::Refused)
    );
    assert_eq!((error.hint.as_deref(), error.request_id.as_deref()), (Some("field: title; reason: required"), Some("req-422")));

    let error = error_of(get(&url, "/b", RequestKind::Read).await);
    assert_eq!((error.code.as_str(), error.status, error.request_id.as_deref()), ("invalid_answer", Some(502), Some("req-502")));

    let error = error_of(get(&url, "/c", RequestKind::Read).await);
    assert_eq!((error.code.as_str(), error.status, error.exit), ("invalid_answer", Some(200), Exit::Failure));

    let empty = get(&url, "/d", RequestKind::Read).await.map(|answer| (answer.status, answer.body));
    assert_eq!(empty.map_err(|error| error.code), Ok((204, serde_json::Value::Null)));

    let error = error_of(get(&url, "/e", RequestKind::Read).await);
    assert_eq!((error.code.as_str(), error.exit), ("invalid_answer", Exit::Failure));
    assert!(error.message.contains("16 MiB"), "{error}");
}

/// H8: the body argument: text, `@file`, `@-`; `@` alone is `usage`; stdin is read at most 16 MiB.
#[test]
fn body_sources() {
    assert_eq!(BodySource::parse("{\"a\":1}").ok(), Some(BodySource::Text("{\"a\":1}".to_owned())));
    assert_eq!(BodySource::parse("@-").ok(), Some(BodySource::Stdin));
    assert_eq!(BodySource::parse("@data/a.json").ok(), Some(BodySource::File("data/a.json".into())));
    assert_eq!(BodySource::parse("@").map_err(|error| error.code), Err("usage".to_owned()));

    let read = |bytes: Vec<u8>| BodySource::Stdin.into_body("application/json", &mut Cursor::new(bytes));
    match read(b"[1]".to_vec()) {
        Ok(RequestBody::Bytes(bytes, kind)) => assert_eq!((bytes.as_slice(), kind), (b"[1]".as_slice(), "application/json")),
        other => panic!("stdin gives its bytes: {:?}", other.map(|_| ())),
    }
    assert_eq!(read(vec![b' '; 16 * 1024 * 1024 + 1]).map(|_| ()).map_err(|error| error.code), Err("usage".to_owned()));
}

/// H9: a file body streams to the origin with its length and type.
#[tokio::test]
async fn a_file_body_streams() {
    let dir = private_dir();
    let path = dir.path().join("upload.bin");
    let bytes: Vec<u8> = (0..200_000_u32).map(|n| u8::try_from(n % 251).unwrap()).collect();
    std::fs::write(&path, &bytes).unwrap();
    let server = FakeServer::start(Vec::new()).await;
    let client = client_of(&server.url(), None).unwrap();
    let body =
        BodySource::parse(&format!("@{}", path.display())).unwrap().into_body("application/octet-stream", &mut std::io::empty()).unwrap();

    let answer = guarded(client.stream_body(Method::POST, "/upload", &body, RequestKind::Once, HeaderMap::new())).await;
    assert_eq!(answer.map(|answer| answer.status).map_err(|error| error.code), Ok(200));
    let seen = &server.requests()[0];
    assert!(seen.body == bytes, "the server got the bytes of the file");
    assert_eq!((seen.header("content-length"), seen.header("content-type")), (Some("200000"), Some("application/octet-stream")));
}
