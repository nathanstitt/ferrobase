//! Access tokens, refresh tokens and sessions (spec 7, 8, 9.4, 12.1, 15.1): the rotation, the grace time, reuse, the
//! checks of an access token, a new database id, the limits of a session, the ended-session set after a restart, and
//! the capture mailer. No test waits on real time: the server's clock is a `TestClock` that the test moves.
use std::{
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    sync::{Arc, Mutex},
    time::Duration,
};

use data_encoding::BASE64URL_NOPAD;
use ferrobase_auth::{
    mail::{CaptureMailer, Mail, MailKind, Mailer},
    test_support::{Reply, SettingsPatch, TEST_PUBLIC_URL, TestAuth},
    token::{AccessClaims, sign_access},
};
use ferrobase_data::{Clock as _, replace_database_id};
use hmac::{Hmac, Mac as _};
use serde_json::{Value, json};
use sha2::Sha256;

const REFRESH: &str = "/api/auth/refresh";
const WHOAMI: &str = "/api/auth/_test/whoami";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

/// R3 with a refresh token in the body (a native app).
async fn refresh(auth: &TestAuth, token: &str) -> Reply {
    auth.http().post(REFRESH, &json!({"refreshToken": token})).await
}

/// The test route that calls `Auth::bearer`.
async fn whoami(auth: &TestAuth, access: &str) -> Reply {
    auth.http().with_bearer(access).post(WHOAMI, &json!({})).await
}

fn refresh_token_of(reply: &Reply) -> String {
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()["refreshToken"].as_str().unwrap_or_else(|| panic!("no refreshToken: {reply:?}")).to_string()
}

/// Spec 8 and spec 28 `refresh_rotates`: refresh with A gets B; after the grace time, A gets `invalid_refresh`.
#[tokio::test]
async fn refresh_rotates() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let first = auth.sign_in(&user).await;
    assert!(first.refresh_token.starts_with("fb_rt_"), "{}", first.refresh_token);
    let reply = refresh(&auth, &first.refresh_token).await;
    let second = refresh_token_of(&reply);
    assert_ne!(second, first.refresh_token);
    let body = reply.json();
    assert_eq!(body["session"]["id"], first.session.as_str(), "the same session");
    assert_eq!(body["user"]["id"], user.id.as_str());
    let access = body["accessToken"].as_str().expect("accessToken");
    assert_eq!(whoami(&auth, access).await.status, 200, "the new access token works");
    auth.clock().advance(Duration::from_secs(31));
    let old = refresh(&auth, &first.refresh_token).await;
    assert_eq!((old.status, code(&old).as_str()), (401, "invalid_refresh"), "{old:?}");
    // A token that matches no row is `invalid_refresh` too.
    let unknown = refresh(&auth, "fb_rt_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").await;
    assert_eq!((unknown.status, code(&unknown).as_str()), (401, "invalid_refresh"));
}

/// Spec 8 and spec 28 `refresh_reuse_ends_session` (the HTTP part): after the grace time, a request with A ends the
/// session; then B is refused too, and the session's access token is `session_ended`.
#[tokio::test]
async fn refresh_reuse_ends_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let first = auth.sign_in(&user).await;
    let reply = refresh(&auth, &first.refresh_token).await;
    let second = refresh_token_of(&reply);
    let access = reply.json()["accessToken"].as_str().expect("accessToken").to_string();
    // The positive control: B works now (and gives C).
    let third = refresh_token_of(&refresh(&auth, &second).await);
    auth.clock().advance(Duration::from_secs(31));
    // B is now the previous token, after its grace time: reuse.
    let reuse = refresh(&auth, &second).await;
    assert_eq!((reuse.status, code(&reuse).as_str()), (401, "invalid_refresh"));
    let current = refresh(&auth, &third).await;
    assert_eq!((current.status, code(&current).as_str()), (401, "invalid_refresh"), "the thief's token is refused too");
    let used = whoami(&auth, &access).await;
    assert_eq!((used.status, code(&used).as_str()), (401, "session_ended"));
    // Another session of the same user is not touched.
    let other = auth.sign_in(&user).await;
    assert_eq!(whoami(&auth, &other.access_token).await.status, 200);
}

/// Spec 8 and spec 28 `refresh_grace`: A again inside 30 s gets a session. The body case gets a new token, and the
/// previous token still works in the same 30 s; the cookie case gets no new cookie.
#[tokio::test]
async fn refresh_grace() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    // The body case.
    let first = auth.sign_in(&user).await;
    let second = refresh_token_of(&refresh(&auth, &first.refresh_token).await);
    auth.clock().advance(Duration::from_secs(10));
    let again = refresh(&auth, &first.refresh_token).await;
    let third = refresh_token_of(&again);
    assert!(![first.refresh_token.as_str(), second.as_str()].contains(&third.as_str()), "a new rotation");
    auth.clock().advance(Duration::from_secs(10));
    let once_more = refresh(&auth, &first.refresh_token).await;
    refresh_token_of(&once_more);
    assert_eq!(whoami(&auth, once_more.json()["accessToken"].as_str().expect("accessToken")).await.status, 200);
    // The cookie case: a browser.
    let browser = auth.http().with_origin(TEST_PUBLIC_URL);
    let signed = browser.post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    let cookie_a = cookie_value(&signed).expect("a cookie");
    let rotated = browser.clone().with_cookie(&format!("__Host-fb_refresh={cookie_a}")).post(REFRESH, &json!({})).await;
    assert_eq!(rotated.status, 200, "{rotated:?}");
    let cookie_b = cookie_value(&rotated).expect("a new cookie");
    assert_ne!(cookie_a, cookie_b);
    auth.clock().advance(Duration::from_secs(5));
    let grace = browser.clone().with_cookie(&format!("__Host-fb_refresh={cookie_a}")).post(REFRESH, &json!({})).await;
    assert_eq!(grace.status, 200, "{grace:?}");
    assert!(grace.header("set-cookie").is_none(), "no new cookie in the grace time: {grace:?}");
    assert!(grace.json().get("refreshToken").is_none(), "a browser never gets the token in the body");
    assert_eq!(whoami(&auth, grace.json()["accessToken"].as_str().expect("accessToken")).await.status, 200);
    // The browser's current cookie still works.
    let current = browser.with_cookie(&format!("__Host-fb_refresh={cookie_b}")).post(REFRESH, &json!({})).await;
    assert_eq!(current.status, 200, "{current:?}");
}

/// The value of the refresh cookie that an answer sets.
fn cookie_value(reply: &Reply) -> Option<String> {
    let line = reply.header("set-cookie")?;
    let first = line.split(';').next()?;
    first.strip_prefix("__Host-fb_refresh=").map(str::to_string)
}

/// A JWT with a header and claims of the test's own choice, signed with the server's signing key.
fn signed_token(auth: &TestAuth, header: &Value, claims: &Value) -> String {
    let input =
        format!("{}.{}", BASE64URL_NOPAD.encode(header.to_string().as_bytes()), BASE64URL_NOPAD.encode(claims.to_string().as_bytes()));
    let signature = auth.auth().keys().sign(input.as_bytes()).1;
    format!("{input}.{}", BASE64URL_NOPAD.encode(&signature))
}

/// Spec 7.1 and spec 28 `access_token_claims` (the HTTP part): each token that another server, another algorithm or a
/// change made is `invalid_token`, and a past `exp` is `token_expired`. The positive control is a right token.
#[tokio::test]
async fn access_token_claims() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let ok = whoami(&auth, &signed.access_token).await;
    assert_eq!(ok.status, 200, "{ok:?}");
    assert_eq!(ok.json()["user"], user.id.as_str());
    assert_eq!(ok.json()["session"], signed.session.as_str());
    let keys = auth.auth().keys();
    let kid = keys.signer_kid();
    let now = auth.clock().now_ms() / 1000;
    let database_id = auth.database().database_id().expect("the id").to_string();
    let claims = |iss: &str, aud: &str, exp: i64| AccessClaims {
        iss: iss.to_string(),
        aud: aud.to_string(),
        sub: user.id.clone(),
        sid: signed.session.clone(),
        iat: now,
        exp,
    };
    // The positive control of the hand-made tokens: the right claims, signed by the server.
    let right = sign_access(keys, &claims(TEST_PUBLIC_URL, &database_id, now + 600));
    assert_eq!(whoami(&auth, &right).await.status, 200);
    let header = json!({"alg": "EdDSA", "typ": "at+jwt", "kid": kid});
    let good_claims = serde_json::to_value(claims(TEST_PUBLIC_URL, &database_id, now + 600)).expect("claims");
    // The positive control of `signed_token`: the right header text, written by the test.
    assert_eq!(whoami(&auth, &signed_token(&auth, &header, &good_claims)).await.status, 200);
    let public = keys.public_key(&kid).expect("the public key");
    let hs256 = {
        let input = format!(
            "{}.{}",
            BASE64URL_NOPAD.encode(json!({"alg": "HS256", "typ": "at+jwt", "kid": kid}).to_string().as_bytes()),
            BASE64URL_NOPAD.encode(good_claims.to_string().as_bytes())
        );
        let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(&public).expect("a key");
        mac.update(input.as_bytes());
        format!("{input}.{}", BASE64URL_NOPAD.encode(&mac.finalize().into_bytes()))
    };
    let none = format!(
        "{}.{}.",
        BASE64URL_NOPAD.encode(json!({"alg": "none", "typ": "at+jwt", "kid": kid}).to_string().as_bytes()),
        BASE64URL_NOPAD.encode(good_claims.to_string().as_bytes())
    );
    let changed = {
        let parts: Vec<&str> = signed.access_token.split('.').collect();
        let mut payload: Value = serde_json::from_slice(&BASE64URL_NOPAD.decode(parts[1].as_bytes()).expect("b64")).expect("json");
        payload["sub"] = json!(ferrobase_data::test_id("mallory"));
        format!("{}.{}.{}", parts[0], BASE64URL_NOPAD.encode(payload.to_string().as_bytes()), parts[2])
    };
    let cases: Vec<(&str, String, &str)> = vec![
        ("another aud", sign_access(keys, &claims(TEST_PUBLIC_URL, "12345", now + 600)), "invalid_token"),
        ("another iss", sign_access(keys, &claims("https://other.example.test", &database_id, now + 600)), "invalid_token"),
        ("another typ", signed_token(&auth, &json!({"alg": "EdDSA", "typ": "JWT", "kid": kid}), &good_claims), "invalid_token"),
        ("alg none", none, "invalid_token"),
        ("HS256 with the public key as the secret", hs256, "invalid_token"),
        (
            "an unknown kid",
            signed_token(&auth, &json!({"alg": "EdDSA", "typ": "at+jwt", "kid": "AAAAAAAA"}), &good_claims),
            "invalid_token",
        ),
        ("a changed payload", changed, "invalid_token"),
        ("a past exp", sign_access(keys, &claims(TEST_PUBLIC_URL, &database_id, now - 1)), "token_expired"),
        ("an exp of now (no leeway)", sign_access(keys, &claims(TEST_PUBLIC_URL, &database_id, now)), "token_expired"),
        ("not a JWT", "abc".to_string(), "invalid_token"),
        ("four parts", format!("{}.x", signed.access_token), "invalid_token"),
    ];
    assert!(!cases.is_empty());
    for (what, token, expected) in cases {
        let reply = whoami(&auth, &token).await;
        assert_eq!((reply.status, code(&reply).as_str()), (401, expected), "{what}: {reply:?}");
    }
    // The access token of a sign-in expires after `auth.accessTokenSeconds`.
    auth.clock().advance(Duration::from_secs(600));
    let expired = whoami(&auth, &signed.access_token).await;
    assert_eq!((expired.status, code(&expired).as_str()), (401, "token_expired"));
}

/// Spec 7.1 and spec 28: after `ferrobase data new-id` (a new database id) and a restart, an old access token is
/// `invalid_token` (its `aud` is the old id); the session stays, so its refresh token still works.
#[tokio::test]
async fn new_database_id_refuses_old_access_tokens() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    auth.database().with_writer(|conn| replace_database_id(conn).map(|_| ())).expect("the writer").expect("a new id");
    let auth = auth.restart().await;
    let old = whoami(&auth, &signed.access_token).await;
    assert_eq!((old.status, code(&old).as_str()), (401, "invalid_token"));
    let reply = refresh(&auth, &signed.refresh_token).await;
    refresh_token_of(&reply);
    assert_eq!(whoami(&auth, reply.json()["accessToken"].as_str().expect("accessToken")).await.status, 200);
}

/// Spec 8 and spec 28 `session_limits`: a refresh after 30 idle days, and after 180 days from the sign-in, is refused.
#[tokio::test]
async fn session_limits() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    // The idle limit; the positive control is a refresh one second before it.
    let idle = auth.sign_in(&user).await;
    auth.clock().advance(30 * DAY - Duration::from_secs(1));
    let kept = refresh_token_of(&refresh(&auth, &idle.refresh_token).await);
    auth.clock().advance(30 * DAY);
    let refused = refresh(&auth, &kept).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "invalid_refresh"), "after 30 idle days");
    // The absolute limit: a refresh each 29 days keeps the session until day 180.
    let long = auth.sign_in(&user).await;
    let mut token = long.refresh_token;
    for step in 1..=6 {
        auth.clock().advance(29 * DAY);
        token = refresh_token_of(&refresh(&auth, &token).await);
        assert!(step * 29 < 180);
    }
    auth.clock().advance(29 * DAY);
    let refused = refresh(&auth, &token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "invalid_refresh"), "after 180 days");
}

/// Spec 9.4 and spec 28 `ended_set_after_restart` (the HTTP part): a session ends, the server restarts, and the
/// session's access token is refused before its `exp`. A session that did not end still works.
#[tokio::test]
async fn ended_set_after_restart() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let ended = auth.sign_in(&user).await;
    let live = auth.sign_in(&user).await;
    let out = auth.http().with_bearer(&ended.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    let refused = whoami(&auth, &ended.access_token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "session_ended"));
    let auth = auth.restart().await;
    let refused = whoami(&auth, &ended.access_token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "session_ended"), "after the restart");
    assert_eq!(whoami(&auth, &live.access_token).await.status, 200, "the live session");
}

/// A writer for the log lines of one test.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn mail(n: usize) -> Mail {
    Mail {
        to: format!("user{n}@example.test"),
        kind: MailKind::Reset,
        subject: format!("subject {n}"),
        text: format!("text {n}"),
        link: Some(format!("https://app.example.test/reset#token=fb_reset_{n}")),
    }
}

/// Spec 15.1 and the capture mailer: a warning at start; `<data>/captured-mail.jsonl` with mode 0600 and one JSON
/// line for each mail; the last 100 mails in memory, so the 101st drops the first.
#[test]
fn capture_mailer() {
    let dir = tempfile::tempdir().expect("dir");
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt().with_writer(move || writer.clone()).with_ansi(false).finish();
    let mailer = tracing::subscriber::with_default(subscriber, || CaptureMailer::new(dir.path())).expect("a mailer");
    let logged = String::from_utf8(lines.0.lock().expect("lock").clone()).expect("text");
    assert!(logged.contains("WARN") && logged.contains("captured"), "a warning at start: {logged}");
    for n in 0..101 {
        mailer.send(mail(n)).expect("sent");
    }
    let path = dir.path().join("captured-mail.jsonl");
    let mode = std::fs::metadata(&path).expect("the file").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let text = std::fs::read_to_string(&path).expect("the file");
    let rows: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).expect("a JSON line")).collect();
    assert_eq!(rows.len(), 101);
    assert_eq!(
        rows[0],
        json!({"to": "user0@example.test", "kind": "reset", "subject": "subject 0", "text": "text 0", "link": "https://app.example.test/reset#token=fb_reset_0"})
    );
    let last = mailer.last();
    assert_eq!(last.len(), 100);
    assert_eq!(last[0].to, "user1@example.test", "the 101st mail dropped the first");
    assert_eq!(last[99].to, "user100@example.test");
    // A second mailer on the same directory appends, and the mode stays 0600.
    let again = CaptureMailer::new(dir.path()).expect("a mailer");
    again.send(mail(200)).expect("sent");
    assert_eq!(std::fs::read_to_string(&path).expect("the file").lines().count(), 102);
    // A file that another tool opened with a wider mode is made 0600 again.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("open");
    file.flush().expect("flush");
    drop(CaptureMailer::new(dir.path()).expect("a mailer"));
    assert_eq!(std::fs::metadata(&path).expect("the file").permissions().mode() & 0o777, 0o600);
}
