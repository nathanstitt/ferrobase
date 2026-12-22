//! Sign-in (R2), the config route (R1) and sign-out (R4): one answer for each failure, one hash for each case, the
//! class A limits by account and by address, `X-Forwarded-For` behind a trusted proxy only, a disabled user, the
//! rehash, the username setting and the normal form of a name (spec 5.3, 12.1, 13, 14).
use std::time::Duration;

use argon2::{Algorithm, Argon2, Params, PasswordHasher, Version};
use ferrobase_auth::test_support::{NewTestUser, Reply, SettingsPatch, TEST_PUBLIC_URL, TestAuth};
use ferrobase_data::{Origin, SqlValue, test_id};
use serde_json::{Value, json};

const SIGN_IN: &str = "/api/auth/sign-in";
const SIGN_OUT: &str = "/api/auth/sign-out";
const WHOAMI: &str = "/api/auth/_test/whoami";

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

async fn sign_in(auth: &TestAuth, name: &str, password: &str) -> Reply {
    auth.http().post(SIGN_IN, &json!({"name": name, "password": password})).await
}

async fn sign_in_from(auth: &TestAuth, forwarded: &str, name: &str, password: &str) -> Reply {
    auth.http().with_header("X-Forwarded-For", forwarded).post(SIGN_IN, &json!({"name": name, "password": password})).await
}

/// Spec 14.1 and spec 28 `sign_in_answers_equal`: an unknown name, a wrong password, a user with no password and a
/// disabled user with a wrong password give byte-equal bodies and the same status.
#[tokio::test]
async fn sign_in_answers_equal() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let no_password = auth.make_user_with(NewTestUser { password: None, ..NewTestUser::default() }).await;
    let disabled = auth.make_user_with(NewTestUser { disabled: true, ..NewTestUser::default() }).await;
    let answers = [
        sign_in(&auth, "nobody@example.test", "a wrong password here").await,
        sign_in(&auth, &user.email, "a wrong password here").await,
        sign_in(&auth, &no_password.email, "a wrong password here").await,
        sign_in(&auth, &disabled.email, "a wrong password here").await,
    ];
    for answer in &answers {
        assert_eq!((answer.status, code(answer).as_str()), (401, "invalid_credentials"), "{answer:?}");
        assert_eq!(answer.body, answers[0].body, "byte-equal bodies");
    }
    // The positive control.
    assert_eq!(sign_in(&auth, &user.email, &user.password).await.status, 200);
}

/// Spec 14.1 and spec 28 `sign_in_hashes_once`: each of the four cases runs exactly one hash.
#[tokio::test]
async fn sign_in_hashes_once() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let no_password = auth.make_user_with(NewTestUser { password: None, ..NewTestUser::default() }).await;
    let disabled = auth.make_user_with(NewTestUser { disabled: true, ..NewTestUser::default() }).await;
    let cases = [
        ("an unknown name", "nobody@example.test".to_string()),
        ("a wrong password", user.email.clone()),
        ("no password", no_password.email.clone()),
        ("a disabled user", disabled.email.clone()),
    ];
    for (what, name) in cases {
        let before = auth.auth().hasher().hashes_run();
        let reply = sign_in(&auth, &name, "a wrong password here").await;
        assert_eq!(reply.status, 401, "{what}: {reply:?}");
        assert_eq!(auth.auth().hasher().hashes_run(), before + 1, "{what}");
    }
    // The positive control: a right password runs one hash too.
    let before = auth.auth().hasher().hashes_run();
    assert_eq!(sign_in(&auth, &user.email, &user.password).await.status, 200);
    assert_eq!(auth.auth().hasher().hashes_run(), before + 1);
}

/// Spec 14.2 and spec 28 `throttle_account`: the 11th failure for one account gets 429 with `Retry-After`, from any
/// address; a correct sign-in during the window is refused too; an unknown name counts the same.
#[tokio::test]
async fn throttle_account() {
    let auth = TestAuth::start(SettingsPatch::default().set("http.trustedProxy", "127.0.0.1/32")).await;
    let user = auth.make_user("member").await;
    for n in 0..10 {
        let reply = sign_in_from(&auth, &format!("198.51.100.{n}"), &user.email, "a wrong password here").await;
        assert_eq!((reply.status, code(&reply).as_str()), (401, "invalid_credentials"), "failure {n}");
    }
    let limited = sign_in_from(&auth, "198.51.100.200", &user.email, &user.password).await;
    assert_eq!((limited.status, code(&limited).as_str()), (429, "rate_limited"), "{limited:?}");
    let wait: u64 = limited.header("retry-after").expect("Retry-After").parse().expect("seconds");
    assert!(wait > 0 && wait <= 15 * 60, "{wait}");
    assert_eq!(limited.json()["error"]["retryAfter"], wait);
    // An unknown name counts as a known one does.
    for n in 0..10 {
        let reply = sign_in_from(&auth, &format!("203.0.113.{n}"), "nobody@example.test", "a wrong password here").await;
        assert_eq!(reply.status, 401, "failure {n}");
    }
    let unknown = sign_in_from(&auth, "203.0.113.200", "nobody@example.test", "a wrong password here").await;
    assert_eq!(unknown.status, 429);
    // The window ends.
    auth.clock().advance(Duration::from_secs(15 * 60));
    assert_eq!(sign_in_from(&auth, "198.51.100.201", &user.email, &user.password).await.status, 200);
}

/// Spec 14.2 and spec 28 `throttle_address`: the 31st failure from one address gets 429, for any names; a correct
/// sign-in does not clear the address counter.
#[tokio::test]
async fn throttle_address() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    for n in 0..29 {
        let reply = sign_in(&auth, &format!("nobody{n}@example.test"), "a wrong password here").await;
        assert_eq!(reply.status, 401, "failure {n}");
    }
    // A correct sign-in from the same address passes, and does not clear the address counter.
    assert_eq!(sign_in(&auth, &user.email, &user.password).await.status, 200);
    assert_eq!(sign_in(&auth, "nobody29@example.test", "a wrong password here").await.status, 401);
    let limited = sign_in(&auth, &user.email, &user.password).await;
    assert_eq!((limited.status, code(&limited).as_str()), (429, "rate_limited"), "{limited:?}");
    assert!(limited.header("retry-after").is_some());
}

/// Spec 4, 28 `forwarded_for_needs_trusted_proxy`: with no `--trusted-proxy`, 31 failures with 31 different
/// `X-Forwarded-For` values hit the address limit; with it, the right-most address that is not trusted counts.
#[tokio::test]
async fn forwarded_for_needs_trusted_proxy() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    for n in 0..30 {
        let reply = sign_in_from(&auth, &format!("198.51.100.{n}"), &format!("nobody{n}@example.test"), "a wrong password here").await;
        assert_eq!(reply.status, 401, "failure {n}");
    }
    let limited = sign_in_from(&auth, "198.51.100.30", "nobody30@example.test", "a wrong password here").await;
    assert_eq!(limited.status, 429, "the header is not read: {limited:?}");
    let trusted = TestAuth::start(SettingsPatch::default().set("http.trustedProxy", "127.0.0.1/32")).await;
    for n in 0..31 {
        let reply = sign_in_from(&trusted, &format!("198.51.100.{n}"), &format!("nobody{n}@example.test"), "a wrong password here").await;
        assert_eq!(reply.status, 401, "each address counts alone: {n}");
    }
    // The right-most address that is not trusted: the left entry is the client's own text and does not count.
    for n in 0..30 {
        let reply = sign_in_from(
            &trusted,
            &format!("10.9.9.{n}, 203.0.113.9, 127.0.0.1"),
            &format!("other{n}@example.test"),
            "a wrong password here",
        )
        .await;
        assert_eq!(reply.status, 401, "failure {n}");
    }
    let limited = sign_in_from(&trusted, "10.9.9.99, 203.0.113.9", "other99@example.test", "a wrong password here").await;
    assert_eq!(limited.status, 429, "{limited:?}");
}

/// Spec 14.1 (N12): a disabled user with the right password gets `user_disabled`.
#[tokio::test]
async fn disabled_user_with_right_password() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let disabled = auth.make_user_with(NewTestUser { disabled: true, ..NewTestUser::default() }).await;
    let reply = sign_in(&auth, &disabled.email, &disabled.password).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "user_disabled"), "{reply:?}");
    let user = auth.make_user("member").await;
    assert_eq!(sign_in(&auth, &user.email, &user.password).await.status, 200);
}

/// Spec 13: after a correct password, a stored text with other parameters is hashed again with the settings.
#[tokio::test]
async fn rehash_on_sign_in() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let password = "an old hash of a good password";
    let params = Params::new(19456, 3, 1, Some(32)).expect("params");
    let old = Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_with_salt(password.as_bytes(), b"sixteen-byte-slt")
        .expect("a hash")
        .to_string();
    let user =
        auth.make_user_with(NewTestUser { password: Some(password.to_string()), phc: Some(old.clone()), ..NewTestUser::default() }).await;
    assert_eq!(auth.stored_password(&user.id).as_deref(), Some(old.as_str()));
    // A wrong password does not rehash.
    assert_eq!(sign_in(&auth, &user.email, "a wrong password here").await.status, 401);
    assert_eq!(auth.stored_password(&user.id).as_deref(), Some(old.as_str()));
    assert_eq!(sign_in(&auth, &user.email, password).await.status, 200);
    let new = auth.stored_password(&user.id).expect("a stored text");
    assert_ne!(new, old);
    assert!(new.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{new}");
    // The new text works.
    assert_eq!(sign_in(&auth, &user.email, password).await.status, 200);
}

/// Spec 5.3: with `auth.signInWith: username`, the username signs in, the email gives `invalid_credentials`, and R1
/// says `username`. The positive control is the default (`email`).
#[tokio::test]
async fn sign_in_with_username() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.signInWith", "username")).await;
    let user = auth.make_user_with(NewTestUser { username: Some("alice_w".into()), ..NewTestUser::default() }).await;
    assert_eq!(sign_in(&auth, "Alice_W", &user.password).await.status, 200);
    let by_email = sign_in(&auth, &user.email, &user.password).await;
    assert_eq!((by_email.status, code(&by_email).as_str()), (401, "invalid_credentials"));
    assert_eq!(auth.http().get("/api/auth/config").await.json()["signInWith"], "username");
    let default = TestAuth::start(SettingsPatch::default()).await;
    let user = default.make_user_with(NewTestUser { username: Some("alice_w".into()), ..NewTestUser::default() }).await;
    assert_eq!(sign_in(&default, &user.email, &user.password).await.status, 200);
    assert_eq!(sign_in(&default, "alice_w", &user.password).await.status, 401);
    assert_eq!(default.http().get("/api/auth/config").await.json()["signInWith"], "email");
}

/// Fix B: only auth writes `users.username`. Raw SQL of server code cannot move the username `ann` from A to `ann2`,
/// and cannot give `ann` to a new user B (`auth_column`). So `ann` still signs in as A, and `ann2` signs in as no one.
#[tokio::test]
async fn server_code_cannot_move_a_username() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.signInWith", "username")).await;
    let a = auth.make_user_with(NewTestUser { username: Some("ann".into()), ..NewTestUser::default() }).await;
    let origin = || Origin { request_id: "fix-b".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
    let rename = auth
        .database()
        .sql(origin(), "UPDATE users SET username = 'ann2' WHERE id = ?", &[SqlValue::Text(a.id.clone())])
        .expect_err("server code renames A");
    assert!(rename.message.contains("users.username"), "{}", rename.message);
    let user = a.id.clone();
    let name: Option<String> =
        auth.database().auth_read(move |c| c.query_row("SELECT username FROM users WHERE id = ?1", [user], |r| r.get(0))).expect("read");
    assert_eq!(name.as_deref(), Some("ann"), "the username of A stays");
    let b = test_id("fix b user");
    let insert = auth
        .database()
        .sql(origin(), "INSERT INTO users (id, username) VALUES (?, 'ann')", &[SqlValue::Text(b)])
        .expect_err("server code gives the name to B");
    assert!(insert.message.contains("auth_column"), "{}", insert.message);
    let ann = sign_in(&auth, "ann", &a.password).await;
    assert_eq!((ann.status, &ann.json()["user"]["id"]), (200, &json!(a.id)), "{ann:?}");
    let ann2 = sign_in(&auth, "ann2", &a.password).await;
    assert_eq!((ann2.status, code(&ann2).as_str()), (401, "invalid_credentials"));
}

/// Review Focus 2, the server part: `" Ａlice@Example.COM "` signs in as `alice@example.com`, and each spelling counts
/// on one throttle counter.
#[tokio::test]
async fn names_normal_form() {
    let auth = TestAuth::start(SettingsPatch::default().set("http.trustedProxy", "127.0.0.1/32")).await;
    let user = auth.make_user_with(NewTestUser { email: Some("alice@example.com".into()), ..NewTestUser::default() }).await;
    let reply = sign_in(&auth, " \u{FF21}lice@Example.COM ", &user.password).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.json()["user"]["email"], "alice@example.com");
    let spellings = ["alice@example.com", "ALICE@EXAMPLE.COM", " Alice@Example.com", "\u{FF41}lice@example.com", "alice@example.com."];
    for n in 0..10 {
        let name = spellings[n % spellings.len()];
        let reply = sign_in_from(&auth, &format!("198.51.100.{n}"), name, "a wrong password here").await;
        assert_eq!(reply.status, 401, "{name}");
    }
    let limited = sign_in_from(&auth, "198.51.100.99", "alice@example.com", &user.password).await;
    assert_eq!(limited.status, 429, "one counter for each spelling: {limited:?}");
}

/// R1: the config of the sign-in page.
#[tokio::test]
async fn config_route() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.passwordMinLength", "14")).await;
    let reply = auth.http().get("/api/auth/config").await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    assert_eq!(reply.json(), json!({"signInWith": "email", "otp": false, "passwordMinLength": 14, "providers": [], "setupRequired": true}));
    auth.make_superuser().await;
    assert_eq!(auth.http().get("/api/auth/config").await.json()["setupRequired"], false);
}

/// R4: sign-out with a bearer, with the cookie, and with a refresh token in the body; an unknown token gets 204.
#[tokio::test]
async fn sign_out() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let ended = |reply: &Reply| reply.json()["error"]["code"] == "session_ended";
    // With a bearer.
    let signed = auth.sign_in(&user).await;
    let out = auth.http().with_bearer(&signed.access_token).post(SIGN_OUT, &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert!(out.body.is_empty());
    assert!(ended(&auth.http().with_bearer(&signed.access_token).post(WHOAMI, &json!({})).await));
    assert_eq!(auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await.status, 401);
    // With a refresh token in the body.
    let signed = auth.sign_in(&user).await;
    let out = auth.http().post(SIGN_OUT, &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert!(ended(&auth.http().with_bearer(&signed.access_token).post(WHOAMI, &json!({})).await));
    // With the cookie: the answer clears it.
    let browser = auth.http().with_origin(TEST_PUBLIC_URL);
    let signed = browser.post(SIGN_IN, &json!({"name": user.email, "password": user.password})).await;
    let access = signed.json()["accessToken"].as_str().expect("accessToken").to_string();
    let cookie = signed.header("set-cookie").expect("a cookie").split(';').next().expect("the pair").to_string();
    let out = browser.clone().with_cookie(&cookie).post(SIGN_OUT, &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    let cleared = out.header("set-cookie").expect("a cleared cookie");
    assert!(cleared.starts_with("__Host-fb_refresh=;") && cleared.contains("Max-Age=0"), "{cleared}");
    assert!(ended(&auth.http().with_bearer(&access).post(WHOAMI, &json!({})).await));
    // An unknown token, and no token: 204, and no other session ends.
    let live = auth.sign_in(&user).await;
    let unknown = auth.http().post(SIGN_OUT, &json!({"refreshToken": "fb_rt_unknown"})).await;
    assert_eq!(unknown.status, 204);
    assert_eq!(auth.http().post(SIGN_OUT, &json!({})).await.status, 204);
    let whoami: Value = auth.http().with_bearer(&live.access_token).post(WHOAMI, &json!({})).await.json();
    assert_eq!(whoami["session"], live.session.as_str());
}
