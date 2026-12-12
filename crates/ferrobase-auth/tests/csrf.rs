//! The refresh cookie and its checks (spec 7.2, 11.1, 28 "CSRF and the cookie"): the cookie routes need an allowed
//! origin, the cookie has each attribute, and a browser gets no cookie on plain HTTP.
use data_encoding::BASE32_NOPAD;
use ferrobase_auth::{
    test_provider::{Browser, TestProvider, pkce},
    test_support::{HttpClient, Reply, SettingsPatch, TEST_PUBLIC_URL, TestAuth, TestUser},
    totp,
};
use ferrobase_data::{Clock as _, test_id};
use serde_json::json;

const SIGN_IN: &str = "/api/auth/sign-in";
const REFRESH: &str = "/api/auth/refresh";
const SIGN_OUT: &str = "/api/auth/sign-out";
const WHOAMI: &str = "/api/auth/_test/whoami";

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

/// A browser sign-in: the cookie pair (`__Host-fb_refresh=<token>`) and the access token.
async fn browser_sign_in(auth: &TestAuth, user: &TestUser) -> (String, String) {
    let reply = auth.http().with_origin(TEST_PUBLIC_URL).post(SIGN_IN, &json!({"name": user.email, "password": user.password})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let pair = reply.header("set-cookie").expect("a cookie").split(';').next().expect("the pair").to_string();
    (pair, reply.json()["accessToken"].as_str().expect("accessToken").to_string())
}

/// Spec 11.1 and spec 28 `csrf_refresh`: R3 and R4 with a valid cookie and (a) a foreign `Origin`, (b) no `Origin`,
/// (c) `Sec-Fetch-Site: cross-site`, (d) `Content-Type: text/plain` or a form type: each is refused, and the session
/// is not rotated and not ended.
#[tokio::test]
async fn csrf_refresh() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (cookie, access) = browser_sign_in(&auth, &user).await;
    let with_cookie = || auth.http().with_cookie(&cookie);
    let cases: Vec<(&str, HttpClient, Option<&str>, u16, &str)> = vec![
        ("a foreign Origin", with_cookie().with_origin("https://evil.example"), Some("application/json"), 403, "origin_refused"),
        ("no Origin", with_cookie(), Some("application/json"), 403, "origin_refused"),
        (
            "Sec-Fetch-Site: cross-site",
            with_cookie().with_origin(TEST_PUBLIC_URL).with_header("Sec-Fetch-Site", "cross-site"),
            Some("application/json"),
            403,
            "origin_refused",
        ),
        ("text/plain", with_cookie().with_origin(TEST_PUBLIC_URL), Some("text/plain"), 415, "unsupported_media_type"),
        ("a form", with_cookie().with_origin(TEST_PUBLIC_URL), Some("application/x-www-form-urlencoded"), 415, "unsupported_media_type"),
    ];
    assert!(!cases.is_empty());
    for path in [REFRESH, SIGN_OUT] {
        for (what, client, content_type, status, expected) in &cases {
            let reply = client.send("POST", path, *content_type, b"{}".to_vec()).await;
            assert_eq!((reply.status, code(&reply).as_str()), (*status, *expected), "{path} {what}: {reply:?}");
        }
    }
    // Not ended: the access token works. Not rotated: the cookie is still the current token, so a right refresh gets a
    // new cookie (the grace answer of a previous token would have none).
    assert_eq!(auth.http().with_bearer(&access).post(WHOAMI, &json!({})).await.status, 200);
    let right = with_cookie().with_origin(TEST_PUBLIC_URL).post(REFRESH, &json!({})).await;
    assert_eq!(right.status, 200, "{right:?}");
    assert!(right.header("set-cookie").is_some(), "the cookie was the current token: {right:?}");
}

/// Spec 7.2 and spec 28 `refresh_cookie_attributes`: the `Set-Cookie` line is exactly spec 7.2; a browser never gets
/// `refreshToken` in the body. A request with no `Origin` (a native app) gets it in the body and no cookie.
#[tokio::test]
async fn refresh_cookie_attributes() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let reply = auth.http().with_origin(TEST_PUBLIC_URL).post(SIGN_IN, &json!({"name": user.email, "password": user.password})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let line = reply.header("set-cookie").expect("a cookie");
    let token = line.strip_prefix("__Host-fb_refresh=").and_then(|rest| rest.split(';').next()).expect("the token");
    assert!(token.starts_with("fb_rt_"), "{line}");
    assert_eq!(line, format!("__Host-fb_refresh={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={}", 30 * 24 * 60 * 60));
    assert!(reply.json().get("refreshToken").is_none(), "{:?}", reply.json());
    // The refresh of a browser sets the cookie the same way.
    let refreshed =
        auth.http().with_origin(TEST_PUBLIC_URL).with_cookie(&format!("__Host-fb_refresh={token}")).post(REFRESH, &json!({})).await;
    let line = refreshed.header("set-cookie").expect("a cookie");
    assert!(line.ends_with("; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=2592000"), "{line}");
    assert!(refreshed.json().get("refreshToken").is_none());
    // The positive control of the body form: a native app.
    let native = auth.http().post(SIGN_IN, &json!({"name": user.email, "password": user.password})).await;
    assert!(native.header("set-cookie").is_none());
    assert!(native.json()["refreshToken"].as_str().is_some_and(|token| token.starts_with("fb_rt_")));
}

/// Spec 4 and spec 28 `no_cookie_on_plain_http`: with the public URL `http://192.168.1.5:8080`, a sign-in with an
/// `Origin` is `insecure_transport`. A native sign-in passes; a local plain-HTTP public URL gets the cookie.
#[tokio::test]
async fn no_cookie_on_plain_http() {
    let plain = "http://192.168.1.5:8080";
    let auth = TestAuth::start(SettingsPatch::default().set("http.publicUrl", plain)).await;
    let user = auth.make_user("member").await;
    let body = json!({"name": user.email, "password": user.password});
    let before = auth.auth().hasher().hashes_run();
    let reply = auth.http().with_origin(plain).post(SIGN_IN, &body).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "insecure_transport"), "{reply:?}");
    assert!(reply.header("set-cookie").is_none());
    assert_eq!(auth.auth().hasher().hashes_run(), before, "refused before the password check");
    assert_eq!(auth.http().post(SIGN_IN, &body).await.status, 200, "a native sign-in");
    let local = TestAuth::start(SettingsPatch::default().set("http.publicUrl", "http://localhost:8080")).await;
    let user = local.make_user("member").await;
    let reply =
        local.http().with_origin("http://localhost:8080").post(SIGN_IN, &json!({"name": user.email, "password": user.password})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert!(reply.header("set-cookie").is_some_and(|line| line.starts_with("__Host-fb_refresh=fb_rt_")));
    each_session_route_refuses_a_plain_http_browser(plain).await;
}

/// The refusal of a browser on a plain-HTTP public URL that is not local: 403 `insecure_transport`, and no cookie.
fn refused_insecure(route: &str, reply: &Reply) {
    let found = reply.json()["error"]["code"].as_str().unwrap_or_default().to_string();
    assert_eq!((reply.status, found.as_str()), (403, "insecure_transport"), "{route} gave a browser a session over plain HTTP");
    assert!(reply.header("set-cookie").is_none(), "{route}: {reply:?}");
}

/// The six digits of the TOTP code of `secret` one step after the server's time now (a step that no check used yet).
fn fresh_totp(auth: &TestAuth, secret: &[u8]) -> String {
    auth.clock().advance(std::time::Duration::from_secs(30));
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step after 1970");
    format!("{:06}", totp::code_at(secret, step))
}

/// The pending token of an answer of a first factor.
fn pending_of(reply: &Reply) -> String {
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()["pending"]["token"].as_str().unwrap_or_else(|| panic!("no pending step: {reply:?}")).to_string()
}

/// Final review of 1c, item 1: each other route that makes a session refuses a browser on a plain-HTTP public URL that
/// is not local, as R2 does: R20, R21, R37, and the steps R24 and R26 that end a pending step. The refusal uses up
/// nothing: the same token or code then works from a native app (the positive control of each row).
async fn each_session_route_refuses_a_plain_http_browser(plain: &str) {
    let patch = || {
        SettingsPatch::default()
            .set("http.publicUrl", plain)
            .set("auth.roles", "owner,admin,member,guest")
            .set("auth.managerRoles", "owner,admin")
            .set("auth.firstRole", "owner")
    };
    // R21: the setup of the first superuser.
    let fresh = TestAuth::start(patch()).await;
    let token = fresh.setup_token().expect("a setup token while no superuser exists");
    let body = json!({
        "token": token,
        "id": test_id("first"),
        "email": "first@example.test",
        "name": "First",
        "password": "a long password of the first owner",
    });
    refused_insecure("R21", &fresh.http().with_origin(plain).post("/api/auth/setup", &body).await);
    assert_eq!(fresh.http().post("/api/auth/setup", &body).await.status, 200, "R21 from a native app");
    // R20: the accept of an invite.
    let auth = TestAuth::start(patch().set("auth.urls.oauthReturn", &format!("{plain}/oauth#code={{token}}"))).await;
    let root = auth.make_superuser().await;
    let root_token = auth.sign_in(&root).await.access_token;
    let invite = |id: &'static str| {
        let body = json!({"id": test_id(id), "email": format!("{id}@example.test"), "role": "member"});
        let client = auth.http().with_bearer(&root_token);
        async move {
            let made = client.post("/api/auth/admin/users", &body).await;
            assert_eq!(made.status, 200, "{made:?}");
            made.json()["invite"]["token"].as_str().expect("the invite token").to_string()
        }
    };
    let accept = json!({"token": invite("zed").await, "name": "Zed", "password": "a long password of the invited user"});
    refused_insecure("R20", &auth.http().with_origin(plain).post("/api/auth/invite/accept", &accept).await);
    assert_eq!(auth.http().post("/api/auth/invite/accept", &accept).await.status, 200, "R20 from a native app");
    // R37: the end of a provider flow (purpose `invite`).
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    auth.oidc_provider(&provider, "test").await;
    provider.set_person("ivy", json!({}));
    let (verifier, challenge) = pkce();
    let start = json!({"provider": "test", "purpose": "invite", "clientChallenge": challenge, "inviteToken": invite("ivy").await});
    let started = auth.http().post("/api/auth/oauth/start", &start).await;
    assert_eq!(started.status, 200, "R34: {started:?}");
    let back = Browser::new().follow(&auth, started.json()["url"].as_str().expect("the URL of R35")).await;
    let exchange = json!({"code": back.get("code").expect("R36 gives a code"), "clientVerifier": verifier, "name": "Ivy"});
    refused_insecure("R37", &auth.http().with_origin(plain).post("/api/auth/oauth/exchange", &exchange).await);
    assert_eq!(auth.http().post("/api/auth/oauth/exchange", &exchange).await.status, 200, "R37 from a native app");
    // R24: the second factor of a user with TOTP, after a native first factor.
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let pending = pending_of(&auth.http().post(SIGN_IN, &json!({"name": user.email, "password": user.password})).await);
    let verify = json!({"pending": pending, "code": fresh_totp(&auth, secret.as_slice())});
    refused_insecure("R24", &auth.http().with_origin(plain).post("/api/auth/mfa/verify", &verify).await);
    assert_eq!(auth.http().post("/api/auth/mfa/verify", &verify).await.status, 200, "R24 from a native app");
    // R26: the end of a forced enrolment.
    let set = auth.control(&json!({"v": 1, "op": "settings.set", "args": {"key": "requireMfa", "value": true}})).await;
    assert_eq!(set["ok"], true, "{set}");
    let user = auth.make_user("member").await;
    let pending = pending_of(&auth.http().post(SIGN_IN, &json!({"name": user.email, "password": user.password})).await);
    let started = auth.http().post("/api/auth/mfa/enrol/start", &json!({"pending": pending})).await;
    assert_eq!(started.status, 200, "R25: {started:?}");
    let secret = BASE32_NOPAD.decode(started.json()["secret"].as_str().expect("a secret").as_bytes()).expect("base32");
    let confirm = json!({"pending": pending, "code": fresh_totp(&auth, &secret)});
    refused_insecure("R26", &auth.http().with_origin(plain).post("/api/auth/mfa/enrol/confirm", &confirm).await);
    assert_eq!(auth.http().post("/api/auth/mfa/enrol/confirm", &confirm).await.status, 200, "R26 from a native app");
}
