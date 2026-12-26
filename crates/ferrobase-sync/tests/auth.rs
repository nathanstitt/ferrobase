//! The auth messages of protocol 6 (1c spec section 9; plan Task 13), with the `TestAuthenticator` of the test server:
//! `hello.token`, `ready.user` and `ready.auth`, the refusals and their close codes, the `token` frame, the session
//! fingerprint, and the refusal of `userId` (plan Task 19). No test waits on time.
use std::sync::Arc;

use ferrobase_data::{SessionKindValue, SessionValues, User, UserId};
use ferrobase_sync::{
    auth::{AuthRefusal, CLOSE_SESSION_ENDED, SessionKind, Sockets},
    limits::{HubConfig, Limits},
    test_support::{Client, TestAuthenticator, TestServer, start, start_with_config, start_with_schema_version, test_id},
};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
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

async fn serve() -> TestServer {
    start(SCHEMA).await
}

async fn serve_with(config: HubConfig) -> TestServer {
    start_with_config(SCHEMA, config).await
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
    assert_eq!(ready["auth"], json!({"kind": "user", "mfa": false, "scopes": null, "package": null, "reason": null}), "{ready}");
    let token = TestAuthenticator::token_with(&alice, SessionKind::Impersonation, true, "i1");
    let (_client, ready) = Client::connect_with_token(server.port, &token).await;
    // The token says that the session proved a second factor; `ready` shows what the rules see: false for
    // impersonation (spec 22a, the ruling after Task 30).
    let none = |kind: &str, mfa: bool, scopes: Value| json!({"kind": kind, "mfa": mfa, "scopes": scopes, "package": null, "reason": null});
    assert_eq!(ready["auth"], none("impersonation", false, Value::Null), "{ready}");
    let token = TestAuthenticator::token_with(&alice, SessionKind::User, true, "u1");
    let (_client, ready) = Client::connect_with_token(server.port, &token).await;
    assert_eq!(ready["auth"], none("user", true, Value::Null), "the positive control: {ready}");
    let token = TestAuthenticator::token_with(&alice, SessionKind::ApiToken, false, "a1");
    let (_client, ready) = Client::connect_with_token(server.port, &token).await;
    assert_eq!(ready["auth"], none("api_token", false, json!(["read", "write"])), "{ready}");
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

/// Spec 9.2 (plan Task 19): a `hello` takes a token only. `userId` with no token, `userId` with a token, no token, and a
/// null token are each `invalid_message`, and the connection stays open: the positive control is a `hello` with the
/// token on the same socket.
#[tokio::test]
async fn hello_needs_token() {
    let server = serve().await;
    let alice = test_id("alice");
    let token = TestAuthenticator::token(&alice);
    for hello in [
        json!({"t": "hello", "protocol": 9, "userId": alice}),
        json!({"t": "hello", "protocol": 9, "token": token, "userId": alice}),
        json!({"t": "hello", "protocol": 9}),
        json!({"t": "hello", "protocol": 9, "token": null}),
    ] {
        let mut client = Client::connect_raw(server.port).await;
        client.send(hello.clone()).await;
        let answer = client.next().await;
        assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{hello}: {answer}");
        still_open_with_no_ready(&mut client).await;
        client.send(json!({"t": "hello", "protocol": 9, "token": token})).await;
        assert_eq!(client.next().await["t"], "ready", "the positive control on the same socket");
    }
}

/// Spec 9.2: the fingerprint has the tag `ferrobase-session-3` and the kind and the MFA state after the role. A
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
    let user = ferrobase_data::test_user(alice.clone(), "member");
    let plain = ferrobase_sync::server::session_fingerprint(1, "v", &user, SessionKind::User, false);
    assert_ne!(plain, ferrobase_sync::server::session_fingerprint(1, "v", &user, SessionKind::User, true));
    assert_ne!(plain, ferrobase_sync::server::session_fingerprint(1, "v", &user, SessionKind::ApiToken, false));
    assert_eq!(plain, ferrobase_sync::server::session_fingerprint(1, "v", &user, SessionKind::User, false));
}

/// The package-sessions plan, Task 1: the fingerprint holds the package and the reason of a package session, so two
/// sessions that differ only in the reason (or the package) do not resume each other. The socket part: the hub keeps
/// the package and the reason of the identity.
#[tokio::test]
async fn the_fingerprint_holds_package_and_reason() {
    let alice = test_id("alice");
    let of = |package: &str, reason: &str| User {
        id: alice.clone().into(),
        role: "member".into(),
        session: SessionValues { kind: SessionKindValue::Package, mfa: false, package: Some(package.into()), reason: Some(reason.into()) },
    };
    let print = |user: &User| ferrobase_sync::server::session_fingerprint(1, "v", user, SessionKind::Package, false);
    let base = print(&of("demo", "demo visit"));
    assert_eq!(base, print(&of("demo", "demo visit")), "the positive control: the same values");
    assert_ne!(base, print(&of("demo", "another visit")), "another reason");
    assert_ne!(base, print(&of("other", "demo visit")), "another package");
    let server = start_with_schema_version(SCHEMA, "v").await;
    let first = TestAuthenticator::package_token(&alice, "demo", "demo visit", "p1");
    let (_client, ready) = Client::connect_with_token(server.port, &first).await;
    assert_eq!(ready["auth"]["kind"], "package", "{ready}");
    let session = ready["session"].as_str().expect("session").to_string();
    let database_id = server.database.database_id().expect("the id");
    let wanted = ferrobase_sync::server::session_fingerprint(database_id, "v", &of("demo", "demo visit"), SessionKind::Package, false);
    assert_eq!(session, wanted, "the hub keeps the package and the reason of the identity");
    let resume = |token: String| {
        let session = session.clone();
        async move { Client::connect_with_token_resuming(server.port, &token, Some(&session)).await.1["resumed"].clone() }
    };
    assert_eq!(resume(TestAuthenticator::package_token(&alice, "demo", "demo visit", "p2")).await, true, "the same values");
    assert_eq!(resume(TestAuthenticator::package_token(&alice, "demo", "another visit", "p3")).await, false, "another reason");
}

/// The package-sessions plan, Task 10 (ruling R4): `ready.auth` of a package session has the kind `package`, the
/// package and the reason; of a user session, both are null (present, not absent).
#[tokio::test]
async fn ready_auth_has_package_and_reason() {
    let server = serve().await;
    let alice = test_id("alice");
    let token = TestAuthenticator::package_token(&alice, "demo", "demo visit", "p1");
    let (_client, ready) = Client::connect_with_token(server.port, &token).await;
    assert_eq!(
        ready["auth"],
        json!({"kind": "package", "mfa": false, "scopes": null, "package": "demo", "reason": "demo visit"}),
        "{ready}"
    );
    let (_client, ready) = Client::connect_with_token(server.port, &TestAuthenticator::token(&alice)).await;
    assert_eq!(ready["auth"], json!({"kind": "user", "mfa": false, "scopes": null, "package": null, "reason": null}), "{ready}");
}

/// The package-sessions plan, Task 1: `SessionKind::parse` knows the four kinds by their exact text, and no other text.
#[test]
fn session_kind_parse_is_closed() {
    for kind in [SessionKind::User, SessionKind::ApiToken, SessionKind::Impersonation, SessionKind::Package] {
        assert_eq!(SessionKind::parse(kind.as_str()), Some(kind), "{}", kind.as_str());
    }
    let names = ["user", "api_token", "impersonation", "package"].map(SessionKind::parse);
    assert_eq!(names, [Some(SessionKind::User), Some(SessionKind::ApiToken), Some(SessionKind::Impersonation), Some(SessionKind::Package)]);
    for text in ["server", "", "User", "package ", "bogus"] {
        assert_eq!(SessionKind::parse(text), None, "{text:?}");
    }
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
}

/// A turn after a revoke fails closed but keeps an auth refusal with a frame id: it tells the client why it closes.
/// Held step: the turn of a `token` frame that the authenticator refuses (`invalid_token`) waits at its close check; the
/// user ends. The client gets the `error` of the frame, then the hub's close 4003 (not the 4002 of the refusal).
#[tokio::test]
async fn a_turn_after_a_revoke_keeps_an_auth_refusal_of_a_frame() {
    let server = serve().await;
    let alice = test_id("alice");
    let token = TestAuthenticator::token(&alice);
    let (mut client, _) = Client::connect_with_token(server.port, &token).await;
    let gate = server.hub.hold_turn_sends().await;
    authenticator(&server).refuse(&token, AuthRefusal::InvalidToken);
    client.send(json!({"t": "token", "id": "t1"})).await;
    server.hub.until("the token turn at the close check", |hub| hub.turns_at_send() == 1).await;
    Sockets::end_user(server.hub.as_ref(), &UserId::from(alice));
    drop(gate);
    let refused = client.next().await;
    assert_eq!(
        (refused["t"].as_str(), refused["code"].as_str(), refused["id"].as_str()),
        (Some("error"), Some("invalid_token"), Some("t1")),
        "{refused}"
    );
    assert_eq!(client.close_code().await, Some(CLOSE_SESSION_ENDED));
}

/// The twin of [`a_turn_after_a_revoke_keeps_an_auth_refusal_of_a_frame`]: an `error` with a frame id that is not an
/// auth refusal (a `sub` of a collection that does not exist) is dropped after a revoke. The client gets only the close.
#[tokio::test]
async fn a_turn_after_a_revoke_drops_an_error_that_is_not_an_auth_refusal() {
    let server = serve().await;
    let alice = test_id("alice");
    let (mut client, _) = Client::connect_with_token(server.port, &TestAuthenticator::token(&alice)).await;
    let gate = server.hub.hold_turn_sends().await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/nothing", "where": null})).await;
    server.hub.until("the sub turn at the close check", |hub| hub.turns_at_send() == 1).await;
    Sockets::end_user(server.hub.as_ref(), &UserId::from(alice));
    drop(gate);
    let first = client.next_or_close().await;
    assert_eq!(first, Err(Some(CLOSE_SESSION_ENDED)), "{first:?}");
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
/// and kinds. The 33rd is `too_many_connections`.
#[tokio::test]
async fn per_user_limit_counts_identities() {
    let server = serve().await;
    let alice = test_id("alice");
    let kinds = [SessionKind::User, SessionKind::ApiToken, SessionKind::Impersonation];
    let mut held = Vec::new();
    for n in 0..32 {
        let token = TestAuthenticator::token_with(&alice, kinds[n % 3], n % 2 == 0, &format!("p{n}"));
        held.push(Client::connect_with_token(server.port, &token).await.0);
    }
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
/// refusals of `hello_needs_token`.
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
