//! The socket with real tokens (1c spec sections 7.1, 9 and 28; plan Task 13): a `hello` with an access token of a
//! sign-in, the refusals of bad tokens, of an ended session and of a disabled user, the `token` frame, and no sign-in
//! by the refresh cookie. No test waits on real time: the server's clock is a `TestClock`.
use data_encoding::BASE64URL_NOPAD;
use ferrobase_auth::{
    AuthAuthenticator,
    test_support::{SettingsPatch, TEST_PUBLIC_URL, TestAuth},
    token::{AccessClaims, sign_access},
};
use ferrobase_data::{Clock as _, WriteError};
use ferrobase_sync::{
    auth::{AuthRefusal, Authenticator as _, Binding},
    test_support::{Client, HANG_GUARD},
};
use serde_json::{Value, json};

/// The positive control: `ready` comes, with the user, the role and the kind of the session.
fn assert_ready(answer: &Value, user: &str) {
    assert_eq!(answer["t"], "ready", "{answer}");
    assert_eq!(answer["user"], json!({"id": user, "role": "member"}), "{answer}");
    assert_eq!(answer["auth"], json!({"kind": "user", "mfa": false, "scopes": null, "package": null, "reason": null}), "{answer}");
}

/// The refusal of a `hello`: the `error` with `code`, then the close with `close`.
async fn assert_refused(mut client: Client, answer: &Value, code: &str, close: u16) {
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some(code)), "{answer}");
    assert_eq!(client.close_code().await, Some(close), "{code}");
}

/// Spec 9.2 and plan Task 13: the access token of a sign-in opens a socket. It is the positive control of each test
/// below.
#[tokio::test]
async fn hello_with_a_real_access_token() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (_client, answer) = auth.socket(&signed.access_token).await;
    assert_ready(&answer, &user.id);
}

/// Spec 28 `access_token_claims`, the `hello` part: each token of another server, another algorithm or a change is
/// `invalid_token` and closes with 4002; a past `exp` is `token_expired` and closes with 4002.
#[tokio::test]
async fn access_token_claims() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let keys = auth.auth().keys();
    let now = auth.clock().now_ms() / 1000;
    let database_id = auth.database().database_id().expect("the id").to_string();
    let claims = |iss: &str, aud: &str, exp: i64| AccessClaims {
        iss: iss.to_string(),
        aud: aud.to_string(),
        sub: user.id.clone(),
        sid: signed.session.clone(),
        generation: 0,
        knd: "user".to_string(),
        iat: now,
        exp,
    };
    let right = sign_access(keys, &claims(TEST_PUBLIC_URL, &database_id, now + 600));
    assert_ready(&auth.socket(&right).await.1, &user.id);
    let changed = {
        let parts: Vec<&str> = signed.access_token.split('.').collect();
        let mut payload: Value = serde_json::from_slice(&BASE64URL_NOPAD.decode(parts[1].as_bytes()).expect("b64")).expect("json");
        payload["sub"] = json!(ferrobase_data::test_id("mallory"));
        format!("{}.{}.{}", parts[0], BASE64URL_NOPAD.encode(payload.to_string().as_bytes()), parts[2])
    };
    let none = {
        let parts: Vec<&str> = signed.access_token.split('.').collect();
        let header = json!({"alg": "none", "typ": "at+jwt", "kid": keys.signer_kid()});
        format!("{}.{}.", BASE64URL_NOPAD.encode(header.to_string().as_bytes()), parts[1])
    };
    let cases: Vec<(&str, String, &str)> = vec![
        ("another aud", sign_access(keys, &claims(TEST_PUBLIC_URL, "12345", now + 600)), "invalid_token"),
        ("another iss", sign_access(keys, &claims("https://other.example.test", &database_id, now + 600)), "invalid_token"),
        ("alg none", none, "invalid_token"),
        ("a changed payload", changed, "invalid_token"),
        ("not a JWT", "abc".to_string(), "invalid_token"),
        (
            "a user that does not exist",
            {
                let mut other = claims(TEST_PUBLIC_URL, &database_id, now + 600);
                other.sub = ferrobase_data::test_id("nobody");
                sign_access(keys, &other)
            },
            "invalid_token",
        ),
        (
            "a past exp",
            sign_access(keys, &AccessClaims { iat: now - 600, ..claims(TEST_PUBLIC_URL, &database_id, now - 1) }),
            "token_expired",
        ),
    ];
    assert!(!cases.is_empty());
    for (what, token, code) in cases {
        let (client, answer) = auth.socket(&token).await;
        assert_eq!(answer["code"], code, "{what}: {answer}");
        assert_refused(client, &answer, code, 4002).await;
    }
}

/// Spec 9.3: the `hello` of a session that ended (R4, sign-out) is `session_ended`, and closes with 4003.
#[tokio::test]
async fn hello_for_an_ended_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    assert_ready(&auth.socket(&signed.access_token).await.1, &user.id);
    let out = auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    let (client, answer) = auth.socket(&signed.access_token).await;
    assert_refused(client, &answer, "session_ended", 4003).await;
}

/// Sets `column` of the session row `session` to `value` (a system write, as the probe of review 13 did), so a session
/// is at a limit with no move of the clock: the hourly trim does not run.
fn set_session(auth: &TestAuth, session: &str, column: &str, value: i64) {
    let sql = match column {
        "expires_at" => "UPDATE _sessions SET expires_at = ?1 WHERE id = ?2",
        "last_used_at" => "UPDATE _sessions SET last_used_at = ?1 WHERE id = ?2",
        other => panic!("no column {other}"),
    };
    let session = session.to_string();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute(sql, rusqlite::params![value, session])?;
            Ok::<(), WriteError>(())
        })
        .expect("a write of the session row");
}

/// Review 13, item 1 (spec 8): a session at its absolute limit is ended for `hello` and for the `token` frame, as for
/// refresh: `session_ended` and close 4003, before the trim ends the row. The positive control is the same socket and
/// session before the limit.
#[tokio::test]
async fn hello_and_token_frame_refuse_a_session_at_its_absolute_limit() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (mut client, answer) = auth.socket(&signed.access_token).await;
    assert_ready(&answer, &user.id);
    client.send(json!({"t": "token", "id": "t1"})).await;
    assert_eq!(client.next().await["t"], "token", "the positive control");
    set_session(&auth, &signed.session, "expires_at", auth.clock().now_ms());
    client.send(json!({"t": "token", "id": "t2"})).await;
    let refused = client.next().await;
    assert_eq!((refused["code"].as_str(), refused["id"].as_str()), (Some("session_ended"), Some("t2")), "{refused}");
    assert_eq!(client.close_code().await, Some(4003));
    let (client, answer) = auth.socket(&signed.access_token).await;
    assert_refused(client, &answer, "session_ended", 4003).await;
}

/// Review 13, item 1 (spec 8): a session at its idle limit is ended for `hello` and for the `token` frame, as for
/// refresh, and a refused frame does not count as a use: a later `hello` is refused too.
#[tokio::test]
async fn hello_and_token_frame_refuse_a_session_at_its_idle_limit() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (mut client, answer) = auth.socket(&signed.access_token).await;
    assert_ready(&answer, &user.id);
    client.send(json!({"t": "token", "id": "t1"})).await;
    assert_eq!(client.next().await["t"], "token", "the positive control");
    // The uses that the timer has not written yet go to the row first, so the row's value is the last use.
    auth.auth().flush_last_used().expect("a flush");
    let idle_ms = i64::from(auth.auth().settings().session_idle_days) * 24 * 60 * 60 * 1000;
    set_session(&auth, &signed.session, "last_used_at", auth.clock().now_ms() - idle_ms);
    client.send(json!({"t": "token", "id": "t2"})).await;
    let refused = client.next().await;
    assert_eq!((refused["code"].as_str(), refused["id"].as_str()), (Some("session_ended"), Some("t2")), "{refused}");
    assert_eq!(client.close_code().await, Some(4003));
    let (client, answer) = auth.socket(&signed.access_token).await;
    assert_refused(client, &answer, "session_ended", 4003).await;
}

/// The `ended_reason` of the session `id`.
fn ended_reason(auth: &TestAuth, id: &str) -> Option<String> {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT ended_reason FROM _sessions WHERE id = ?1", [id], |row| row.get(0)))
        .expect("the session")
}

/// Review 14, item 3: a `hello` or a `token` frame refused at a limit ends the session row as refresh does (the reason
/// and the event `session.expired`), so a later clock step back does not bring the session back.
#[tokio::test]
async fn a_refusal_at_a_limit_ends_the_row() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    // The absolute limit, by a `hello`.
    let signed = auth.sign_in(&user).await;
    let now = auth.clock().now_ms();
    set_session(&auth, &signed.session, "expires_at", now);
    let (client, answer) = auth.socket(&signed.access_token).await;
    assert_refused(client, &answer, "session_ended", 4003).await;
    assert_eq!(ended_reason(&auth, &signed.session).as_deref(), Some("absolute"));
    auth.clock().set(now - 1000);
    let (client, answer) = auth.socket(&signed.access_token).await;
    assert_refused(client, &answer, "session_ended", 4003).await;
    auth.clock().set(now);
    // The idle limit, by a `token` frame.
    let idle = auth.sign_in(&user).await;
    let (mut client, answer) = auth.socket(&idle.access_token).await;
    assert_ready(&answer, &user.id);
    auth.auth().flush_last_used().expect("a flush");
    let idle_ms = i64::from(auth.auth().settings().session_idle_days) * 24 * 60 * 60 * 1000;
    set_session(&auth, &idle.session, "last_used_at", now - idle_ms);
    client.send(json!({"t": "token", "id": "t1"})).await;
    assert_eq!(client.next().await["code"], "session_ended");
    assert_eq!(client.close_code().await, Some(4003));
    assert_eq!(ended_reason(&auth, &idle.session).as_deref(), Some("idle"));
    let expired: Vec<_> = auth.events().into_iter().filter(|event| event.event == "session.expired").collect();
    assert_eq!(expired.len(), 2, "{expired:?}");
}

/// Spec 9.3 and 29a: a disable ends the user's sessions. The user is disabled by a system write with no auth function;
/// the commit reaches auth (plan Task 15, ruling R-c), which ends the session and closes its open socket with 4003. A
/// new `hello` with the token is then `session_ended`, and closes with 4003.
#[tokio::test]
async fn hello_for_a_disabled_user() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (mut open, ready) = auth.socket(&signed.access_token).await;
    assert_ready(&ready, &user.id);
    let id = user.id.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET disabled = 1 WHERE id = ?1", [&id])?;
            Ok::<(), WriteError>(())
        })
        .expect("a disable");
    auth.user_changes_settled().await;
    assert_eq!(open.close_before_pong().await, Some(4003), "the open socket closes");
    let (client, answer) = auth.socket(&signed.access_token).await;
    assert_refused(client, &answer, "session_ended", 4003).await;
}

/// The `gen` claim of `access`, read from its middle part.
fn generation_of(access: &str) -> Option<i64> {
    let claims = access.split('.').nth(1).expect("the claims part");
    let claims: Value = serde_json::from_slice(&BASE64URL_NOPAD.decode(claims.as_bytes()).expect("b64")).expect("json");
    claims["gen"].as_i64()
}

/// G114 (spec 4.1, test 23): the token of a `token` frame has the generation of the token that bound the socket, never
/// the generation of the row, so a socket that proved only one pair cannot prove a later one.
#[tokio::test]
async fn token_frame_keeps_socket_generation() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let first = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(first.status, 200, "{first:?}");
    let access = first.json()["accessToken"].as_str().expect("accessToken").to_string();
    let (mut client, answer) = auth.socket(&access).await;
    assert_ready(&answer, &user.id);
    let second = auth.http().post("/api/auth/refresh", &json!({"refreshToken": first.json()["refreshToken"]})).await;
    assert_eq!(second.status, 200, "{second:?}");
    let session = signed.session.clone();
    let generation: i64 = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT generation FROM _sessions WHERE id = ?1", [session], |row| row.get(0)))
        .expect("the session row");
    assert_eq!(generation, 2);
    client.send(json!({"t": "token", "id": "t1"})).await;
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["id"].as_str()), (Some("token"), Some("t1")), "{answer}");
    assert_eq!(generation_of(answer["token"].as_str().expect("a token")), Some(1));
}

/// R3 with the refresh token `token`: the new pair, as (refresh, access).
async fn refreshed(auth: &TestAuth, token: &str) -> (String, String) {
    let reply = auth.http().post("/api/auth/refresh", &json!({"refreshToken": token})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    let text = |key: &str| body[key].as_str().unwrap_or_else(|| panic!("no {key}: {body}")).to_string();
    (text("refreshToken"), text("accessToken"))
}

/// Two candidates of the anchor `anchor`: the one of a rotation, and the one of a reissue after the grace time.
async fn two_candidates(auth: &TestAuth, anchor: &str) -> [(String, String); 2] {
    let b = refreshed(auth, anchor).await;
    auth.clock().advance(std::time::Duration::from_secs(61));
    [b, refreshed(auth, anchor).await]
}

/// Waits until one more confirmation write was attempted.
async fn attempted(attempts: &mut tokio::sync::watch::Receiver<u64>) {
    tokio::time::timeout(HANG_GUARD, attempts.changed()).await.expect("a confirmation write is attempted").expect("the service runs");
}

/// A socket of `access` whose own confirmation write failed, so its pair stays a candidate.
async fn socket_of_a_candidate(auth: &TestAuth, access: &str, user: &str) -> Client {
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    auth.auth().fail_next_confirmation();
    let (client, answer) = auth.socket(access).await;
    assert_ready(&answer, user);
    attempted(&mut attempts).await;
    client
}

/// The binding of a socket that the access token `access` of `session` opened.
fn binding_of(session: &str, access: &str) -> Binding {
    Binding::Session { id: session.to_string(), generation: generation_of(access).expect("gen") }
}

/// G114 test 23 (R2): a socket whose pair becomes dead closes with 4002, by a confirmation of an access use and by one of
/// a refresh. The socket of the winner stays open.
#[tokio::test]
async fn a_socket_of_a_dead_pair_closes() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    for by_refresh in [false, true] {
        let signed = auth.sign_in(&user).await;
        let [b, c] = two_candidates(&auth, &signed.refresh_token).await;
        let mut loser = socket_of_a_candidate(&auth, &c.1, &user.id).await;
        let mut winner = socket_of_a_candidate(&auth, &b.1, &user.id).await;
        if by_refresh {
            refreshed(&auth, &b.0).await;
        } else {
            let me = auth.http().with_bearer(&b.1).get("/api/auth/me").await;
            assert_eq!(me.status, 200, "{me:?}");
        }
        assert_eq!(loser.close_code().await, Some(4002), "by a refresh: {by_refresh}");
        winner.send(json!({"t": "ping"})).await;
        assert_eq!(winner.next().await["t"], "pong", "by a refresh: {by_refresh}");
    }
}

/// G114 test 23: the `token` frame checks the generation in its write, so it never signs a dead one.
#[tokio::test]
async fn token_frame_refuses_dead_generation() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let [b, c] = two_candidates(&auth, &signed.refresh_token).await;
    refreshed(&auth, &b.0).await;
    let authenticator = AuthAuthenticator::new(auth.auth().clone());
    let (token, _) = authenticator.access_token(&binding_of(&signed.session, &b.1)).expect("the positive control");
    assert_eq!(generation_of(&token), generation_of(&b.1));
    assert_eq!(authenticator.access_token(&binding_of(&signed.session, &c.1)), Err(AuthRefusal::InvalidToken));
}

/// G114 R4: the `token` frame is a use of the pair too, so it confirms a candidate whose confirmation failed before.
#[tokio::test]
async fn token_frame_confirms_a_candidate() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (_, access) = refreshed(&auth, &signed.refresh_token).await;
    let mut client = socket_of_a_candidate(&auth, &access, &user.id).await;
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    client.send(json!({"t": "token", "id": "t1"})).await;
    assert_eq!(client.next().await["t"], "token");
    attempted(&mut attempts).await;
    let session = signed.session.clone();
    let anchor: Option<i64> = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT anchor_generation FROM _sessions WHERE id = ?1", [session], |row| row.get(0)))
        .expect("the session row");
    assert_eq!(anchor, None);
}

/// G114 test 24 (M2): a `token` frame token of a candidate, made late, is refused until its `exp` once another candidate
/// wins: the dead row lives at least as long.
#[tokio::test]
async fn dead_row_until_covers_frame_tokens() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let [b, c] = two_candidates(&auth, &signed.refresh_token).await;
    auth.clock().advance(std::time::Duration::from_secs(300));
    let authenticator = AuthAuthenticator::new(auth.auth().clone());
    let mut attempts = auth.auth().confirmation_attempts_for_tests();
    auth.auth().fail_next_confirmation();
    let (late, expires_at) = authenticator.access_token(&binding_of(&signed.session, &c.1)).expect("C is a candidate");
    attempted(&mut attempts).await;
    assert!(authenticator.authenticate(&b.1).is_ok());
    attempted(&mut attempts).await;
    let session = signed.session.clone();
    let until: i64 = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT until FROM _session_dead_pairs WHERE session = ?1", [session], |row| row.get(0)))
        .expect("the dead row");
    assert!(until >= expires_at, "{until} < {expires_at}");
    auth.clock().set(expires_at - 1000);
    auth.auth().trim().expect("a trim");
    assert_eq!(authenticator.authenticate(&late).map(|identity| identity.binding), Err(AuthRefusal::InvalidToken));
    let me = auth.http().with_bearer(&late).get("/api/auth/me").await;
    assert_eq!(me.status, 401, "{me:?}");
}

/// Spec 9.2 (D11): the `token` frame gives a new access token of the session, which passes `GET /me`. It does not
/// rotate: the refresh token of the sign-in still works. It raises `tokens_until` (plan Correction 18). On an
/// impersonation session it is `not_allowed`, and the connection stays open.
#[tokio::test]
async fn token_frame_gives_a_valid_token() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (mut client, answer) = auth.socket(&signed.access_token).await;
    assert_ready(&answer, &user.id);
    auth.clock().advance(std::time::Duration::from_secs(60));
    client.send(json!({"t": "token", "id": "t1"})).await;
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["id"].as_str()), (Some("token"), Some("t1")), "{answer}");
    let token = answer["token"].as_str().expect("a token").to_string();
    assert_ne!(token, signed.access_token);
    let expires_at = answer["expiresAt"].as_i64().expect("expiresAt");
    assert_eq!(expires_at, (auth.clock().now_ms() / 1000 + 600) * 1000, "the life of an access token");
    let me = auth.http().with_bearer(&token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "{me:?}");
    assert_eq!(me.json()["user"]["id"], user.id.as_str());
    let session = signed.session.clone();
    let tokens_until: i64 = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT tokens_until FROM _sessions WHERE id = ?1", [session], |row| row.get(0)))
        .expect("the session row");
    assert!(tokens_until >= expires_at, "tokens_until {tokens_until} < {expires_at}");
    let refreshed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(refreshed.status, 200, "the token frame did not rotate the refresh token: {refreshed:?}");
    let target = auth.make_user("member").await;
    let actor = auth.make_superuser().await;
    let acting = auth.impersonation_session(&target, &actor).await;
    let (mut client, answer) = auth.socket(&acting.access_token).await;
    assert_eq!(answer["auth"]["kind"], "impersonation", "{answer}");
    client.send(json!({"t": "token", "id": "t2"})).await;
    let refused = client.next().await;
    assert_eq!((refused["code"].as_str(), refused["id"].as_str()), (Some("not_allowed"), Some("t2")), "{refused}");
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await["t"], "pong");
}

/// D10 and spec 7.2: a socket never signs in by a cookie. An upgrade with a valid refresh cookie and a `hello` with
/// no token gets `invalid_message` and no `ready`; the same upgrade with the token in `hello` gets `ready`.
#[tokio::test]
async fn socket_ignores_cookie() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let browser = auth.http().with_origin(TEST_PUBLIC_URL);
    let signed = browser.post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    let line = signed.header("set-cookie").expect("a cookie");
    let cookie = line.split(';').next().expect("the pair").to_string();
    assert!(cookie.starts_with("__Host-fb_refresh="), "{cookie}");
    let access = signed.json()["accessToken"].as_str().expect("accessToken").to_string();
    let headers = [("Cookie", cookie.as_str())];
    let mut client = Client::connect_raw_with_headers(auth.port(), &headers).await;
    client.send(json!({"t": "hello", "protocol": 9})).await;
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{answer}");
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await["code"], "not_ready", "no ready came");
    let mut client = Client::connect_raw_with_headers(auth.port(), &headers).await;
    client.send(json!({"t": "hello", "protocol": 9, "token": access})).await;
    assert_ready(&client.next().await, &user.id);
}
