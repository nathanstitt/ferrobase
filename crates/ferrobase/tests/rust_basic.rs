//! The Basic verify handle of a Rust package on a real binary (plan dav-1a, Task 6, K1-K4): the route
//! `/api/fbtest/basic` of the test package gives the Basic header to `PackageContext::auth()`. The servers are
//! `ferrobase-test serve` (K1, K2, K4) and the dev session (K3: a peer that is not loopback needs a router that the test
//! calls with a peer of its own). The users are made with `ferrobase auth create-user` beside the server, and an app
//! password is made as a client makes it: sign-in, then R54.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A test waits on the ready line, on an answer, or on the
//! exit of the process. No password text goes into a failure message: each assert names a status and a code only.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;
#[path = "common/dev.rs"]
#[expect(dead_code, reason = "the harness is shared with the other tests of the dev session")]
mod dev;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use common::{PUBLIC_URL, Server, auth_json, example_copy, ferrobase_test, private_dir, start_command};
use data_encoding::BASE64;
use dev::{Harness, repo};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};
use tower::ServiceExt as _;

const TOKEN_ENV: (&str, &str) = ("FERROBASE_PKG_FBTEST_TOKEN", "t1");
const CHALLENGE: &str = r#"Basic realm="fbtest", charset="UTF-8""#;
/// The password of the users that `ferrobase auth create-user` makes here (the one of `common::token_for` too).
const PASSWORD: &str = "a long password of a test user";
const EMAIL: &str = "alice@example.test";

/// The app of the example, with `ferrobase.packages` of its `package.json` set to `["fbtest"]`.
fn fbtest_app() -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    // The example app has a `package.json`: a read error is a broken fixture, and the test fails with it.
    let text = std::fs::read_to_string(&file).unwrap_or_else(|error| panic!("the package.json of the example app: {error}"));
    let mut package: Value = serde_json::from_str(&text).unwrap();
    package["ferrobase"]["packages"] = json!(["fbtest"]);
    std::fs::write(file, package.to_string()).unwrap();
    app
}

/// A server of `ferrobase-test serve` on `app` and `data`, with `fbtest` active. `config` is the text of
/// `ferrobase.toml` (no file when it is empty).
fn start(app: &Path, data: &Path, config: &str) -> Server {
    if !config.is_empty() {
        let file = data.join("ferrobase.toml");
        std::fs::write(&file, config).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut command = ferrobase_test(&[
        "serve",
        "--app",
        app.to_str().unwrap(),
        "--data",
        data.to_str().unwrap(),
        "--port",
        "0",
        "--public-url",
        PUBLIC_URL,
    ]);
    command.env(TOKEN_ENV.0, TOKEN_ENV.1).stderr(Stdio::null());
    start_command(&mut command)
}

/// The user `EMAIL`, made beside the running server.
fn create_user(data: &Path) {
    let made = auth_json(data, &["create-user", "--email", EMAIL, "--role", "member", "--password-stdin"], &format!("{PASSWORD}\n"));
    assert_eq!(made["ok"], true, "create-user: {}", made["error"]);
}

/// The value of an `Authorization` header of Basic for `name` and `password`.
fn basic_header(name: &str, password: &str) -> String {
    format!("Basic {}", BASE64.encode(format!("{name}:{password}").as_bytes()))
}

/// What the route answered.
struct Answer {
    status: u16,
    challenge: Option<String>,
    retry_after: Option<String>,
    body: Value,
}

/// `GET /api/fbtest/basic?protocol=<protocol>` of the server `url`, with `authorization` as the header when it is given.
fn basic_get(url: &str, protocol: &str, authorization: Option<&str>) -> Answer {
    let mut request = ureq::get(&format!("{url}/api/fbtest/basic?protocol={protocol}"));
    if let Some(value) = authorization {
        request = request.set("Authorization", value);
    }
    let response = match request.call() {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("the route did not answer: {error}"),
    };
    Answer {
        status: response.status(),
        challenge: response.header("www-authenticate").map(ToString::to_string),
        retry_after: response.header("retry-after").map(ToString::to_string),
        body: serde_json::from_str(&response.into_string().unwrap()).unwrap_or(Value::Null),
    }
}

/// An app password of `EMAIL` as a client makes it (R2, then R54): its id and its text. The text is the secret: no
/// message of a test names it.
fn app_password(url: &str, name: &str) -> (String, String) {
    let signed = ureq::post(&format!("{url}/api/auth/sign-in"))
        .set("Content-Type", "application/json")
        .send_string(&json!({"name": EMAIL, "password": PASSWORD}).to_string())
        .unwrap_or_else(|_| panic!("the sign-in failed"));
    let body: Value = serde_json::from_str(&signed.into_string().unwrap()).unwrap();
    let access = body["accessToken"].as_str().expect("an access token").to_string();
    let made = ureq::post(&format!("{url}/api/auth/app-passwords"))
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {access}"))
        .send_string(&json!({"name": name}).to_string())
        .unwrap_or_else(|_| panic!("R54 refused"));
    let body: Value = serde_json::from_str(&made.into_string().unwrap()).unwrap();
    (body["id"].as_str().expect("an id").to_string(), body["password"].as_str().expect("a text").to_string())
}

/// K1: an app password that R54 made passes the route (200, `method` `app_password`, its id), the account password of the
/// user passes too, and a well formed wrong app password is 401 with the exact challenge and no body of a user.
#[test]
fn the_route_verifies_an_app_password() {
    let app = fbtest_app();
    let data = private_dir();
    let server = start(app.path(), data.path(), "");
    create_user(data.path());
    let (id, text) = app_password(&server.url, "a phone");

    let passed = basic_get(&server.url, "dav", Some(&basic_header(EMAIL, &text)));
    assert_eq!(passed.status, 200, "the app password: {}", passed.body["error"]);
    assert_eq!(passed.body["method"], "app_password");
    assert_eq!(passed.body["appPassword"], id.as_str());
    assert_eq!(passed.body["role"], "member");
    assert!(passed.body["user"].as_str().is_some_and(|user| !user.is_empty()), "the answer names the user");

    let account = basic_get(&server.url, "dav", Some(&basic_header(EMAIL, PASSWORD)));
    assert_eq!(account.status, 200, "the account password: {}", account.body["error"]);
    assert_eq!(account.body["method"], "password");
    assert_eq!(account.body["appPassword"], Value::Null);

    let wrong = basic_get(&server.url, "dav", Some(&basic_header(EMAIL, "aaaa-aaaa-aaaa-aaaa-aaaa")));
    assert_eq!(wrong.status, 401);
    assert_eq!(wrong.challenge.as_deref(), Some(CHALLENGE));
    assert!(wrong.body.get("user").is_none(), "a refusal names no user");
}

/// K2: no header, another scheme, and a Basic header that does not decode are each 401 with the challenge. The twin is K1.
#[test]
fn no_header_and_bearer_get_the_challenge() {
    let app = fbtest_app();
    let data = private_dir();
    let server = start(app.path(), data.path(), "");
    let undecodable = "Basic !!!not-base64!!!".to_string();
    let no_colon = format!("Basic {}", BASE64.encode(b"a name with no colon"));
    let cases: [(&str, Option<&str>); 4] = [
        ("no header", None),
        ("bearer", Some("Bearer x")),
        ("undecodable", Some(undecodable.as_str())),
        ("no colon", Some(no_colon.as_str())),
    ];
    for (label, authorization) in cases {
        let answer = basic_get(&server.url, "dav", authorization);
        assert_eq!(answer.status, 401, "{label}");
        assert_eq!(answer.challenge.as_deref(), Some(CHALLENGE), "{label}");
    }
}

/// K4: with `auth.throttle.accountFailures` low, wrong passwords for one name are 401 until the limit, and then the
/// answer is 429 with a `Retry-After` of more than 0 seconds; the right password of the name gets 429 too (the throttle
/// comes before the check). The twin is K1: below the limit the right password passes.
#[test]
fn the_throttle_gives_429_with_retry_after() {
    const LIMIT: usize = 3;
    let app = fbtest_app();
    let data = private_dir();
    let server = start(app.path(), data.path(), &format!("[auth.throttle]\naccountFailures = {LIMIT}\n"));
    create_user(data.path());
    let (_, text) = app_password(&server.url, "a phone");

    let wrong = basic_header(EMAIL, "aaaa-aaaa-aaaa-aaaa-aaaa");
    let mut statuses = Vec::new();
    for _ in 0..=LIMIT {
        statuses.push(basic_get(&server.url, "dav", Some(&wrong)).status);
    }
    assert!(statuses.iter().take(LIMIT).all(|status| *status == 401), "{statuses:?}");
    assert_eq!(statuses.last(), Some(&429), "{statuses:?}");

    let limited = basic_get(&server.url, "dav", Some(&wrong));
    assert_eq!(limited.status, 429);
    assert!(limited.retry_after.as_deref().and_then(|seconds| seconds.parse::<u64>().ok()).is_some_and(|seconds| seconds > 0));
    let right = basic_get(&server.url, "dav", Some(&basic_header(EMAIL, &text)));
    assert_eq!(right.status, 429, "the throttle comes before the check");
}

const FBTEST_PACKAGE_JSON: &str =
    r#"{ "name": "fixture-dev", "private": true, "version": "0.0.0", "type": "module", "ferrobase": { "packages": ["fbtest"] } }"#;

/// The count of the events `event` in the database of `data`.
fn events(data: &Path, event: &str) -> i64 {
    let database =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    database.query_row("SELECT count(*) FROM _auth_events WHERE event = ?1", [event], |row| row.get(0)).unwrap()
}

/// One request through `router` as a connection from `peer`: the status, the error code and the body.
async fn send(router: axum::Router, mut request: Request<Body>, peer: &str) -> (u16, Value) {
    request.extensions_mut().insert(ConnectInfo(format!("{peer}:50000").parse::<std::net::SocketAddr>().unwrap()));
    let response = tokio::time::timeout(HANG_GUARD, router.oneshot(request)).await.expect("no answer within the hang guard").unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// K3: from a peer that is not loopback, over plain HTTP, a Basic header is 403 `insecure_transport` before the package
/// route runs: the right password and a wrong one both leave no `basic_signin` and no `sign_in.failed` event. The twin: the
/// same two requests from loopback run the route (200 and `basic_signin`; 401 and `sign_in.failed`).
#[tokio::test]
async fn basic_over_plain_http_from_a_remote_peer_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let env_file = dir.path().join("token.env");
    std::fs::write(&env_file, "FERROBASE_PKG_FBTEST_TOKEN=t1\n").unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let fixture = repo().join("e2e/fixture-dev");
    let h = Harness::start(&fixture, &[("package.json", FBTEST_PACKAGE_JSON)], |options| {
        options.settings.auth.env_file = Some(env_file.clone());
    })
    .await;
    let data = h.data.clone();
    ferrobase_log::spawn_blocking({
        let data = data.clone();
        move || {
            common::token_for(&data, "alice");
        }
    })
    .await
    .unwrap();

    let sign_in = Request::post("/api/auth/sign-in")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"name": EMAIL, "password": PASSWORD}).to_string()))
        .unwrap();
    let (status, signed) = send(h.api.clone(), sign_in, "127.0.0.1").await;
    assert_eq!(status, 200, "the sign-in");
    let made = Request::post("/api/auth/app-passwords")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", signed["accessToken"].as_str().unwrap()))
        .body(Body::from(json!({"name": "a phone"}).to_string()))
        .unwrap();
    let (status, made) = send(h.api.clone(), made, "127.0.0.1").await;
    assert_eq!(status, 200, "R54");
    let text = made["password"].as_str().unwrap().to_string();

    let ask = |password: &str| {
        Request::get("/api/fbtest/basic?protocol=dav")
            .header(header::AUTHORIZATION, basic_header(EMAIL, password))
            .header(header::HOST, format!("127.0.0.1:{}", h.port))
            .body(Body::empty())
            .unwrap()
    };
    for password in [text.as_str(), "aaaa-aaaa-aaaa-aaaa-aaaa"] {
        let (status, body) = send(h.plain_peers_loopback.clone(), ask(password), "10.9.9.8").await;
        assert_eq!((status, body["error"]["code"].as_str()), (403, Some("insecure_transport")), "{body}");
    }
    assert_eq!((events(&data, "basic_signin"), events(&data, "sign_in.failed")), (0, 0), "the route did not run");

    // The same router as the refusals above: only the peer changes.
    let (status, body) = send(h.plain_peers_loopback.clone(), ask(&text), "127.0.0.1").await;
    assert_eq!((status, body["method"].as_str()), (200, Some("app_password")), "from loopback");
    let (status, _) = send(h.plain_peers_loopback.clone(), ask("aaaa-aaaa-aaaa-aaaa-aaaa"), "127.0.0.1").await;
    assert_eq!(status, 401, "a wrong password from loopback");
    assert_eq!((events(&data, "basic_signin"), events(&data, "sign_in.failed")), (1, 1), "the route ran for loopback");
    h.stop().await;
}
