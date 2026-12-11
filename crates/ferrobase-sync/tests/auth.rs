//! The auth messages of protocol 6 (1c spec section 9; plan Task 13), with the `TestAuthenticator` of the test server:
//! `hello.token`, `ready.user` and `ready.auth`, the refusals and their close codes, the `token` frame, the session
//! fingerprint, and the old `userId` path behind `dev_auth`. No test waits on time.
use std::sync::Arc;

use ferrobase_data::{Hooks, HooksFactory, NoHooks};
use ferrobase_sync::{
    auth::{AuthRefusal, SessionKind},
    limits::{HubConfig, Limits},
    test_support::{Client, TestAuthenticator, TestServer, start, start_with_config, test_id},
};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 5,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

async fn serve() -> TestServer {
    start(SCHEMA, no_hooks()).await
}

async fn serve_with(config: HubConfig) -> TestServer {
    start_with_config(SCHEMA, no_hooks(), config).await
}

fn authenticator(server: &TestServer) -> &Arc<TestAuthenticator> {
    &server.authenticator
}

/// A ping, answered with a pong: the connection is open, and no other frame came before it.
async fn still_open(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await["t"], "pong", "the connection stays open");
}

/// Before a `hello` is taken, a ping gets `not_ready`: the connection is open, and no `ready` came before it.
async fn still_open_with_no_ready(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await["code"], "not_ready", "the connection stays open, with no ready");
}

/// Spec 9.2: `ready` has `user` (`{id, role}`) and `auth` (`{kind, mfa, scopes}`); `scopes` is null for a session.
#[tokio::test]
async fn hello_with_token() {
    let server = serve().await;
    let alice = test_id("alice");
    let (_client, ready) = Client::connect_with_token(server.port, &TestAuthenticator::token(&alice)).await;
    assert_eq!(ready["user"], json!({"id": alice, "role": "member"}), "{ready}");
    assert_eq!(ready["auth"], json!({"kind": "user", "mfa": false, "scopes": null}), "{ready}");
    let token = TestAuthenticator::token_with(&alice, SessionKind::Impersonation, true, "i1");
    let (_client, ready) = Client::connect_with_token(server.port, &token).await;
    assert_eq!(ready["auth"], json!({"kind": "impersonation", "mfa": true, "scopes": null}), "{ready}");
    let token = TestAuthenticator::token_with(&alice, SessionKind::ApiToken, false, "a1");
    let (_client, ready) = Client::connect_with_token(server.port, &token).await;
    assert_eq!(ready["auth"], json!({"kind": "api_token", "mfa": false, "scopes": ["read", "write"]}), "{ready}");
}

/// Spec 9.3: each refusal is an `error` with its code, then a close: `invalid_token` and `token_expired` 4002,
/// `session_ended` and `user_disabled` 4003. The positive control is the same hello with a token that passes.
#[tokio::test]
async fn hello_refusals() {
    let server = serve().await;
    let alice = test_id("alice");
    let cases = [
        (AuthRefusal::InvalidToken, "invalid_token", 4002),
        (AuthRefusal::TokenExpired, "token_expired", 4002),
        (AuthRefusal::SessionEnded, "session_ended", 4003),
        (AuthRefusal::UserDisabled, "user_disabled", 4003),
    ];
    for (n, (refusal, code, close)) in cases.into_iter().enumerate() {
        let token = TestAuthenticator::token_with(&alice, SessionKind::User, false, &format!("r{n}"));
        let (_client, ready) = Client::connect_with_token(server.port, &token).await;
        assert_eq!(ready["t"], "ready", "the positive control");
        authenticator(&server).refuse(&token, refusal);
        let (mut client, answer) = Client::hello_with_token(server.port, &token).await;
        assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some(code)), "{answer}");
        assert_eq!(client.close_code().await, Some(close), "{code}");
    }
    // The ways of the authenticator itself: a user that does not exist, an ended session, a disabled user.
    let (mut client, answer) = Client::hello_with_token(server.port, &TestAuthenticator::token(&test_id("nobody"))).await;
    assert_eq!(answer["code"], "invalid_token", "{answer}");
    assert_eq!(client.close_code().await, Some(4002));
    let (mut client, answer) = Client::hello_with_token(server.port, "not a token").await;
    assert_eq!(answer["code"], "invalid_token", "{answer}");
    assert_eq!(client.close_code().await, Some(4002));
    let ended = TestAuthenticator::token_with(&alice, SessionKind::User, false, "ended");
    authenticator(&server).end_session(&ended);
    let (mut client, answer) = Client::hello_with_token(server.port, &ended).await;
    assert_eq!(answer["code"], "session_ended", "{answer}");
    assert_eq!(client.close_code().await, Some(4003));
    let bob = test_id("bob");
    authenticator(&server).disable(&bob);
    let (mut client, answer) = Client::hello_with_token(server.port, &TestAuthenticator::token(&bob)).await;
    assert_eq!(answer["code"], "user_disabled", "{answer}");
    assert_eq!(client.close_code().await, Some(4003));
}

/// Plan Task 13: a `hello` has exactly one of `token` and `userId`. Both, or none, is `invalid_message`, and the
/// connection stays open for a right `hello`.
#[tokio::test]
async fn hello_needs_one_of_token_and_user_id() {
    let server = serve().await;
    let alice = test_id("alice");
    let token = TestAuthenticator::token(&alice);
    for hello in [
        json!({"t": "hello", "protocol": 6, "token": token, "userId": alice}),
        json!({"t": "hello", "protocol": 6}),
        json!({"t": "hello", "protocol": 6, "token": null}),
    ] {
        let mut client = Client::connect_raw(server.port).await;
        client.send(hello.clone()).await;
        let answer = client.next().await;
        assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{hello}: {answer}");
        still_open_with_no_ready(&mut client).await;
        client.send(json!({"t": "hello", "protocol": 6, "token": token})).await;
        assert_eq!(client.next().await["t"], "ready", "the positive control on the same socket");
    }
}

/// Plan Task 13 (decision P8): a hub without `dev_auth` refuses `userId` with `invalid_message`; with it the old path
/// works. A token works on both.
#[tokio::test]
async fn user_id_needs_dev_auth() {
    let alice = test_id("alice");
    let strict = serve_with(HubConfig { dev_auth: false, ..HubConfig::default() }).await;
    let mut client = Client::connect_raw(strict.port).await;
    client.send(json!({"t": "hello", "protocol": 6, "userId": alice})).await;
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{answer}");
    still_open_with_no_ready(&mut client).await;
    let (_client, ready) = Client::connect_with_token(strict.port, &TestAuthenticator::token(&alice)).await;
    assert_eq!(ready["user"]["id"], alice.as_str());
    let dev = serve_with(HubConfig { dev_auth: true, ..HubConfig::default() }).await;
    let mut client = Client::connect_raw(dev.port).await;
    client.send(json!({"t": "hello", "protocol": 6, "userId": alice})).await;
    let ready = client.next().await;
    assert_eq!((ready["t"].as_str(), ready["user"]["id"].as_str()), (Some("ready"), Some(alice.as_str())), "{ready}");
    drop(client);
    let (_client, ready) = Client::connect_with_token(dev.port, &TestAuthenticator::token(&alice)).await;
    assert_eq!(ready["t"], "ready");
}

/// Review 14, item 6: the dev path (`userId`, until Task 19 removes it) checks the format first, and its messages hold
/// none of the sent text: an id that is no ULID is `invalid_message` with a fixed message and closes with 4002; an
/// unknown ULID is `unknown_user` with a short message and no control character. The positive control is a known user.
#[tokio::test]
async fn the_dev_path_checks_the_ulid_and_escapes_its_message() {
    let dev = serve_with(HubConfig { dev_auth: true, ..HubConfig::default() }).await;
    let hello = |id: &str| json!({"t": "hello", "protocol": 6, "userId": id});
    let long = format!("x\n\u{1b}[31m{}", "y".repeat(500));
    let lower = test_id("alice").to_lowercase();
    for id in
        ["alice", lower.as_str(), long.as_str(), "01ARYZ6S41TSV4RRFFQ69G5FA", "01ARYZ6S41TSV4RRFFQ69G5FAI", "8ZZZZZZZZZZZZZZZZZZZZZZZZZ"]
    {
        let mut client = Client::connect_raw(dev.port).await;
        client.send(hello(id)).await;
        let error = client.next().await;
        assert_eq!(
            (error["code"].as_str(), error["message"].as_str()),
            (Some("invalid_message"), Some("the user id must be a ULID")),
            "{error}"
        );
        assert!(!error.to_string().contains(id), "the error holds the value: {error}");
        assert_eq!(client.read_close().await.map(|(code, _)| code), Some(4002));
    }
    let nobody = test_id("nobody");
    let mut client = Client::connect_raw(dev.port).await;
    client.send(hello(&nobody)).await;
    let error = client.next().await;
    assert_eq!(error["code"], "unknown_user", "{error}");
    let message = error["message"].as_str().expect("a message");
    assert!(!message.chars().any(char::is_control) && message.chars().count() < 120, "{message:?}");
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(4002));
    let mut client = Client::connect_raw(dev.port).await;
    client.send(hello(&test_id("alice"))).await;
    assert_eq!(client.next().await["t"], "ready");
}

/// Spec 9.2: the fingerprint has the tag `ferrobase-session-2` and the kind and the MFA state after the role. A
/// reconnect with another MFA state or another kind is not resumed; the same values are (the positive control).
#[tokio::test]
async fn fingerprint_has_kind_and_mfa() {
    let server = serve().await;
    let alice = test_id("alice");
    let first = TestAuthenticator::token_with(&alice, SessionKind::User, false, "f1");
    let (_client, ready) = Client::connect_with_token(server.port, &first).await;
    let session = ready["session"].as_str().expect("session").to_string();
    let resume = |token: String| {
        let session = session.clone();
        async move { Client::connect_with_token_resuming(server.port, &token, Some(&session)).await.1["resumed"].clone() }
    };
    assert_eq!(resume(TestAuthenticator::token_with(&alice, SessionKind::User, false, "f2")).await, true, "the same values");
    assert_eq!(resume(TestAuthenticator::token_with(&alice, SessionKind::User, true, "f3")).await, false, "another MFA state");
    assert_eq!(resume(TestAuthenticator::token_with(&alice, SessionKind::Impersonation, false, "f4")).await, false, "another kind");
    let user = ferrobase_data::User { id: alice.clone().into(), role: "member".into() };
    let plain = ferrobase_sync::server::session_fingerprint(1, "v", &user, SessionKind::User, false);
    assert_ne!(plain, ferrobase_sync::server::session_fingerprint(1, "v", &user, SessionKind::User, true));
    assert_ne!(plain, ferrobase_sync::server::session_fingerprint(1, "v", &user, SessionKind::ApiToken, false));
    assert_eq!(plain, ferrobase_sync::server::session_fingerprint(1, "v", &user, SessionKind::User, false));
}

/// Spec 9.2: the `token` frame gets a new access token of the authenticator. On the connection of an API token and
/// of an impersonation session it is `not_allowed`, and the connection stays open. It takes a token of the rate.
#[tokio::test]
async fn token_frame() {
    let limits = Limits { rate_per_second: 0, rate_burst: 3, ..Limits::default() };
    let server = serve_with(HubConfig { limits, ..HubConfig::default() }).await;
    let alice = test_id("alice");
    let (mut client, _) = Client::connect_with_token(server.port, &TestAuthenticator::token(&alice)).await;
    client.send(json!({"t": "token", "id": "t1"})).await;
    let answer = client.next().await;
    let issued = authenticator(&server).issued();
    assert_eq!(issued.len(), 1, "{issued:?}");
    assert_eq!((answer["t"].as_str(), answer["id"].as_str()), (Some("token"), Some("t1")), "{answer}");
    assert_eq!(answer["token"], issued[0].0.as_str());
    assert_eq!(answer["expiresAt"], issued[0].1);
    // The burst is 3: the hello, t1, t2; t3 is over the rate.
    client.send(json!({"t": "token", "id": "t2"})).await;
    assert_eq!(client.next().await["t"], "token");
    client.send(json!({"t": "token", "id": "t3"})).await;
    let refused = client.next().await;
    assert_eq!((refused["code"].as_str(), refused["id"].as_str()), (Some("rate_limited"), Some("t3")), "{refused}");
    for kind in [SessionKind::ApiToken, SessionKind::Impersonation] {
        let token = TestAuthenticator::token_with(&alice, kind, false, kind.as_str());
        let (mut client, _) = Client::connect_with_token(server.port, &token).await;
        client.send(json!({"t": "token", "id": "t9"})).await;
        let refused = client.next().await;
        assert_eq!(
            (refused["t"].as_str(), refused["code"].as_str(), refused["id"].as_str()),
            (Some("error"), Some("not_allowed"), Some("t9"))
        );
        still_open(&mut client).await;
    }
    assert_eq!(authenticator(&server).issued().len(), 2, "no token for a refused frame");
    // A connection of the old path (a hub with `dev_auth`) has no session to give a token for.
    let dev_server = serve_with(HubConfig { dev_auth: true, ..HubConfig::default() }).await;
    let mut dev = Client::connect_raw(dev_server.port).await;
    dev.send(json!({"t": "hello", "protocol": 6, "userId": alice})).await;
    assert_eq!(dev.next().await["t"], "ready");
    dev.send(json!({"t": "token", "id": "t4"})).await;
    assert_eq!(dev.next().await["code"], "not_allowed");
}

/// D11: the connection stays open while the session is live; the end of the `hello` token's life does not close it.
/// After the token expires, a new `hello` with it is refused, and the open connection still gets each commit.
#[tokio::test]
async fn connection_outlives_the_token() {
    let server = serve().await;
    let (alice, bob) = (test_id("alice"), test_id("bob"));
    let token = TestAuthenticator::token(&alice);
    let (mut client, _) = Client::connect_with_token(server.port, &token).await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(client.next().await["t"], "snapshot");
    authenticator(&server).refuse(&token, AuthRefusal::TokenExpired);
    let (mut again, refused) = Client::hello_with_token(server.port, &token).await;
    assert_eq!(refused["code"], "token_expired");
    assert_eq!(again.close_code().await, Some(4002));
    let mut writer = Client::connect(server.port, &bob).await;
    let insert = json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "a", "owner": bob}}]);
    assert_eq!(writer.write("w1", insert).await["ok"], true);
    let change = client.next().await;
    assert_eq!((change["t"].as_str(), change["event"].as_str()), (Some("change"), Some("insert")), "{change}");
}

/// Spec 9.2: the limit of 32 connections for each user counts each identity of the user: tokens of other sessions
/// and kinds, and the old path. The 33rd is `too_many_connections`.
#[tokio::test]
async fn per_user_limit_counts_identities() {
    let server = serve_with(HubConfig { dev_auth: true, ..HubConfig::default() }).await;
    let alice = test_id("alice");
    let kinds = [SessionKind::User, SessionKind::ApiToken, SessionKind::Impersonation];
    let mut held = Vec::new();
    for n in 0..31 {
        let token = TestAuthenticator::token_with(&alice, kinds[n % 3], n % 2 == 0, &format!("p{n}"));
        held.push(Client::connect_with_token(server.port, &token).await.0);
    }
    let mut old_path = Client::connect_raw(server.port).await;
    old_path.send(json!({"t": "hello", "protocol": 6, "userId": alice})).await;
    assert_eq!(old_path.next().await["t"], "ready");
    held.push(old_path);
    assert_eq!(server.hub.user_connections(&alice.clone().into()), 32);
    let (mut refused, answer) =
        Client::hello_with_token(server.port, &TestAuthenticator::token_with(&alice, SessionKind::User, false, "p32")).await;
    assert_eq!(answer["code"], "too_many_connections", "{answer}");
    assert_eq!(refused.close_code().await, Some(1013));
    let (_bob, ready) = Client::connect_with_token(server.port, &TestAuthenticator::token(&test_id("bob"))).await;
    assert_eq!(ready["t"], "ready", "another user is not counted");
    let answer: Value = ready;
    assert_eq!(answer["user"]["id"], test_id("bob").as_str());
}

/// The files of `dir` and of its directories, in order.
fn files_below(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    entries.sort();
    entries.into_iter().flat_map(|path| if path.is_dir() { files_below(&path) } else { vec![path] }).collect()
}

/// Plan Task 14: each test of the sync crate connects with a token. Only this file sends the key `userId`: the
/// refusals of `hello_needs_one_of_token_and_user_id`, and the dev path on a hub with `dev_auth` in
/// `user_id_needs_dev_auth`, `token_frame` and `per_user_limit_counts_identities`.
#[test]
fn no_test_sends_user_id() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut read = files_below(&root.join("tests"));
    read.push(root.join("src/test_support.rs"));
    assert!(read.len() > 1, "the test read no file: {read:?}");
    let key = ["\"", "userId", "\""].concat();
    let with_key: Vec<String> = read
        .iter()
        .filter(|path| String::from_utf8_lossy(&std::fs::read(path).unwrap()).contains(&key))
        .map(|path| path.strip_prefix(root).unwrap_or(path).display().to_string())
        .collect();
    assert_eq!(with_key, vec!["tests/auth.rs".to_string()], "the files that send {key}");
}
