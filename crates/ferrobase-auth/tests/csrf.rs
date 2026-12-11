//! The refresh cookie and its checks (spec 7.2, 11.1, 28 "CSRF and the cookie"): the cookie routes need an allowed
//! origin, the cookie has each attribute, and a browser gets no cookie on plain HTTP.
use ferrobase_auth::test_support::{HttpClient, Reply, SettingsPatch, TEST_PUBLIC_URL, TestAuth, TestUser};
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
}
