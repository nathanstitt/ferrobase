//! The HTTP layer of `/api/auth` (spec 11, 14.2): the error form, the 404 of other API paths, the checks of spec 11.1,
//! the client address, the throttle, and odd input (Review Focus 3). The requests go to the test route
//! `POST /api/auth/_test/echo` of `TestAuth`; no test waits on real time.
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};

use axum::response::IntoResponse as _;
use ferrobase_auth::{
    AuthError,
    http::{
        ROUTES, RouteAuth,
        address::{client_address, limit_key, stored},
    },
    settings::AuthSettings,
    test_support::{SettingsPatch, TestAuth},
    throttle::{LimitClass, MAX_KEYS, Throttle, ThrottleKey, Throttles},
};
use ferrobase_sync::test_support::TestClock;
use ipnet::IpNet;
use serde_json::{Value, json};

/// The codes of spec 11.3.
const CODES: &[&str] = &[
    "invalid_request",
    "invalid_credentials",
    "invalid_code",
    "invalid_token",
    "token_expired",
    "invalid_refresh",
    "session_ended",
    "pending_expired",
    "user_disabled",
    "reauth_required",
    "mfa_required",
    "forbidden",
    "not_allowed",
    "insufficient_scope",
    "origin_refused",
    "insecure_transport",
    "identity_not_linked",
    "not_found",
    "conflict",
    "identity_in_use",
    "already_enrolled",
    "last_superuser",
    "last_sign_in_method",
    "too_large",
    "unsupported_media_type",
    "weak_password",
    "invalid_email",
    "invalid_username",
    "invalid_role",
    "invalid_scope",
    "invalid_target",
    "too_many_tokens",
    "rate_limited",
    "busy",
    "not_configured",
    "provider_error",
    "storage",
];

const ECHO: &str = "/api/auth/_test/echo";

fn echo_body() -> Value {
    json!({"name": "alice@example.test", "password": "a long enough password"})
}

/// The error object of an answer, after the checks that each error answer passes: JSON with `error.code` and
/// `error.message`, `no-store` and `nosniff`.
fn error_of(reply: &ferrobase_auth::test_support::Reply) -> (String, String, Option<u64>) {
    assert_eq!(reply.header("cache-control"), Some("no-store"), "{reply:?}");
    assert_eq!(reply.header("x-content-type-options"), Some("nosniff"), "{reply:?}");
    assert!(reply.header("content-type").is_some_and(|value| value.starts_with("application/json")), "{reply:?}");
    let body = reply.json();
    let error = &body["error"];
    let code = error["code"].as_str().unwrap_or_else(|| panic!("no code: {body}")).to_string();
    let message = error["message"].as_str().unwrap_or_else(|| panic!("no message: {body}")).to_string();
    (code, message, error["retryAfter"].as_u64())
}

#[tokio::test]
async fn error_form() {
    // The form of an error answer, with no `retryAfter`.
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let reply = auth.http().send("POST", ECHO, Some("text/plain"), b"{}".to_vec()).await;
    assert_eq!(reply.status, 415);
    let (code, message, retry) = error_of(&reply);
    assert_eq!(code, "unsupported_media_type");
    assert!(!message.is_empty());
    assert_eq!(retry, None);
    assert!(reply.json()["error"].get("retryAfter").is_none(), "{:?}", reply.json());
    assert_eq!(reply.header("retry-after"), None);
    // A success has the two headers too.
    let ok = auth.http().post(ECHO, &echo_body()).await;
    assert_eq!(ok.status, 200, "{ok:?}");
    assert_eq!(ok.header("cache-control"), Some("no-store"));
    assert_eq!(ok.header("x-content-type-options"), Some("nosniff"));
    // An error with a wait: `retryAfter` and the header `Retry-After`.
    let mut limited = AuthError::new("rate_limited", 429, "too many attempts; try again in 600 seconds");
    limited.retry_after = Some(600);
    let response = limited.into_response();
    assert_eq!(response.status().as_u16(), 429);
    assert_eq!(response.headers().get("retry-after").and_then(|v| v.to_str().ok()), Some("600"));
    assert_eq!(response.headers().get("cache-control").and_then(|v| v.to_str().ok()), Some("no-store"));
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16).await.expect("body");
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(
        body,
        json!({"error": {"code": "rate_limited", "message": "too many attempts; try again in 600 seconds", "retryAfter": 600}})
    );
}

#[tokio::test]
async fn unknown_api_path_is_json_404() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    for path in ["/api/nothing", "/api/auth/nothing", "/api", "/api/", "/api/auth", "/api/auth/", "/api/x/y/z"] {
        for method in ["GET", "POST"] {
            let reply = auth.http().send(method, path, Some("application/json"), b"{}".to_vec()).await;
            assert_eq!(reply.status, 404, "{method} {path}: {reply:?}");
            assert_eq!(error_of(&reply).0, "not_found", "{method} {path}");
        }
    }
    // The positive control: the test route is found.
    assert_eq!(auth.http().post(ECHO, &echo_body()).await.status, 200);
}

/// The test route is served only with the feature `test-routes`. The router that the binary serves (`http::api`)
/// never has it, also in a build with `test-support` (the binary `ferrobase-test` of Task 16 is such a build).
#[tokio::test]
async fn the_test_route_needs_its_feature() {
    let plain = TestAuth::start_without_test_routes(SettingsPatch::default()).await;
    for path in [ECHO.to_string(), format!("{ECHO}/01J0000000000000000000000A")] {
        let reply = plain.http().post(&path, &echo_body()).await;
        assert_eq!(reply.status, 404, "{path}: {reply:?}");
        assert_eq!(error_of(&reply).0, "not_found", "{path}");
    }
    // The positive control: the same requests to a server with the test routes.
    let auth = TestAuth::start(SettingsPatch::default()).await;
    for path in [ECHO.to_string(), format!("{ECHO}/01J0000000000000000000000A")] {
        assert_eq!(auth.http().post(&path, &echo_body()).await.status, 200, "{path}");
    }
}

#[tokio::test]
async fn guards() {
    let auth = TestAuth::start(SettingsPatch::default().set("http.publicUrl", "https://app.example.test")).await;
    let body = serde_json::to_vec(&echo_body()).expect("json");
    let refused = |reply: ferrobase_auth::test_support::Reply, status: u16, code: &str| {
        assert_eq!(reply.status, status, "{reply:?}");
        assert_eq!(error_of(&reply).0, code);
    };
    // 1. The content type.
    for content_type in [Some("text/plain"), Some("application/x-www-form-urlencoded"), Some("multipart/form-data; boundary=x"), None] {
        refused(auth.http().send("POST", ECHO, content_type, body.clone()).await, 415, "unsupported_media_type");
    }
    // 2. A foreign origin, also one that only looks like the public URL.
    for origin in ["https://evil.example", "https://app.example.test.evil.example", "http://app.example.test", "null"] {
        refused(auth.http().with_origin(origin).post(ECHO, &echo_body()).await, 403, "origin_refused");
    }
    // 3. `Sec-Fetch-Site` of another site.
    for site in ["cross-site", "same-site"] {
        refused(auth.http().with_header("Sec-Fetch-Site", site.as_bytes()).post(ECHO, &echo_body()).await, 403, "origin_refused");
    }
    // The body limit: 65 KiB is too large, with a `Content-Length` and with chunks.
    let large = serde_json::to_vec(&json!({"name": "a", "note": "x".repeat(65 * 1024)})).expect("json");
    refused(auth.http().send("POST", ECHO, Some("application/json"), large.clone()).await, 413, "too_large");
    refused(auth.http().send_chunked("POST", ECHO, Some("application/json"), large).await, 413, "too_large");
    // The positive controls: no origin; the public URL's origin; a local origin; same-origin and none; a JSON content
    // type with a charset; a body just below the limit.
    assert_eq!(auth.http().post(ECHO, &echo_body()).await.status, 200);
    assert_eq!(auth.http().with_origin("https://app.example.test").post(ECHO, &echo_body()).await.status, 200);
    assert_eq!(auth.http().with_origin("http://localhost:5173").post(ECHO, &echo_body()).await.status, 200);
    for site in ["same-origin", "none"] {
        let reply = auth.http().with_header("Sec-Fetch-Site", site.as_bytes()).post(ECHO, &echo_body()).await;
        assert_eq!(reply.status, 200, "{site}");
    }
    let reply = auth.http().send("POST", ECHO, Some("Application/JSON; charset=utf-8"), body).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let near = serde_json::to_vec(&json!({"name": "a", "note": "x".repeat(60 * 1024)})).expect("json");
    assert_eq!(auth.http().send("POST", ECHO, Some("application/json"), near).await.status, 200);
}

fn net(text: &str) -> IpNet {
    text.parse().expect("a range")
}

fn ip(text: &str) -> IpAddr {
    text.parse().expect("an address")
}

/// One case: its name, the peer, the trusted ranges, `X-Forwarded-For`, and the expected client.
type AddressCase<'a> = (&'a str, IpAddr, &'a [IpNet], Option<&'a str>, &'a str);

#[test]
fn client_address_cases() {
    let trusted = [net("10.0.0.0/8"), net("fd00::/8")];
    let proxy = ip("10.0.0.1");
    let cases: &[AddressCase<'_>] = &[
        ("no proxy: the header is not read", ip("203.0.113.9"), &[], Some("198.51.100.7"), "203.0.113.9"),
        ("a peer that is not trusted", ip("203.0.113.9"), &trusted, Some("198.51.100.7"), "203.0.113.9"),
        ("one trusted hop", proxy, &trusted, Some("198.51.100.7"), "198.51.100.7"),
        ("two trusted hops", proxy, &trusted, Some("198.51.100.7, 10.0.0.2"), "198.51.100.7"),
        ("a spoofed left entry", proxy, &trusted, Some("6.6.6.6, 198.51.100.7"), "198.51.100.7"),
        ("a spoofed left entry, two hops", proxy, &trusted, Some("6.6.6.6,198.51.100.7,10.0.0.2"), "198.51.100.7"),
        ("text that is no address", proxy, &trusted, Some("nonsense"), "10.0.0.1"),
        ("text that is no address after a hop", proxy, &trusted, Some("nonsense, 10.0.0.2"), "10.0.0.2"),
        ("an empty right entry", proxy, &trusted, Some("198.51.100.7, "), "10.0.0.1"),
        ("no header from a trusted proxy", proxy, &trusted, None, "10.0.0.1"),
        ("only trusted entries", proxy, &trusted, Some("10.0.0.3, 10.0.0.2"), "10.0.0.3"),
        ("IPv6 with a zone", proxy, &trusted, Some("fe80::1%eth0"), "fe80::1"),
        ("IPv6 in brackets with a port", proxy, &trusted, Some("[2001:db8::1]:443"), "2001:db8::1"),
        ("IPv4 with a port", proxy, &trusted, Some("198.51.100.7:4711"), "198.51.100.7"),
        ("an IPv6 proxy", ip("fd00::1"), &trusted, Some("198.51.100.7"), "198.51.100.7"),
        ("an IPv4-mapped peer", ip("::ffff:10.0.0.1"), &trusted, Some("198.51.100.7"), "198.51.100.7"),
        ("an IPv4-mapped peer with no proxy", ip("::ffff:203.0.113.9"), &[], None, "203.0.113.9"),
    ];
    assert!(cases.len() >= 6);
    for (name, peer, trusted, header, expected) in cases {
        assert_eq!(client_address(*peer, *header, trusted), ip(expected), "{name}");
    }
}

#[test]
fn limit_keys_and_stored_addresses() {
    assert_eq!(limit_key(ip("203.0.113.9")), net("203.0.113.9/32"));
    assert_eq!(limit_key(ip("2001:db8:1:2:3:4:5:6")), net("2001:db8:1:2::/64"));
    assert_eq!(limit_key(ip("2001:db8:1:2:ffff::1")), limit_key(ip("2001:db8:1:2::9")), "one /64 is one key");
    assert_eq!(stored(ip("203.0.113.9")), "203.0.113.0/24");
    assert_eq!(stored(ip("2001:db8:1:2:3:4:5:6")), "2001:db8:1::/48");
    assert_eq!(stored(IpAddr::V4(Ipv4Addr::LOCALHOST)), "127.0.0.0/24");
    assert_eq!(stored(IpAddr::V6(Ipv6Addr::LOCALHOST)), "::/48");
}

#[tokio::test]
async fn class_g() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    for n in 1..=600 {
        let reply = auth.http().post(ECHO, &echo_body()).await;
        assert_eq!(reply.status, 200, "request {n}: {reply:?}");
    }
    let reply = auth.http().post(ECHO, &echo_body()).await;
    assert_eq!(reply.status, 429, "{reply:?}");
    let (code, _, retry) = error_of(&reply);
    assert_eq!(code, "rate_limited");
    let retry = retry.expect("retryAfter");
    assert!((1..=300).contains(&retry), "{retry}");
    assert_eq!(reply.header("retry-after"), Some(retry.to_string().as_str()));
    // Another address is not counted with this one: the class counts by address. A refused request did not count.
    auth.clock().advance(Duration::from_secs(5 * 60));
    assert_eq!(auth.http().post(ECHO, &echo_body()).await.status, 200);
}

fn settings() -> AuthSettings {
    let layers = ferrobase_config::Layers {
        flags: vec![("http.publicUrl".into(), "https://app.example.test".into())],
        flag_names: AuthSettings::flag_names(),
        ..Default::default()
    };
    AuthSettings::load(&layers, &AuthSettings::test_registry()).expect("settings")
}

fn throttle(clock: &TestClock) -> Throttle {
    Throttle::new(&settings(), Arc::new(clock.clone()))
}

fn name(n: u32) -> ThrottleKey {
    let mut hash = [0_u8; 32];
    hash[..4].copy_from_slice(&n.to_be_bytes());
    ThrottleKey::Name(hash)
}

fn address(text: &str) -> ThrottleKey {
    ThrottleKey::Address(limit_key(ip(text)))
}

fn limited(result: Result<(), AuthError>) -> u64 {
    let error = result.expect_err("rate limited");
    assert_eq!((error.code, error.status), ("rate_limited", 429), "{error}");
    error.retry_after.expect("retry after")
}

#[test]
fn throttle_windows() {
    let clock = TestClock::at(1_700_000_000_000);
    let throttle = throttle(&clock);
    let alice = name(1);
    // Class A by account: a check alone does not count; failures do; the 11th try is refused.
    for _ in 0..50 {
        throttle.check(LimitClass::A, &alice).expect("checks do not count");
    }
    for _ in 0..10 {
        throttle.check(LimitClass::A, &alice).expect("below the limit");
        throttle.fail(LimitClass::A, &alice);
    }
    let retry = limited(throttle.check(LimitClass::A, &alice));
    assert!((1..=15 * 60).contains(&retry), "{retry}");
    assert!(throttle.check(LimitClass::A, &name(2)).is_ok(), "another account is not counted");
    // `clear` (a correct sign-in) clears the account counter.
    throttle.clear(LimitClass::A, &alice);
    throttle.check(LimitClass::A, &alice).expect("cleared");
    // The window slides: 5 failures, 10 minutes, 5 more; refused until the first 5 are 15 minutes old.
    for _ in 0..5 {
        throttle.fail(LimitClass::A, &alice);
    }
    clock.advance(Duration::from_secs(10 * 60));
    for _ in 0..5 {
        throttle.fail(LimitClass::A, &alice);
    }
    limited(throttle.check(LimitClass::A, &alice));
    clock.advance(Duration::from_secs(4 * 60));
    limited(throttle.check(LimitClass::A, &alice));
    // A clock that goes back (Review Focus 4): no panic, and the window does not open early.
    clock.set(clock_now(&clock) - 2 * 3_600_000);
    limited(throttle.check(LimitClass::A, &alice));
    throttle.fail(LimitClass::A, &alice);
    clock.set(clock_now(&clock) + 2 * 3_600_000);
    clock.advance(Duration::from_secs(60));
    throttle.check(LimitClass::A, &alice).expect("the first 5 left the window");
    for _ in 0..4 {
        throttle.fail(LimitClass::A, &alice);
    }
    limited(throttle.check(LimitClass::A, &alice));
    // Class A by address: 30.
    let here = address("198.51.100.7");
    for _ in 0..30 {
        throttle.check(LimitClass::A, &here).expect("below the address limit");
        throttle.fail(LimitClass::A, &here);
    }
    limited(throttle.check(LimitClass::A, &here));
    // Class T by address: 30 failures in 15 minutes; a class counts apart from another.
    let there = address("198.51.100.8");
    for _ in 0..30 {
        throttle.check(LimitClass::T, &there).expect("below the limit");
        throttle.fail(LimitClass::T, &there);
    }
    limited(throttle.check(LimitClass::T, &there));
    throttle.check(LimitClass::A, &there).expect("class A did not count the failures of class T");
    clock.advance(Duration::from_secs(15 * 60));
    throttle.check(LimitClass::T, &there).expect("the window passed");
    // Class S: 5 wrong setup tokens of one address lock the route for that address for 10 minutes; another address is
    // not locked.
    let setter = address("198.51.100.9");
    for _ in 0..5 {
        throttle.fail(LimitClass::S, &setter);
    }
    let retry = limited(throttle.check(LimitClass::S, &setter));
    assert_eq!(retry, 600);
    throttle.check(LimitClass::S, &address("198.51.100.10")).expect("another address is not locked");
    clock.advance(Duration::from_secs(9 * 60));
    limited(throttle.check(LimitClass::S, &setter));
    clock.advance(Duration::from_secs(60));
    throttle.check(LimitClass::S, &setter).expect("10 minutes passed");
}

fn clock_now(clock: &TestClock) -> i64 {
    use ferrobase_data::Clock as _;
    clock.now_ms()
}

/// Class L (spec ruling 34): each accepted connection of a package listener, by address, 600 in 5 minutes.
#[test]
fn class_l_counts_each_connection_by_address() {
    let clock = TestClock::at(1_700_000_000_000);
    let throttle = throttle(&clock);
    let a = address("198.51.100.7");
    for _ in 0..600 {
        throttle.check(LimitClass::L, &a).expect("below the limit");
    }
    let retry = limited(throttle.check(LimitClass::L, &a));
    assert!((1..=5 * 60).contains(&retry), "{retry}");
    throttle.check(LimitClass::L, &address("198.51.100.8")).expect("another address is not counted");
    for _ in 0..600 {
        throttle.check(LimitClass::G, &a).expect("class G of the address is not spent by class L");
    }
}

/// Class G by user id (the server call `ctx.auth.events`): 600 in 5 minutes for each user; another user and an address
/// have their own counts; no other class counts a user id; `Debug` does not print the id.
#[test]
fn class_g_counts_each_call_by_user_id() {
    let clock = TestClock::at(1_700_000_000_000);
    let throttle = throttle(&clock);
    let user = ThrottleKey::User("01USERAAAAAAAAAAAAAAAAAAAA".to_string());
    for _ in 0..600 {
        throttle.check(LimitClass::G, &user).expect("below the limit");
    }
    let retry = limited(throttle.check(LimitClass::G, &user));
    assert!((1..=5 * 60).contains(&retry), "{retry}");
    throttle.check(LimitClass::G, &ThrottleKey::User("01USERBBBBBBBBBBBBBBBBBBBB".to_string())).expect("another user is not counted");
    throttle.check(LimitClass::G, &address("198.51.100.7")).expect("an address is not counted");
    for class in [LimitClass::A, LimitClass::M, LimitClass::R, LimitClass::L] {
        throttle.check(class, &user).expect("only class G counts a user id");
    }
    clock.advance(Duration::from_secs(5 * 60));
    throttle.check(LimitClass::G, &user).expect("the window passed");
    assert_eq!(format!("{user:?}"), "User(..)");
}

#[test]
fn a_ceiling_counts_with_the_limit_of_the_call() {
    let clock = TestClock::at(1_700_000_000_000);
    let throttle = throttle(&clock);
    let key = ThrottleKey::Ceiling("demo\u{0}01USERAAAAAAAAAAAAAAAAAAAA".to_string());
    let hour = Duration::from_secs(3600);
    for _ in 0..3 {
        throttle.check_ceiling(&key, 3, hour).expect("below the ceiling");
    }
    let retry = limited(throttle.check_ceiling(&key, 3, hour));
    assert!((1..=3600).contains(&retry), "{retry}");
    throttle.check_ceiling(&ThrottleKey::Ceiling("demo\u{0}other".to_string()), 3, hour).expect("another key is not counted");
    for class in [LimitClass::A, LimitClass::G, LimitClass::K] {
        throttle.check(class, &key).expect("no class counts a ceiling key");
    }
    clock.advance(hour);
    throttle.check_ceiling(&key, 3, hour).expect("the window passed");
    assert_eq!(format!("{key:?}"), "Ceiling(..)");
}

#[test]
fn class_k_counts_each_request_by_address_and_by_email() {
    let clock = TestClock::at(1_700_000_000_000);
    let throttle = throttle(&clock);
    let a = address("198.51.100.7");
    for _ in 0..30 {
        throttle.check(LimitClass::K, &a).expect("below the limit");
    }
    limited(throttle.check(LimitClass::K, &a));
    for _ in 0..5 {
        throttle.check(LimitClass::K, &name(1)).expect("below the limit");
    }
    limited(throttle.check(LimitClass::K, &name(1)));
    throttle.check(LimitClass::M, &name(1)).expect("class M has its own map");
    clock.advance(Duration::from_secs(15 * 60));
    throttle.check(LimitClass::K, &a).expect("the window passed");
    throttle.check(LimitClass::K, &name(1)).expect("the window passed");
}

#[test]
fn class_l_window_opens_on_the_clock() {
    let clock = TestClock::at(1_700_000_000_000);
    let throttle = throttle(&clock);
    let a = address("198.51.100.7");
    for _ in 0..600 {
        throttle.check(LimitClass::L, &a).expect("below the limit");
    }
    limited(throttle.check(LimitClass::L, &a));
    clock.advance(Duration::from_secs(5 * 60));
    throttle.check(LimitClass::L, &a).expect("the window passed");
}

#[test]
fn class_l_counts_no_name() {
    let clock = TestClock::at(1_700_000_000_000);
    let throttle = throttle(&clock);
    for _ in 0..700 {
        throttle.check(LimitClass::L, &name(1)).expect("class L has no rule for a name");
    }
}

#[test]
fn throttle_map_bound() {
    let clock = TestClock::at(1_700_000_000_000);
    let throttle = throttle(&clock);
    // The oldest key: refused.
    let oldest = name(0);
    for _ in 0..10 {
        throttle.fail(LimitClass::A, &oldest);
    }
    limited(throttle.check(LimitClass::A, &oldest));
    clock.advance(Duration::from_millis(1));
    for n in 1..=u32::try_from(MAX_KEYS).expect("fits") {
        throttle.fail(LimitClass::A, &name(n));
    }
    assert_eq!(MAX_KEYS, 100_000);
    assert_eq!(throttle.len(LimitClass::A, &oldest), MAX_KEYS);
    // The key with the oldest window left, and its counter with it.
    throttle.check(LimitClass::A, &oldest).expect("the oldest key was dropped");
    // The positive control: a new key that is full is refused, and the map stays at the bound.
    let newest = name(u32::MAX);
    for _ in 0..10 {
        throttle.fail(LimitClass::A, &newest);
    }
    limited(throttle.check(LimitClass::A, &newest));
    assert_eq!(throttle.len(LimitClass::A, &newest), MAX_KEYS);
    // Another map is not filled by this one.
    assert_eq!(throttle.len(LimitClass::A, &address("198.51.100.7")), 0);
}

/// Task 5c of plan test-e2e: a held throttle (`Throttles::Held`, the default of `ferrobase test-server`) allows each request
/// of each class of auth and counts nothing, also past each limit; class L (the package listeners, no limit of auth)
/// still counts. The twin, a counted throttle, refuses the same requests.
#[test]
fn a_held_throttle_allows_each_class_of_auth_and_counts_class_l() {
    let clock = TestClock::at(1_700_000_000_000);
    let counted = Throttle::with_throttles(&settings(), Arc::new(clock.clone()), Throttles::Counted);
    let held = Throttle::with_throttles(&settings(), Arc::new(clock.clone()), Throttles::Held);
    let (client, target, step) = (address("198.51.100.7"), name(1), ThrottleKey::Pending([7; 32]));
    let each_request =
        [(LimitClass::M, &client, 31), (LimitClass::M, &target, 4), (LimitClass::G, &client, 601), (LimitClass::R, &client, 3001)];
    for (class, key, requests) in each_request {
        for _ in 0..requests - 1 {
            held.check(class, key).expect("held");
            counted.check(class, key).expect("below the limit");
        }
        held.check(class, key).unwrap_or_else(|error| panic!("{class:?} held past the limit: {error}"));
        limited(counted.check(class, key));
    }
    let failures = [(LimitClass::A, &target, 10), (LimitClass::A, &client, 30), (LimitClass::T, &client, 30), (LimitClass::P, &step, 5)];
    for (class, key, failures) in failures {
        for _ in 0..failures {
            held.fail(class, key);
            counted.fail(class, key);
        }
        held.check(class, key).unwrap_or_else(|error| panic!("{class:?} held past the limit: {error}"));
        limited(counted.check(class, key));
    }
    for _ in 0..5 {
        assert!(!held.fail_locks(LimitClass::S, &client), "a held throttle starts no lock");
    }
    held.check(LimitClass::S, &client).expect("class S held");
    assert!(held.is_empty(), "a held throttle counts nothing of auth");
    let held_listener = held.with_rule(LimitClass::L, 2);
    held_listener.check(LimitClass::L, &client).expect("1");
    held_listener.check(LimitClass::L, &client).expect("2");
    limited(held_listener.check(LimitClass::L, &client));
}

/// Review 7, item 5: a request with more than one `Origin`, `Sec-Fetch-Site` or `Content-Type` is 400
/// `invalid_request`: the checks of spec 11.1 read one value of each.
#[tokio::test]
async fn repeated_check_headers_are_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let origin = "https://app.example.test";
    for (label, client) in [
        ("two origins", auth.http().with_origin(origin).with_origin("https://evil.test")),
        ("the same origin twice", auth.http().with_origin(origin).with_origin(origin)),
        ("two Sec-Fetch-Site", auth.http().with_header("Sec-Fetch-Site", "same-origin").with_header("Sec-Fetch-Site", "cross-site")),
        ("two Content-Type", auth.http().with_header("Content-Type", "application/json")),
    ] {
        for method in ["POST", "GET"] {
            let reply = client.send(method, ECHO, Some("application/json"), serde_json::to_vec(&echo_body()).expect("json")).await;
            assert_eq!(reply.status, 400, "{label} {method}: {reply:?}");
            assert_eq!(error_of(&reply).0, "invalid_request", "{label} {method}");
        }
    }
    // The positive control: one of each passes.
    let one = auth.http().with_origin(origin).with_header("Sec-Fetch-Site", "same-origin");
    assert_eq!(one.post(ECHO, &echo_body()).await.status, 200);
}

fn unknown_name(n: u32) -> ThrottleKey {
    let mut hash = [0_u8; 32];
    hash[..4].copy_from_slice(&n.to_be_bytes());
    ThrottleKey::UnknownName(hash)
}

/// Review 7, item 4: the failures of unknown names count in their own map, so that junk names never drop the counter
/// of a known user name. An unknown name has the same limit as a known one.
#[test]
fn unknown_names_cannot_drop_a_known_counter() {
    let clock = TestClock::at(1_700_000_000_000);
    let throttle = throttle(&clock);
    let alice = name(1);
    for _ in 0..10 {
        throttle.fail(LimitClass::A, &alice);
    }
    limited(throttle.check(LimitClass::A, &alice));
    clock.advance(Duration::from_millis(1));
    for n in 0..=u32::try_from(MAX_KEYS).expect("fits") {
        throttle.fail(LimitClass::A, &unknown_name(n));
    }
    assert_eq!(throttle.len(LimitClass::A, &unknown_name(0)), MAX_KEYS, "the map of unknown names is full");
    assert_eq!(throttle.len(LimitClass::A, &alice), 1, "the map of known names holds alice alone");
    limited(throttle.check(LimitClass::A, &alice));
    // The positive control: an unknown name is limited after the same count as a known one.
    let bob = unknown_name(u32::MAX);
    for _ in 0..9 {
        throttle.fail(LimitClass::A, &bob);
    }
    throttle.check(LimitClass::A, &bob).expect("9 failures pass");
    throttle.fail(LimitClass::A, &bob);
    limited(throttle.check(LimitClass::A, &bob));
}

/// Review Focus 3: odd input gets a code of spec 11.3, never a 500. Each later route task adds its rows.
#[tokio::test]
async fn odd_inputs_get_a_code() {
    // The table of routes has R1 to R4 (Task 9), with their method, path, auth and class.
    let routes: Vec<(&str, String, &str, RouteAuth, LimitClass)> =
        ROUTES.iter().map(|route| (route.id, route.method.to_string(), route.path, route.auth, route.limit)).collect();
    for expected in [
        ("R1", "GET".to_string(), "/config", RouteAuth::None, LimitClass::G),
        ("R2", "POST".to_string(), "/sign-in", RouteAuth::None, LimitClass::A),
        ("R3", "POST".to_string(), "/refresh", RouteAuth::Refresh, LimitClass::T),
        ("R4", "POST".to_string(), "/sign-out", RouteAuth::Refresh, LimitClass::G),
        ("R5", "POST".to_string(), "/sign-out-all", RouteAuth::Bearer, LimitClass::G),
        ("R6", "GET".to_string(), "/me", RouteAuth::Bearer, LimitClass::G),
        ("R7", "PATCH".to_string(), "/me", RouteAuth::Bearer, LimitClass::G),
        ("R8", "POST".to_string(), "/reauth", RouteAuth::Bearer, LimitClass::A),
        ("R9", "GET".to_string(), "/sessions", RouteAuth::Bearer, LimitClass::G),
        ("R10", "DELETE".to_string(), "/sessions/{id}", RouteAuth::Bearer, LimitClass::G),
        ("R11", "GET".to_string(), "/events", RouteAuth::Bearer, LimitClass::G),
        ("R12", "POST".to_string(), "/password/change", RouteAuth::Step, LimitClass::G),
        ("R13", "POST".to_string(), "/password/reset/request", RouteAuth::None, LimitClass::M),
        ("R14", "POST".to_string(), "/password/reset/confirm", RouteAuth::None, LimitClass::T),
        ("R15", "POST".to_string(), "/email/verify/request", RouteAuth::Bearer, LimitClass::M),
        ("R16", "POST".to_string(), "/email/verify/confirm", RouteAuth::None, LimitClass::T),
        ("R17", "POST".to_string(), "/email/change/request", RouteAuth::Step, LimitClass::M),
        ("R18", "POST".to_string(), "/email/change/confirm", RouteAuth::None, LimitClass::T),
        ("R45", "POST".to_string(), "/admin/users/{id}/password-reset", RouteAuth::Manager, LimitClass::M),
        ("R19", "POST".to_string(), "/invite/inspect", RouteAuth::None, LimitClass::T),
        ("R20", "POST".to_string(), "/invite/accept", RouteAuth::None, LimitClass::T),
        ("R21", "POST".to_string(), "/setup", RouteAuth::None, LimitClass::S),
        ("R22", "POST".to_string(), "/otp/request", RouteAuth::None, LimitClass::M),
        ("R23", "POST".to_string(), "/otp/verify", RouteAuth::None, LimitClass::A),
        ("R39", "GET".to_string(), "/admin/users", RouteAuth::Manager, LimitClass::G),
        ("R40", "POST".to_string(), "/admin/users", RouteAuth::Manager, LimitClass::M),
        ("R41", "POST".to_string(), "/admin/users/{id}/invite", RouteAuth::Manager, LimitClass::M),
        ("R42", "DELETE".to_string(), "/admin/users/{id}/invite", RouteAuth::Manager, LimitClass::G),
        ("R43", "PATCH".to_string(), "/admin/users/{id}", RouteAuth::Manager, LimitClass::G),
        ("R44", "DELETE".to_string(), "/admin/users/{id}", RouteAuth::Manager, LimitClass::G),
        ("R46", "POST".to_string(), "/admin/users/{id}/mfa-reset", RouteAuth::Manager, LimitClass::G),
        ("R47", "POST".to_string(), "/admin/users/{id}/sign-out", RouteAuth::Manager, LimitClass::G),
        ("R48", "GET".to_string(), "/admin/events", RouteAuth::EventReader, LimitClass::G),
        ("R24", "POST".to_string(), "/mfa/verify", RouteAuth::Pending, LimitClass::P),
        ("R25", "POST".to_string(), "/mfa/enrol/start", RouteAuth::Pending, LimitClass::P),
        ("R26", "POST".to_string(), "/mfa/enrol/confirm", RouteAuth::Pending, LimitClass::P),
        ("R27", "POST".to_string(), "/mfa/disable", RouteAuth::Step, LimitClass::G),
        ("R28", "POST".to_string(), "/mfa/recovery-codes", RouteAuth::Step, LimitClass::G),
        ("R49", "GET".to_string(), "/admin/settings", RouteAuth::Superuser, LimitClass::G),
        ("R50", "PATCH".to_string(), "/admin/settings", RouteAuth::Superuser, LimitClass::G),
        ("R29", "GET".to_string(), "/tokens", RouteAuth::Bearer, LimitClass::G),
        ("R30", "POST".to_string(), "/tokens", RouteAuth::Step, LimitClass::G),
        ("R31", "DELETE".to_string(), "/tokens/{id}", RouteAuth::Bearer, LimitClass::G),
        ("R32", "POST".to_string(), "/tokens/revoke-all", RouteAuth::Bearer, LimitClass::G),
        ("R33", "POST".to_string(), "/impersonate", RouteAuth::Superuser, LimitClass::G),
        ("R51", "GET".to_string(), "/admin/providers", RouteAuth::Superuser, LimitClass::G),
        ("R52", "PUT".to_string(), "/admin/providers/{id}", RouteAuth::Superuser, LimitClass::G),
        ("R53", "DELETE".to_string(), "/admin/providers/{id}", RouteAuth::Superuser, LimitClass::G),
        ("R34", "POST".to_string(), "/oauth/start", RouteAuth::None, LimitClass::T),
        ("R35", "GET".to_string(), "/oauth/go", RouteAuth::None, LimitClass::T),
        ("R36", "GET".to_string(), "/oauth/callback", RouteAuth::None, LimitClass::T),
        ("R37", "POST".to_string(), "/oauth/exchange", RouteAuth::None, LimitClass::T),
        ("R38", "DELETE".to_string(), "/identities/{id}", RouteAuth::Step, LimitClass::G),
        ("R54", "POST".to_string(), "/app-passwords", RouteAuth::Step, LimitClass::G),
        ("R55", "GET".to_string(), "/tokens/current", RouteAuth::Bearer, LimitClass::G),
        ("R56", "DELETE".to_string(), "/tokens/current", RouteAuth::Bearer, LimitClass::G),
        ("R57", "DELETE".to_string(), "/me", RouteAuth::Step, LimitClass::G),
    ] {
        assert!(routes.contains(&expected), "{expected:?} in {routes:?}");
    }
    // `guest` is the role that the positive control of R43 gives.
    let auth = TestAuth::start(SettingsPatch::default().set("auth.roles", "guest,member")).await;
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    struct Row {
        what: &'static str,
        path: String,
        body: Vec<u8>,
        headers: Vec<(&'static str, Vec<u8>)>,
        /// The status, and the code for an error.
        expected: (u16, Option<&'static str>),
    }
    let row = |what, body: Value, headers: Vec<(&'static str, Vec<u8>)>, expected| Row {
        what,
        path: ECHO.to_string(),
        body: json_body(body),
        headers,
        expected,
    };
    let rows = vec![
        row("a password of 257 bytes", json!({"name": "a", "password": "p".repeat(257)}), vec![], (400, Some("invalid_request"))),
        row("a name of 10 000 characters", json!({"name": "n".repeat(10_000)}), vec![], (400, Some("invalid_request"))),
        row("a User-Agent of 10 KiB", json!({"name": "a"}), vec![("User-Agent", vec![b'u'; 10 * 1024])], (200, None)),
        row(
            "an Authorization header that is not UTF-8",
            json!({"name": "a"}),
            vec![("Authorization", b"Bearer \xff\xfe".to_vec())],
            (401, Some("invalid_token")),
        ),
        row(
            "an Authorization header with no Bearer",
            json!({"name": "a"}),
            vec![("Authorization", b"Basic YTpi".to_vec())],
            (401, Some("invalid_token")),
        ),
        row("an empty bearer token", json!({"name": "a"}), vec![("Authorization", b"Bearer ".to_vec())], (401, Some("invalid_token"))),
        row(
            "X-Forwarded-For with text that is no address",
            json!({"name": "a"}),
            vec![("X-Forwarded-For", b"not an address".to_vec())],
            (200, None),
        ),
        row("a body that is a JSON array", json!(["a", "b"]), vec![], (400, Some("invalid_request"))),
        row("a body that is a JSON string", json!("a"), vec![], (400, Some("invalid_request"))),
        row("a field of the wrong type", json!({"name": 5, "password": "hunter2-secret"}), vec![], (400, Some("invalid_request"))),
        row("a missing field", json!({"password": "hunter2-secret"}), vec![], (400, Some("invalid_request"))),
        Row {
            what: "a route id that is not a ULID",
            path: format!("{ECHO}/not-a-ulid"),
            body: json_body(json!({"name": "a"})),
            headers: vec![],
            expected: (400, Some("invalid_request")),
        },
        Row {
            what: "a route id with a percent sequence that is not UTF-8",
            path: format!("{ECHO}/%ff%fe"),
            body: json_body(json!({"name": "a"})),
            headers: vec![],
            expected: (400, Some("invalid_request")),
        },
        Row {
            what: "a body that is not JSON",
            path: ECHO.into(),
            body: b"{name".to_vec(),
            headers: vec![],
            expected: (400, Some("invalid_request")),
        },
        Row {
            what: "a body that is not UTF-8",
            path: ECHO.into(),
            body: b"{\"name\": \"\xff\"}".to_vec(),
            headers: vec![],
            expected: (400, Some("invalid_request")),
        },
        Row { what: "an empty body", path: ECHO.into(), body: Vec::new(), headers: vec![], expected: (400, Some("invalid_request")) },
        row(
            "an Origin that is not UTF-8",
            json!({"name": "a"}),
            vec![("Origin", b"https://\xff.example".to_vec())],
            (403, Some("origin_refused")),
        ),
    ];
    // The routes of Task 9 (R2 to R4; R1 is a GET with no body: `config_route`).
    let route = |what, path: &str, body: Vec<u8>, headers: Vec<(&'static str, Vec<u8>)>, expected| Row {
        what,
        path: path.to_string(),
        body,
        headers,
        expected,
    };
    let rows = rows.into_iter().chain([
        route(
            "R2: a password of 257 bytes",
            "/api/auth/sign-in",
            json_body(json!({"name": "a@b.c", "password": "p".repeat(257)})),
            vec![],
            (400, Some("invalid_request")),
        ),
        route(
            "R2: a name of 10 000 characters",
            "/api/auth/sign-in",
            json_body(json!({"name": "n".repeat(10_000), "password": "hunter2-secret"})),
            vec![],
            (400, Some("invalid_request")),
        ),
        route("R2: a JSON array", "/api/auth/sign-in", json_body(json!(["a", "b"])), vec![], (400, Some("invalid_request"))),
        route("R2: no password", "/api/auth/sign-in", json_body(json!({"name": "a@b.c"})), vec![], (400, Some("invalid_request"))),
        route(
            "R2: a password that is a number",
            "/api/auth/sign-in",
            json_body(json!({"name": "a@b.c", "password": 5})),
            vec![],
            (400, Some("invalid_request")),
        ),
        route("R3: a JSON array", "/api/auth/refresh", json_body(json!([1])), vec![], (400, Some("invalid_request"))),
        route(
            "R3: a refresh token that is a number",
            "/api/auth/refresh",
            json_body(json!({"refreshToken": 5})),
            vec![],
            (400, Some("invalid_request")),
        ),
        route(
            "R3: a refresh token of 10 000 characters",
            "/api/auth/refresh",
            json_body(json!({"refreshToken": "t".repeat(10_000)})),
            vec![],
            (400, Some("invalid_request")),
        ),
        route("R3: no token at all", "/api/auth/refresh", json_body(json!({})), vec![], (401, Some("invalid_refresh"))),
        route("R4: a body that is not JSON", "/api/auth/sign-out", b"{x".to_vec(), vec![], (400, Some("invalid_request"))),
        route(
            "R4: an Authorization header with no Bearer",
            "/api/auth/sign-out",
            json_body(json!({})),
            vec![("Authorization", b"Basic YTpi".to_vec())],
            (401, Some("invalid_token")),
        ),
        route(
            "R4: a bearer that is no JWT",
            "/api/auth/sign-out",
            json_body(json!({})),
            vec![("Authorization", b"Bearer hunter2-secret".to_vec())],
            (401, Some("invalid_token")),
        ),
    ]);
    let rows: Vec<Row> = rows.collect();
    assert!(rows.len() >= 7);
    for row in rows {
        let mut client = auth.http();
        for (name, value) in &row.headers {
            client = client.with_header(name, value);
        }
        let reply = client.send("POST", &row.path, Some("application/json"), row.body.clone()).await;
        assert!(reply.status < 500, "{}: {reply:?}", row.what);
        assert_eq!(reply.status, row.expected.0, "{}: {reply:?}", row.what);
        match row.expected.1 {
            Some(expected) => {
                let (code, message, _) = error_of(&reply);
                assert!(CODES.contains(&code.as_str()), "{}: {code}", row.what);
                assert_eq!(code, expected, "{}", row.what);
                assert!(!message.contains("hunter2"), "{}: the message holds a value: {message}", row.what);
            }
            None => {
                let body = reply.json();
                let agent = body["userAgent"].as_str().expect("userAgent");
                assert!(agent.chars().count() <= 256, "{}: {} characters", row.what, agent.chars().count());
                assert_eq!(body["clientAddress"], "127.0.0.1", "{}", row.what);
            }
        }
    }
    // The routes of Task 10 (R5 to R11), with their own method; a row with `signed` has the access token of a user, so
    // that the body or the path is what fails.
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let bad_bearer = vec![("Authorization", b"Bearer hunter2-secret".to_vec())];
    /// A row: what, the method, the path, the body, with the user's token, more headers, the status and the code.
    type AccountRow = (&'static str, &'static str, String, Vec<u8>, bool, Vec<(&'static str, Vec<u8>)>, (u16, &'static str));
    let account_rows: Vec<AccountRow> = vec![
        ("R5: a JSON array", "POST", "/api/auth/sign-out-all".into(), json_body(json!([1])), true, vec![], (400, "invalid_request")),
        (
            "R5: apiTokens that is text",
            "POST",
            "/api/auth/sign-out-all".into(),
            json_body(json!({"apiTokens": "yes"})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        ("R5: no bearer", "POST", "/api/auth/sign-out-all".into(), json_body(json!({})), false, vec![], (401, "invalid_token")),
        ("R6: a bearer that is no JWT", "GET", "/api/auth/me".into(), Vec::new(), false, bad_bearer.clone(), (401, "invalid_token")),
        ("R6: no bearer", "GET", "/api/auth/me".into(), Vec::new(), false, vec![], (401, "invalid_token")),
        (
            "R7: a name of 10 000 characters",
            "PATCH",
            "/api/auth/me".into(),
            json_body(json!({"name": "n".repeat(10_000)})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        (
            "R7: a name that is a number",
            "PATCH",
            "/api/auth/me".into(),
            json_body(json!({"name": 5})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        ("R7: a JSON array", "PATCH", "/api/auth/me".into(), json_body(json!(["a"])), true, vec![], (400, "invalid_request")),
        ("R57: no bearer", "DELETE", "/api/auth/me".into(), Vec::new(), false, vec![], (401, "invalid_token")),
        ("R57: an unknown query key", "DELETE", "/api/auth/me?hunter2=1".into(), Vec::new(), true, vec![], (400, "invalid_request")),
        ("R57: a transferTo", "DELETE", "/api/auth/me?transferTo=x".into(), Vec::new(), true, vec![], (400, "invalid_request")),
        (
            "R57: a dryRun that is no boolean",
            "DELETE",
            "/api/auth/me?dryRun=hunter2".into(),
            Vec::new(),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        (
            "R57: options that are text",
            "DELETE",
            "/api/auth/me".into(),
            json_body(json!({"options": "hunter2"})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        (
            "R8: a password of 257 bytes",
            "POST",
            "/api/auth/reauth".into(),
            json_body(json!({"password": "p".repeat(257)})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        (
            "R8: a password that is a number",
            "POST",
            "/api/auth/reauth".into(),
            json_body(json!({"password": 5})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        // The ruling after Task 27 (item 3): one first factor only.
        (
            "R8: a password and an otpId with its code",
            "POST",
            "/api/auth/reauth".into(),
            json_body(json!({"password": "hunter2-secret", "otpId": "A".repeat(22), "code": "123456"})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        (
            "R8: a password and an otpId with no code",
            "POST",
            "/api/auth/reauth".into(),
            json_body(json!({"password": "hunter2-secret", "otpId": "A".repeat(22)})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        (
            "R8: no bearer",
            "POST",
            "/api/auth/reauth".into(),
            json_body(json!({"password": "hunter2-secret"})),
            false,
            vec![],
            (401, "invalid_token"),
        ),
        ("R9: a bearer that is no JWT", "GET", "/api/auth/sessions".into(), Vec::new(), false, bad_bearer.clone(), (401, "invalid_token")),
        (
            "R10: an id that is no session id",
            "DELETE",
            "/api/auth/sessions/not-a-session".into(),
            Vec::new(),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        ("R10: an id that is not UTF-8", "DELETE", "/api/auth/sessions/%ff%fe".into(), Vec::new(), true, vec![], (400, "invalid_request")),
        (
            "R10: an id of 10 000 characters",
            "DELETE",
            format!("/api/auth/sessions/{}", "A".repeat(10_000)),
            Vec::new(),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        (
            "R10: an unknown session",
            "DELETE",
            "/api/auth/sessions/AAAAAAAAAAAAAAAAAAAAAA".into(),
            Vec::new(),
            true,
            vec![],
            (404, "not_found"),
        ),
        ("R10: no bearer", "DELETE", format!("/api/auth/sessions/{}", signed.session), Vec::new(), false, vec![], (401, "invalid_token")),
        ("R11: a limit that is text", "GET", "/api/auth/events?limit=abc".into(), Vec::new(), true, vec![], (400, "invalid_request")),
        ("R11: a limit over 100", "GET", "/api/auth/events?limit=101".into(), Vec::new(), true, vec![], (400, "invalid_request")),
        ("R11: a limit of 0", "GET", "/api/auth/events?limit=0".into(), Vec::new(), true, vec![], (400, "invalid_request")),
        (
            "R11: a huge limit",
            "GET",
            format!("/api/auth/events?limit={}", "9".repeat(40)),
            Vec::new(),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        ("R11: a negative before", "GET", "/api/auth/events?before=-1".into(), Vec::new(), true, vec![], (400, "invalid_request")),
        ("R11: an unknown parameter", "GET", "/api/auth/events?after=1".into(), Vec::new(), true, vec![], (400, "invalid_request")),
        ("R11: no bearer", "GET", "/api/auth/events".into(), Vec::new(), false, vec![], (401, "invalid_token")),
    ];
    assert!(!account_rows.is_empty());
    for (what, method, path, body, with_token, headers, (status, expected)) in account_rows {
        let mut client = auth.http();
        if with_token {
            client = client.with_bearer(&signed.access_token);
        }
        for (name, value) in &headers {
            client = client.with_header(name, value);
        }
        let reply = client.send(method, &path, Some("application/json"), body).await;
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    // The positive controls of the rows above: each route with right input.
    let bearer = auth.http().with_bearer(&signed.access_token);
    for (method, path, body) in [
        ("GET", "/api/auth/me", Vec::new()),
        ("PATCH", "/api/auth/me", json_body(json!({"name": "Alice"}))),
        ("POST", "/api/auth/reauth", json_body(json!({"password": user.password}))),
        ("GET", "/api/auth/sessions", Vec::new()),
        ("GET", "/api/auth/events?limit=100&before=1000", Vec::new()),
    ] {
        let reply = bearer.send(method, path, Some("application/json"), body).await;
        assert_eq!(reply.status, 200, "{method} {path}: {reply:?}");
    }
    let path = format!("/api/auth/sessions/{}", signed.session);
    assert_eq!(bearer.send("DELETE", &path, Some("application/json"), Vec::new()).await.status, 204);
    config_odd_inputs(&auth).await;
    admin_odd_inputs(&auth, &bad_bearer).await;
    invite_odd_inputs(&auth).await;
    mail_odd_inputs(&auth).await;
    mfa_odd_inputs(&auth).await;
    otp_odd_inputs().await;
    token_odd_inputs(&auth).await;
    impersonate_odd_inputs(&auth).await;
    provider_odd_inputs(&auth).await;
    oauth_odd_inputs().await;
    // The positive control: the right input passes, with a ULID id and a bearer.
    let id = ferrobase_data::test_id("alice");
    let reply = auth.http().with_bearer("some-token").post(&format!("{ECHO}/{id}"), &echo_body()).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    assert_eq!(body["id"], id.as_str());
    assert_eq!(body["bearer"], true);
    assert_eq!(body["storedAddress"], "127.0.0.0/24");
}

/// The part of `odd_inputs_get_a_code` for R1 (plan Task 36: each route has a row). R1 reads no input: odd input
/// that it may ignore gets the config, and another method gets a code of spec 11.3, never a 500.
async fn config_odd_inputs(auth: &TestAuth) {
    /// The label, the method, the path, the body, the headers, and the status with the code of an error.
    type ConfigRow = (&'static str, &'static str, &'static str, Vec<u8>, Vec<(&'static str, Vec<u8>)>, (u16, &'static str));
    let rows: Vec<ConfigRow> = vec![
        ("R1: a User-Agent of 10 KiB", "GET", "/api/auth/config", Vec::new(), vec![("User-Agent", vec![b'u'; 10 * 1024])], (200, "")),
        (
            "R1: an Authorization header that is not UTF-8",
            "GET",
            "/api/auth/config",
            Vec::new(),
            vec![("Authorization", b"Bearer \xff\xfe".to_vec())],
            (200, ""),
        ),
        ("R1: an unknown parameter", "GET", "/api/auth/config?x=%ff", Vec::new(), vec![], (200, "")),
        ("R1: a body that is a JSON array", "GET", "/api/auth/config", b"[1]".to_vec(), vec![], (200, "")),
        ("R1: another method", "POST", "/api/auth/config", b"{}".to_vec(), vec![], (404, "not_found")),
    ];
    for (what, method, path, body, headers, (status, expected)) in rows {
        let mut client = auth.http();
        for (name, value) in &headers {
            client = client.with_header(name, value);
        }
        let reply = client.send(method, path, Some("application/json"), body).await;
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        if status == 200 {
            assert!(reply.json()["passwordMinLength"].is_number(), "{what}: the config: {reply:?}");
        } else {
            let (code, _, _) = error_of(&reply);
            assert!(CODES.contains(&code.as_str()), "{what}: {code}");
            assert_eq!(code, expected, "{what}");
        }
    }
}

/// The part of `odd_inputs_get_a_code` for the routes of Task 32 (R51 to R53), with a superuser's new session (a fresh
/// proof, so step-up passes), and the positive controls. A `github` provider reads no discovery document.
async fn provider_odd_inputs(auth: &TestAuth) {
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    let root = auth.make_superuser().await;
    let signed = auth.sign_in(&root).await;
    let member = auth.make_user("member").await;
    let member = auth.sign_in(&member).await;
    let good = || json!({"kind": "github", "name": "GitHub", "clientId": "c1", "clientSecret": "hunter2-secret", "enabled": true});
    let with = |field: &str, value: Value| {
        let mut body = good();
        body[field] = value;
        body
    };
    let path = "/api/auth/admin/providers/gh";
    /// What, the method, the path, the body, the bearer, the status and the code.
    type ProviderRow = (&'static str, &'static str, String, Vec<u8>, Option<String>, (u16, &'static str));
    let root_bearer = Some(signed.access_token.clone());
    let rows: Vec<ProviderRow> = vec![
        ("R51: no bearer", "GET", "/api/auth/admin/providers".into(), Vec::new(), None, (401, "invalid_token")),
        ("R51: a member", "GET", "/api/auth/admin/providers".into(), Vec::new(), Some(member.access_token.clone()), (403, "forbidden")),
        ("R52: no bearer", "PUT", path.into(), json_body(good()), None, (401, "invalid_token")),
        ("R52: a member", "PUT", path.into(), json_body(good()), Some(member.access_token.clone()), (403, "forbidden")),
        ("R52: a JSON array", "PUT", path.into(), json_body(json!(["a"])), root_bearer.clone(), (400, "invalid_request")),
        ("R52: no kind", "PUT", path.into(), json_body(with("kind", Value::Null)), root_bearer.clone(), (400, "invalid_request")),
        (
            "R52: an unknown kind",
            "PUT",
            path.into(),
            json_body(with("kind", json!("hunter2"))),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        (
            "R52: a name of 10 000 characters",
            "PUT",
            path.into(),
            json_body(with("name", json!("n".repeat(10_000)))),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        (
            "R52: a clientSecret that is a number",
            "PUT",
            path.into(),
            json_body(with("clientSecret", json!(5))),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        (
            "R52: a clientId of 10 000 characters",
            "PUT",
            path.into(),
            json_body(with("clientId", json!("c".repeat(10_000)))),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        (
            "R52: scopes with a control character",
            "PUT",
            path.into(),
            json_body(with("scopes", json!("a\nb"))),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        ("R52: an unknown field", "PUT", path.into(), json_body(with("hunter2", json!(1))), root_bearer.clone(), (400, "invalid_request")),
        ("R52: no enabled", "PUT", path.into(), json_body(with("enabled", Value::Null)), root_bearer.clone(), (400, "invalid_request")),
        (
            "R52: an oidc issuer that is no URL",
            "PUT",
            path.into(),
            json_body(
                json!({"kind": "oidc", "name": "x", "issuer": "hunter2 not a url", "clientId": "c", "clientSecret": "s", "enabled": true}),
            ),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        (
            "R52: an oidc provider with no issuer",
            "PUT",
            path.into(),
            json_body(json!({"kind": "oidc", "name": "x", "clientId": "c", "clientSecret": "s", "enabled": true})),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        (
            "R52: an id with a capital",
            "PUT",
            "/api/auth/admin/providers/Gh".into(),
            json_body(good()),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        (
            "R52: an id of 33 characters",
            "PUT",
            format!("/api/auth/admin/providers/{}", "g".repeat(33)),
            json_body(good()),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        (
            "R52: an id that is not UTF-8",
            "PUT",
            "/api/auth/admin/providers/%ff".into(),
            json_body(good()),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        ("R53: no bearer", "DELETE", path.into(), Vec::new(), None, (401, "invalid_token")),
        (
            "R53: an id with a dash",
            "DELETE",
            "/api/auth/admin/providers/g-h".into(),
            Vec::new(),
            root_bearer.clone(),
            (400, "invalid_request"),
        ),
        ("R53: an unknown id", "DELETE", "/api/auth/admin/providers/nobody".into(), Vec::new(), root_bearer.clone(), (404, "not_found")),
    ];
    for (what, method, path, body, bearer, (status, expected)) in rows {
        let mut client = auth.http();
        if let Some(bearer) = &bearer {
            client = client.with_bearer(bearer);
        }
        let reply = client.send(method, &path, Some("application/json"), body).await;
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    let root = auth.http().with_bearer(&signed.access_token);
    let put = root.send("PUT", path, Some("application/json"), json_body(good())).await;
    assert_eq!(put.status, 200, "the positive control of R52: {put:?}");
    assert_eq!(root.get("/api/auth/admin/providers").await.status, 200, "the positive control of R51");
    assert_eq!(root.send("DELETE", path, Some("application/json"), Vec::new()).await.status, 204, "the positive control of R53");
}

/// The part of `odd_inputs_get_a_code` for the routes of Task 33 (R34 to R38), on a server with the return template
/// and the `oidc` provider `test`, and the positive controls. R35 answers a failure as plain text; R36 answers each
/// failure as a redirect with `#error=`.
async fn oauth_odd_inputs() {
    use ferrobase_auth::test_provider::{Browser, TEST_OAUTH_RETURN, TestProvider, fragment, pkce};
    let auth = TestAuth::start(SettingsPatch::default().set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)).await;
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    auth.oidc_provider(&provider, "test").await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    let long = "h".repeat(10_000);
    let challenge = pkce().1;
    let start = |more: Value| {
        let mut body = json!({"provider": "test", "purpose": "sign_in", "clientChallenge": challenge});
        if let (Some(body), Value::Object(more)) = (body.as_object_mut(), more) {
            body.extend(more);
        }
        json_body(body)
    };
    let verifier = pkce().0;
    let (start_path, exchange_path) = ("/api/auth/oauth/start", "/api/auth/oauth/exchange");
    /// What, the method, the path, the body, with the user's token, the status and the code.
    type OauthRow = (&'static str, &'static str, String, Vec<u8>, bool, (u16, &'static str));
    let rows: Vec<OauthRow> = vec![
        ("R34: a JSON array", "POST", start_path.into(), json_body(json!(["a"])), false, (400, "invalid_request")),
        (
            "R34: no provider",
            "POST",
            start_path.into(),
            json_body(json!({"purpose": "sign_in", "clientChallenge": challenge})),
            false,
            (400, "invalid_request"),
        ),
        (
            "R34: a provider of 10 000 characters",
            "POST",
            start_path.into(),
            start(json!({"provider": long})),
            false,
            (400, "invalid_request"),
        ),
        ("R34: an unknown purpose", "POST", start_path.into(), start(json!({"purpose": "hunter2"})), false, (400, "invalid_request")),
        (
            "R34: a challenge of 10 000 characters",
            "POST",
            start_path.into(),
            start(json!({"clientChallenge": long})),
            false,
            (400, "invalid_request"),
        ),
        (
            "R34: a challenge that is not base64url",
            "POST",
            start_path.into(),
            start(json!({"clientChallenge": "*".repeat(43)})),
            false,
            (400, "invalid_request"),
        ),
        ("R34: native that is text", "POST", start_path.into(), start(json!({"native": "yes"})), false, (400, "invalid_request")),
        ("R34: an unknown field", "POST", start_path.into(), start(json!({"hunter2": 1})), false, (400, "invalid_request")),
        (
            "R34: an invite token for a sign-in",
            "POST",
            start_path.into(),
            start(json!({"inviteToken": "fb_invite_x"})),
            false,
            (400, "invalid_request"),
        ),
        ("R34: an invite with no token", "POST", start_path.into(), start(json!({"purpose": "invite"})), false, (400, "invalid_request")),
        ("R34: a link with no bearer", "POST", start_path.into(), start(json!({"purpose": "link"})), false, (401, "invalid_token")),
        ("R34: a reauth with no bearer", "POST", start_path.into(), start(json!({"purpose": "reauth"})), false, (401, "invalid_token")),
        ("R37: a JSON array", "POST", exchange_path.into(), json_body(json!(["a"])), false, (400, "invalid_request")),
        ("R37: no code", "POST", exchange_path.into(), json_body(json!({"clientVerifier": verifier})), false, (400, "invalid_request")),
        (
            "R37: a code that is a number",
            "POST",
            exchange_path.into(),
            json_body(json!({"code": 5, "clientVerifier": verifier})),
            false,
            (400, "invalid_request"),
        ),
        (
            "R37: a code of 10 000 characters",
            "POST",
            exchange_path.into(),
            json_body(json!({"code": long, "clientVerifier": verifier})),
            false,
            (400, "invalid_request"),
        ),
        (
            "R37: an unknown code",
            "POST",
            exchange_path.into(),
            json_body(json!({"code": "fb_code_hunter2", "clientVerifier": verifier})),
            false,
            (400, "invalid_token"),
        ),
        (
            "R37: a short verifier",
            "POST",
            exchange_path.into(),
            json_body(json!({"code": "fb_code_x", "clientVerifier": "abc"})),
            false,
            (400, "invalid_request"),
        ),
        (
            "R37: a verifier of 10 000 characters",
            "POST",
            exchange_path.into(),
            json_body(json!({"code": "fb_code_x", "clientVerifier": long})),
            false,
            (400, "invalid_request"),
        ),
        (
            "R37: a name of 10 000 characters",
            "POST",
            exchange_path.into(),
            json_body(json!({"code": "fb_code_x", "clientVerifier": verifier, "name": long})),
            false,
            (400, "invalid_request"),
        ),
        (
            "R37: an unknown field",
            "POST",
            exchange_path.into(),
            json_body(json!({"code": "fb_code_x", "clientVerifier": verifier, "hunter2": 1})),
            false,
            (400, "invalid_request"),
        ),
        ("R38: no bearer", "DELETE", format!("/api/auth/identities/{}", "A".repeat(22)), Vec::new(), false, (401, "invalid_token")),
        ("R38: an id of another form", "DELETE", "/api/auth/identities/hunter2".into(), Vec::new(), true, (400, "invalid_request")),
        ("R38: an id that is not UTF-8", "DELETE", "/api/auth/identities/%ff".into(), Vec::new(), true, (400, "invalid_request")),
        ("R38: an unknown id", "DELETE", format!("/api/auth/identities/{}", "A".repeat(22)), Vec::new(), true, (404, "not_found")),
    ];
    for (what, method, path, body, with_token, (status, expected)) in rows {
        let mut client = auth.http();
        if with_token {
            client = client.with_bearer(&signed.access_token);
        }
        let reply = client.send(method, &path, Some("application/json"), body).await;
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    // R35: each failure is 400 as plain text, with no value of the request.
    for (what, path) in [
        ("R35: no flow", "/api/auth/oauth/go".to_string()),
        ("R35: a flow of 10 000 characters", format!("/api/auth/oauth/go?flow={long}")),
        ("R35: an unknown flow", format!("/api/auth/oauth/go?flow={}", "h".repeat(43))),
        ("R35: a flow that is not UTF-8", "/api/auth/oauth/go?flow=%ff%fe".to_string()),
        ("R35: a flow two times", format!("/api/auth/oauth/go?flow={0}&flow={0}", "h".repeat(43))),
    ] {
        let reply = auth.http().get(&path).await;
        assert_eq!(reply.status, 400, "{what}: {reply:?}");
        assert!(reply.header("content-type").is_some_and(|value| value.starts_with("text/plain")), "{what}: {reply:?}");
        assert!(!String::from_utf8_lossy(&reply.body).contains("hhhh"), "{what}");
    }
    // R36: each failure is a redirect to the app with `#error=`.
    for (what, path) in [
        ("R36: no state", "/api/auth/oauth/callback?code=x".to_string()),
        ("R36: a state of 10 000 characters", format!("/api/auth/oauth/callback?code=x&state={long}")),
        ("R36: a code of 10 000 characters", format!("/api/auth/oauth/callback?code={long}&state={}", "h".repeat(43))),
        ("R36: a query that is not UTF-8", "/api/auth/oauth/callback?code=%ff&state=%fe".to_string()),
    ] {
        let reply = auth.http().get(&path).await;
        assert_eq!(reply.status, 302, "{what}: {reply:?}");
        assert_eq!(fragment(reply.header("location").expect("a redirect"))["error"], "invalid_token", "{what}");
    }
    // The positive controls: a whole flow, and R38 on a linked identity of a user with a password.
    provider.set_person("odd-subject", json!({}));
    let linked = auth.oauth_run("test", "link", Some(&signed.access_token), json!({}), json!({})).await;
    assert_eq!(linked.status, 200, "{linked:?}");
    let id = linked.json()["identity"]["id"].as_str().expect("an id").to_string();
    let mut browser = Browser::new();
    let (verifier, challenge) = pkce();
    let started = auth.http().post(start_path, &json!({"provider": "test", "purpose": "sign_in", "clientChallenge": challenge})).await;
    let code = browser.follow(&auth, started.json()["url"].as_str().expect("the URL")).await["code"].clone();
    let session = auth.http().post(exchange_path, &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(session.status, 200, "{session:?}");
    let path = format!("/api/auth/identities/{id}");
    let removed = auth.http().with_bearer(&signed.access_token).send("DELETE", &path, Some("application/json"), Vec::new()).await;
    assert_eq!(removed.status, 204, "{removed:?}");
}

/// The part of `odd_inputs_get_a_code` for the route of Task 31 (R33), with a superuser's new session, and the positive
/// control.
async fn impersonate_odd_inputs(auth: &TestAuth) {
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    let root = auth.make_superuser().await;
    let signed = auth.sign_in(&root).await;
    let long = "u".repeat(10_000);
    /// What, the body, with the token, the status and the code.
    type ImpersonateRow = (&'static str, Vec<u8>, bool, (u16, &'static str));
    let rows: Vec<ImpersonateRow> = vec![
        ("R33: no bearer", json_body(json!({"user": ferrobase_data::test_id("x")})), false, (401, "invalid_token")),
        ("R33: a JSON array", json_body(json!(["a"])), true, (400, "invalid_request")),
        ("R33: no user", json_body(json!({})), true, (400, "invalid_request")),
        ("R33: a user that is a number", json_body(json!({"user": 5})), true, (400, "invalid_request")),
        ("R33: a user that is no ULID", json_body(json!({"user": "hunter2"})), true, (400, "invalid_request")),
        ("R33: a user of 10 000 characters", json_body(json!({"user": long})), true, (400, "invalid_request")),
        ("R33: an unknown field", json_body(json!({"user": ferrobase_data::test_id("x"), "hunter2": 1})), true, (400, "invalid_request")),
        ("R33: an unknown user", json_body(json!({"user": ferrobase_data::test_id("nobody")})), true, (422, "invalid_target")),
    ];
    for (what, body, with_token, (status, expected)) in rows {
        let mut client = auth.http();
        if with_token {
            client = client.with_bearer(&signed.access_token);
        }
        let reply = client.send("POST", "/api/auth/impersonate", Some("application/json"), body).await;
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    let member = auth.make_user("member").await;
    let started = auth.http().with_bearer(&signed.access_token).post("/api/auth/impersonate", &json!({"user": member.id})).await;
    assert_eq!(started.status, 200, "the positive control: {started:?}");
}

/// The part of `odd_inputs_get_a_code` for the routes of Task 28 (R29 to R32), the create of an app password (R54,
/// plan dav-1a) and the routes of the calling API token (R55, R56: a session is refused), with a user's new session,
/// and the positive controls (R55 and R56 with a token: `tests/token_current.rs`).
async fn token_odd_inputs(auth: &TestAuth) {
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let long = "n".repeat(10_000);
    /// What, the method, the path, the body, with the token, the status and the code.
    type TokenRow = (&'static str, &'static str, String, Vec<u8>, bool, (u16, &'static str));
    let make =
        |what, body: Value, status, code| -> TokenRow { (what, "POST", "/api/auth/tokens".into(), json_body(body), true, (status, code)) };
    let app = |what, body: Value, status, code| -> TokenRow {
        (what, "POST", "/api/auth/app-passwords".into(), json_body(body), true, (status, code))
    };
    let rows: Vec<TokenRow> = vec![
        ("R29: no bearer", "GET", "/api/auth/tokens".into(), Vec::new(), false, (401, "invalid_token")),
        make("R30: a JSON array", json!(["a"]), 400, "invalid_request"),
        make("R30: a name that is a number", json!({"name": 5, "scopes": ["read"]}), 400, "invalid_request"),
        make("R30: a name of 10 000 characters", json!({"name": long, "scopes": ["read"]}), 400, "invalid_request"),
        make("R30: an empty name", json!({"name": "", "scopes": ["read"]}), 400, "invalid_request"),
        make("R30: no scopes", json!({"name": "a"}), 400, "invalid_request"),
        make("R30: scopes that are text", json!({"name": "a", "scopes": "read"}), 400, "invalid_request"),
        make("R30: an empty list of scopes", json!({"name": "a", "scopes": []}), 422, "invalid_scope"),
        make("R30: an unknown scope", json!({"name": "a", "scopes": ["hunter2"]}), 422, "invalid_scope"),
        make("R30: a scope two times", json!({"name": "a", "scopes": ["read", "read"]}), 422, "invalid_scope"),
        make("R30: days that are text", json!({"name": "a", "scopes": ["read"], "expiresInDays": "x"}), 400, "invalid_request"),
        make("R30: negative days", json!({"name": "a", "scopes": ["read"], "expiresInDays": -1}), 400, "invalid_request"),
        make("R30: too many days", json!({"name": "a", "scopes": ["read"], "expiresInDays": 100_000}), 400, "invalid_request"),
        make("R30: an unknown field", json!({"name": "a", "scopes": ["read"], "hunter2": 1}), 400, "invalid_request"),
        (
            "R30: no bearer",
            "POST",
            "/api/auth/tokens".into(),
            json_body(json!({"name": "a", "scopes": ["read"]})),
            false,
            (401, "invalid_token"),
        ),
        ("R31: an id that is no token id", "DELETE", "/api/auth/tokens/NOT-AN-ID".into(), Vec::new(), true, (400, "invalid_request")),
        ("R31: an id of 10 000 characters", "DELETE", format!("/api/auth/tokens/{long}"), Vec::new(), true, (400, "invalid_request")),
        ("R31: an unknown token", "DELETE", "/api/auth/tokens/abcdefghij12".into(), Vec::new(), true, (404, "not_found")),
        ("R31: no bearer", "DELETE", "/api/auth/tokens/abcdefghij12".into(), Vec::new(), false, (401, "invalid_token")),
        ("R32: no bearer", "POST", "/api/auth/tokens/revoke-all".into(), Vec::new(), false, (401, "invalid_token")),
        app("R54: a JSON array", json!(["a"]), 400, "invalid_request"),
        app("R54: a name that is a number", json!({"name": 5}), 400, "invalid_request"),
        app("R54: a name of 10 000 characters", json!({"name": long}), 400, "invalid_request"),
        app("R54: scopes that are text", json!({"name": "a", "scopes": "dav"}), 400, "invalid_request"),
        app("R54: an unknown scope", json!({"name": "a", "scopes": ["hunter2"]}), 422, "invalid_scope"),
        app("R54: an unknown field", json!({"name": "a", "hunter2": 1}), 400, "invalid_request"),
        ("R54: no bearer", "POST", "/api/auth/app-passwords".into(), json_body(json!({"name": "a"})), false, (401, "invalid_token")),
        ("R55: no bearer", "GET", "/api/auth/tokens/current".into(), Vec::new(), false, (401, "invalid_token")),
        ("R55: a session", "GET", "/api/auth/tokens/current".into(), Vec::new(), true, (403, "not_allowed")),
        ("R56: no bearer", "DELETE", "/api/auth/tokens/current".into(), Vec::new(), false, (401, "invalid_token")),
        ("R56: a session", "DELETE", "/api/auth/tokens/current".into(), Vec::new(), true, (403, "not_allowed")),
    ];
    for (what, method, path, body, with_token, (status, expected)) in rows {
        let mut client = auth.http();
        if with_token {
            client = client.with_bearer(&signed.access_token);
        }
        let reply = client.send(method, &path, Some("application/json"), body).await;
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    // The positive controls.
    let bearer = auth.http().with_bearer(&signed.access_token);
    let made = bearer.post("/api/auth/tokens", &json!({"name": "a", "scopes": ["read"], "expiresInDays": 30})).await;
    assert_eq!(made.status, 200, "{made:?}");
    let id = made.json()["id"].as_str().expect("an id").to_string();
    assert_eq!(bearer.get("/api/auth/tokens").await.status, 200);
    assert_eq!(bearer.send("DELETE", &format!("/api/auth/tokens/{id}"), Some("application/json"), Vec::new()).await.status, 204);
    assert_eq!(bearer.send("POST", "/api/auth/tokens/revoke-all", Some("application/json"), Vec::new()).await.status, 204);
    let app = bearer.post("/api/auth/app-passwords", &json!({"name": "a", "scopes": ["dav"]})).await;
    assert_eq!(app.status, 200, "{app:?}");
}

/// The part of `odd_inputs_get_a_code` for the routes of Task 27 (R22, R23), on a server of its own with OTP on, and
/// the positive control: R22 and R23 with the code of the mail give a session.
async fn otp_odd_inputs() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.otp.enabled", "true")).await;
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    let long = "h".repeat(10_000);
    let id = "A".repeat(22);
    let rows: Vec<(&str, &str, Value, (u16, &str))> = vec![
        ("R22: a JSON array", "/api/auth/otp/request", json!(["a"]), (400, "invalid_request")),
        ("R22: an email that is a number", "/api/auth/otp/request", json!({"email": 5}), (400, "invalid_request")),
        ("R22: an email of 10 000 characters", "/api/auth/otp/request", json!({"email": long}), (400, "invalid_request")),
        ("R22: an unknown field", "/api/auth/otp/request", json!({"email": "a@example.test", "hunter2": 1}), (400, "invalid_request")),
        ("R22: no email", "/api/auth/otp/request", json!({}), (400, "invalid_request")),
        ("R23: a JSON array", "/api/auth/otp/verify", json!(["a"]), (400, "invalid_request")),
        ("R23: no code", "/api/auth/otp/verify", json!({"otpId": id}), (400, "invalid_request")),
        ("R23: an otpId that is a number", "/api/auth/otp/verify", json!({"otpId": 5, "code": "123456"}), (400, "invalid_request")),
        ("R23: an otpId of 10 000 characters", "/api/auth/otp/verify", json!({"otpId": long, "code": "123456"}), (400, "invalid_request")),
        ("R23: a code of 10 000 characters", "/api/auth/otp/verify", json!({"otpId": id, "code": long}), (400, "invalid_request")),
        ("R23: an unknown field", "/api/auth/otp/verify", json!({"otpId": id, "code": "1", "hunter2": 1}), (400, "invalid_request")),
        ("R23: an unknown otpId", "/api/auth/otp/verify", json!({"otpId": id, "code": "123456"}), (401, "invalid_code")),
        ("R23: a code that is no digits", "/api/auth/otp/verify", json!({"otpId": id, "code": "hunter"}), (401, "invalid_code")),
    ];
    for (what, path, body, (status, expected)) in rows {
        let reply = auth.http().send("POST", path, Some("application/json"), json_body(body)).await;
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    let user = auth.make_user("member").await;
    let requested = auth.http().post("/api/auth/otp/request", &json!({"email": user.email})).await;
    assert_eq!(requested.status, 200, "{requested:?}");
    let otp_id = requested.json()["otpId"].as_str().expect("an otpId").to_string();
    auth.auth().mails_settled().await;
    let mails = auth.mails().await;
    let text = &mails.iter().rev().find(|mail| mail.to == user.email).expect("the OTP mail").text;
    let code = text.split(|c: char| !c.is_ascii_digit()).find(|run| run.len() == 6).expect("the code").to_string();
    let signed = auth.http().post("/api/auth/otp/verify", &json!({"otpId": otp_id, "code": code})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
}

/// The part of `odd_inputs_get_a_code` for the routes of Task 21 (R19 to R21, R40 to R42), with a superuser's token
/// for R40 to R42, and the positive controls. A superuser exists already, so R21 is `not_found` after its body parses.
async fn invite_odd_inputs(auth: &TestAuth) {
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let invited = ferrobase_data::test_id("invited");
    let nobody = ferrobase_data::test_id("nobody");
    let long = "t".repeat(10_000);
    /// What, the method, the path, the body, with the token, the status and the code.
    type InviteRow = (&'static str, &'static str, String, Vec<u8>, bool, (u16, &'static str));
    let post = |what, path: &str, value: Value, status, code| -> InviteRow {
        (what, "POST", path.to_string(), json_body(value), true, (status, code))
    };
    let rows: Vec<InviteRow> = vec![
        post("R19: a JSON array", "/api/auth/invite/inspect", json!(["a"]), 400, "invalid_request"),
        post("R19: a token that is a number", "/api/auth/invite/inspect", json!({"token": 5}), 400, "invalid_request"),
        post("R19: a token of 10 000 characters", "/api/auth/invite/inspect", json!({"token": long}), 400, "invalid_request"),
        post("R19: an unknown field", "/api/auth/invite/inspect", json!({"token": "x", "hunter2": 1}), 400, "invalid_request"),
        post("R19: a wrong token", "/api/auth/invite/inspect", json!({"token": "fb_invite_hunter2"}), 400, "invalid_token"),
        post(
            "R20: a password of 257 bytes",
            "/api/auth/invite/accept",
            json!({"token": "fb_invite_x", "name": "N", "password": "p".repeat(257)}),
            400,
            "invalid_request",
        ),
        post(
            "R20: a name of 10 000 characters",
            "/api/auth/invite/accept",
            json!({"token": "fb_invite_x", "name": long, "password": "hunter2-secret"}),
            400,
            "invalid_request",
        ),
        post("R20: no password", "/api/auth/invite/accept", json!({"token": "fb_invite_x", "name": "N"}), 400, "invalid_request"),
        post(
            "R20: a wrong token",
            "/api/auth/invite/accept",
            json!({"token": "fb_invite_hunter2", "name": "N", "password": "a long password of a user"}),
            400,
            "invalid_token",
        ),
        post(
            "R21: no id",
            "/api/auth/setup",
            json!({"token": "x", "email": "a@b.c", "name": "N", "password": "p"}),
            400,
            "invalid_request",
        ),
        post(
            "R21: a token of 10 000 characters",
            "/api/auth/setup",
            json!({"token": long, "id": nobody, "email": "a@b.c", "name": "N", "password": "hunter2-secret"}),
            400,
            "invalid_request",
        ),
        post(
            "R21: after the first superuser",
            "/api/auth/setup",
            json!({"token": "fb_setup_hunter2", "id": nobody, "email": "a@b.c", "name": "N", "password": "hunter2-secret"}),
            404,
            "not_found",
        ),
        post(
            "R40: an id that is no ULID",
            "/api/auth/admin/users",
            json!({"id": "x", "email": "a@b.c", "role": "member"}),
            400,
            "invalid_request",
        ),
        post(
            "R40: an email that breaks its rule",
            "/api/auth/admin/users",
            json!({"id": nobody, "email": "hunter2", "role": "member"}),
            422,
            "invalid_email",
        ),
        post(
            "R40: a username that breaks its rule",
            "/api/auth/admin/users",
            json!({"id": nobody, "email": "a@b.c", "username": "Hunter2 Secret!", "role": "member"}),
            422,
            "invalid_username",
        ),
        post(
            "R40: a role that breaks its rule",
            "/api/auth/admin/users",
            json!({"id": nobody, "email": "a@b.c", "role": "Hunter2"}),
            422,
            "invalid_role",
        ),
        post(
            "R40: an unknown field",
            "/api/auth/admin/users",
            json!({"id": nobody, "email": "a@b.c", "role": "member", "superuser": true}),
            400,
            "invalid_request",
        ),
        post("R40: a JSON array", "/api/auth/admin/users", json!([1]), 400, "invalid_request"),
        (
            "R40: no bearer",
            "POST",
            "/api/auth/admin/users".into(),
            json_body(json!({"id": nobody, "email": "a@b.c", "role": "member"})),
            false,
            (401, "invalid_token"),
        ),
        post("R41: an id that is no ULID", "/api/auth/admin/users/x/invite", json!({}), 400, "invalid_request"),
        post("R41: an unknown user", &format!("/api/auth/admin/users/{nobody}/invite"), json!({}), 404, "not_found"),
        post(
            "R41: a sendTo that breaks its rule",
            &format!("/api/auth/admin/users/{nobody}/invite"),
            json!({"sendTo": "hunter2"}),
            422,
            "invalid_email",
        ),
        post(
            "R41: sendMail that is text",
            &format!("/api/auth/admin/users/{nobody}/invite"),
            json!({"sendMail": "yes"}),
            400,
            "invalid_request",
        ),
        ("R42: an unknown user", "DELETE", format!("/api/auth/admin/users/{nobody}/invite"), Vec::new(), true, (404, "not_found")),
        (
            "R42: an id that is not UTF-8",
            "DELETE",
            "/api/auth/admin/users/%ff%fe/invite".into(),
            Vec::new(),
            true,
            (400, "invalid_request"),
        ),
        ("R42: no bearer", "DELETE", format!("/api/auth/admin/users/{invited}/invite"), Vec::new(), false, (401, "invalid_token")),
    ];
    assert!(rows.len() >= 6);
    for (what, method, path, body, with_token, (status, expected)) in rows {
        let mut client = auth.http();
        if with_token {
            client = client.with_bearer(&token);
        }
        let reply = client.send(method, &path, Some("application/json"), body).await;
        assert!(reply.status < 500, "{what}: {reply:?}");
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.to_lowercase().contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    // The positive controls: each route with right input.
    let admin = auth.http().with_bearer(&token);
    let created = admin.post("/api/auth/admin/users", &json!({"id": invited, "email": "invited@example.test", "role": "member"})).await;
    assert_eq!(created.status, 200, "R40: {created:?}");
    let again = admin.post(&format!("/api/auth/admin/users/{invited}/invite"), &json!({"sendMail": false})).await;
    assert_eq!(again.status, 200, "R41: {again:?}");
    let invite_token = again.json()["invite"]["token"].as_str().expect("a token").to_string();
    let seen = auth.http().post("/api/auth/invite/inspect", &json!({"token": invite_token})).await;
    assert_eq!(seen.status, 200, "R19: {seen:?}");
    let accepted = auth
        .http()
        .post("/api/auth/invite/accept", &json!({"token": invite_token, "name": "N", "password": "a long password of a user"}))
        .await;
    assert_eq!(accepted.status, 200, "R20: {accepted:?}");
    let other = ferrobase_data::test_id("other");
    assert_eq!(
        admin.post("/api/auth/admin/users", &json!({"id": other, "email": "other@example.test", "role": "member"})).await.status,
        200
    );
    let revoked = admin.send("DELETE", &format!("/api/auth/admin/users/{other}/invite"), Some("application/json"), Vec::new()).await;
    assert_eq!(revoked.status, 204, "R42: {revoked:?}");
}

/// The part of `odd_inputs_get_a_code` for the routes of Task 25 (R24 to R28, R49, R50), and the positive controls.
async fn mfa_odd_inputs(auth: &TestAuth) {
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    let user = auth.make_user("member").await;
    let user_token = auth.sign_in(&user).await.access_token;
    let root = auth.make_superuser().await;
    let root_token = auth.sign_in(&root).await.access_token;
    let long = "t".repeat(10_000);
    let unknown = format!("fb_mfa_{}", "A".repeat(43));
    let (user_bearer, root_bearer) = (Some(user_token.as_str()), Some(root_token.as_str()));
    /// What, the method, the path, the body, the bearer, the status and the code.
    type MfaRow = (&'static str, &'static str, &'static str, Vec<u8>, Option<String>, (u16, &'static str));
    let r = |what, method, path, value: Value, bearer: Option<&str>, expected| -> MfaRow {
        (what, method, path, json_body(value), bearer.map(str::to_string), expected)
    };
    let rows = vec![
        r("R24: a JSON array", "POST", "/api/auth/mfa/verify", json!(["a"]), None, (400, "invalid_request")),
        r(
            "R24: a pending that is a number",
            "POST",
            "/api/auth/mfa/verify",
            json!({"pending": 5, "code": "1"}),
            None,
            (400, "invalid_request"),
        ),
        r(
            "R24: a pending of 10 000 characters",
            "POST",
            "/api/auth/mfa/verify",
            json!({"pending": long, "code": "1"}),
            None,
            (400, "invalid_request"),
        ),
        r("R24: no code", "POST", "/api/auth/mfa/verify", json!({"pending": unknown}), None, (400, "invalid_request")),
        r(
            "R24: a code and a recovery code",
            "POST",
            "/api/auth/mfa/verify",
            json!({"pending": unknown, "code": "123456", "recoveryCode": "1-AAAAA-AAAAA"}),
            None,
            (400, "invalid_request"),
        ),
        r(
            "R24: a code of 10 000 characters",
            "POST",
            "/api/auth/mfa/verify",
            json!({"pending": unknown, "code": long}),
            None,
            (400, "invalid_request"),
        ),
        r(
            "R24: an unknown field",
            "POST",
            "/api/auth/mfa/verify",
            json!({"pending": unknown, "code": "1", "hunter2": 1}),
            None,
            (400, "invalid_request"),
        ),
        r(
            "R24: an unknown step",
            "POST",
            "/api/auth/mfa/verify",
            json!({"pending": unknown, "code": "123456"}),
            None,
            (401, "pending_expired"),
        ),
        r(
            "R24: a step that is no token",
            "POST",
            "/api/auth/mfa/verify",
            json!({"pending": "hunter2", "code": "123456"}),
            None,
            (401, "pending_expired"),
        ),
        r("R25: a pending that is a number", "POST", "/api/auth/mfa/enrol/start", json!({"pending": 5}), None, (400, "invalid_request")),
        r("R25: no pending and no bearer", "POST", "/api/auth/mfa/enrol/start", json!({}), None, (401, "invalid_token")),
        r("R25: an unknown step", "POST", "/api/auth/mfa/enrol/start", json!({"pending": unknown}), None, (401, "pending_expired")),
        r("R26: no code", "POST", "/api/auth/mfa/enrol/confirm", json!({"pending": unknown}), None, (400, "invalid_request")),
        r("R26: a code that is a number", "POST", "/api/auth/mfa/enrol/confirm", json!({"code": 5}), user_bearer, (400, "invalid_request")),
        r("R26: no pending and no bearer", "POST", "/api/auth/mfa/enrol/confirm", json!({"code": "123456"}), None, (401, "invalid_token")),
        r(
            "R26: an unknown step",
            "POST",
            "/api/auth/mfa/enrol/confirm",
            json!({"pending": unknown, "code": "123456"}),
            None,
            (401, "pending_expired"),
        ),
        r("R27: a JSON array", "POST", "/api/auth/mfa/disable", json!([1]), user_bearer, (400, "invalid_request")),
        r("R27: no bearer", "POST", "/api/auth/mfa/disable", json!({}), None, (401, "invalid_token")),
        r("R28: an unknown field", "POST", "/api/auth/mfa/recovery-codes", json!({"hunter2": 1}), user_bearer, (400, "invalid_request")),
        r("R28: no bearer", "POST", "/api/auth/mfa/recovery-codes", json!({}), None, (401, "invalid_token")),
        r("R28: no enrolment", "POST", "/api/auth/mfa/recovery-codes", json!({}), user_bearer, (404, "not_found")),
        r("R49: no bearer", "GET", "/api/auth/admin/settings", Value::Null, None, (401, "invalid_token")),
        r("R49: a member", "GET", "/api/auth/admin/settings", Value::Null, user_bearer, (403, "forbidden")),
        r(
            "R50: requireMfa that is text",
            "PATCH",
            "/api/auth/admin/settings",
            json!({"requireMfa": "yes"}),
            root_bearer,
            (400, "invalid_request"),
        ),
        r("R50: an unknown field", "PATCH", "/api/auth/admin/settings", json!({"hunter2": true}), root_bearer, (400, "invalid_request")),
        r("R50: no bearer", "PATCH", "/api/auth/admin/settings", json!({"requireMfa": true}), None, (401, "invalid_token")),
    ];
    assert!(!rows.is_empty());
    for (what, method, path, body, bearer, (status, expected)) in rows {
        let mut client = auth.http();
        if let Some(token) = &bearer {
            client = client.with_bearer(token);
        }
        let body = if method == "GET" { Vec::new() } else { body };
        let reply = client.send(method, path, Some("application/json"), body).await;
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    // The positive controls: R49 and R50 of a superuser, R25 with a bearer.
    let read = auth.http().with_bearer(&root_token).get("/api/auth/admin/settings").await;
    assert_eq!(read.status, 200, "{read:?}");
    let body = json_body(json!({"requireMfa": false}));
    let set = auth.http().with_bearer(&root_token).send("PATCH", "/api/auth/admin/settings", Some("application/json"), body).await;
    assert_eq!(set.status, 200, "{set:?}");
    let started = auth.http().with_bearer(&user_token).post("/api/auth/mfa/enrol/start", &json!({})).await;
    assert_eq!(started.status, 200, "{started:?}");
}

/// The part of `odd_inputs_get_a_code` for the routes of Task 22 (R12 to R18, R45), with a user's token (and a
/// superuser's for R45), and the positive controls.
async fn mail_odd_inputs(auth: &TestAuth) {
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    let user = auth.make_user("member").await;
    let user_token = auth.sign_in(&user).await.access_token;
    let root = auth.make_superuser().await;
    let root_token = auth.sign_in(&root).await.access_token;
    let long = "t".repeat(10_000);
    let reset = format!("/api/auth/admin/users/{}/password-reset", user.id);
    let nobody = format!("/api/auth/admin/users/{}/password-reset", ferrobase_data::test_id("nobody"));
    let (user_bearer, root_bearer) = (Some(user_token.as_str()), Some(root_token.as_str()));
    /// What, the path, the body, the bearer, the status and the code.
    type MailRow = (&'static str, String, Vec<u8>, Option<String>, (u16, &'static str));
    let r = |what: &'static str, path: &str, value: Value, bearer: Option<&str>, expected: (u16, &'static str)| -> MailRow {
        (what, path.to_string(), json_body(value), bearer.map(str::to_string), expected)
    };
    let rows = vec![
        r(
            "R12: a password of 257 bytes",
            "/api/auth/password/change",
            json!({"password": "p".repeat(257)}),
            user_bearer,
            (400, "invalid_request"),
        ),
        r("R12: a password that is a number", "/api/auth/password/change", json!({"password": 5}), user_bearer, (400, "invalid_request")),
        r("R12: no bearer", "/api/auth/password/change", json!({"password": "hunter2-secret"}), None, (401, "invalid_token")),
        r("R13: a JSON array", "/api/auth/password/reset/request", json!(["a"]), None, (400, "invalid_request")),
        r("R13: an email of 10 000 characters", "/api/auth/password/reset/request", json!({"email": long}), None, (400, "invalid_request")),
        r(
            "R13: an unknown field",
            "/api/auth/password/reset/request",
            json!({"email": "a@b.c", "hunter2": 1}),
            None,
            (400, "invalid_request"),
        ),
        r(
            "R14: a token of 10 000 characters",
            "/api/auth/password/reset/confirm",
            json!({"token": long, "password": "hunter2-secret"}),
            None,
            (400, "invalid_request"),
        ),
        r(
            "R14: a password of 257 bytes",
            "/api/auth/password/reset/confirm",
            json!({"token": "fb_reset_x", "password": "p".repeat(257)}),
            None,
            (400, "invalid_request"),
        ),
        r(
            "R14: a wrong token",
            "/api/auth/password/reset/confirm",
            json!({"token": "fb_reset_hunter2", "password": "a long password of a user"}),
            None,
            (400, "invalid_token"),
        ),
        r("R15: a JSON array", "/api/auth/email/verify/request", json!([1]), user_bearer, (400, "invalid_request")),
        r("R15: no bearer", "/api/auth/email/verify/request", json!({}), None, (401, "invalid_token")),
        r("R16: a token that is a number", "/api/auth/email/verify/confirm", json!({"token": 5}), None, (400, "invalid_request")),
        r("R16: a wrong token", "/api/auth/email/verify/confirm", json!({"token": "fb_verify_hunter2"}), None, (400, "invalid_token")),
        r(
            "R17: an email that breaks its rule",
            "/api/auth/email/change/request",
            json!({"email": "hunter2"}),
            user_bearer,
            (422, "invalid_email"),
        ),
        r(
            "R17: an email of 10 000 characters",
            "/api/auth/email/change/request",
            json!({"email": long}),
            user_bearer,
            (400, "invalid_request"),
        ),
        r("R17: no bearer", "/api/auth/email/change/request", json!({"email": "a@b.c"}), None, (401, "invalid_token")),
        r("R18: a token of 10 000 characters", "/api/auth/email/change/confirm", json!({"token": long}), None, (400, "invalid_request")),
        r("R18: a wrong token", "/api/auth/email/change/confirm", json!({"token": "fb_email_hunter2"}), None, (400, "invalid_token")),
        r("R45: an id that is no ULID", "/api/auth/admin/users/x/password-reset", json!({}), root_bearer, (400, "invalid_request")),
        r("R45: an unknown user", &nobody, json!({}), root_bearer, (404, "not_found")),
        r("R45: a sendTo that breaks its rule", &reset, json!({"sendTo": "hunter2"}), root_bearer, (422, "invalid_email")),
        r("R45: sendMail that is text", &reset, json!({"sendMail": "yes"}), root_bearer, (400, "invalid_request")),
        r("R45: a member", &reset, json!({}), user_bearer, (403, "forbidden")),
        r("R45: no bearer", &reset, json!({}), None, (401, "invalid_token")),
    ];
    let routes: std::collections::BTreeSet<&str> = rows.iter().map(|row| row.0.split(':').next().unwrap_or_default()).collect();
    assert_eq!(routes.len(), 8, "each of the eight routes: {routes:?}");
    for (what, path, body, bearer, (status, expected)) in rows {
        let mut client = auth.http();
        if let Some(bearer) = bearer {
            client = client.with_bearer(&bearer);
        }
        let reply = client.send("POST", &path, Some("application/json"), body).await;
        assert!(reply.status < 500, "{what}: {reply:?}");
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.to_lowercase().contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    // The positive controls: each route with right input.
    let bearer = auth.http().with_bearer(&user_token);
    assert_eq!(bearer.post("/api/auth/email/verify/request", &json!({})).await.status, 202, "R15");
    assert_eq!(bearer.post("/api/auth/email/change/request", &json!({"email": "moved@example.test"})).await.status, 202, "R17");
    let token_in = |mails: &[ferrobase_auth::mail::Mail], prefix: &str| {
        let text = &mails.iter().rev().find(|mail| mail.text.contains(prefix)).expect("a mail").text;
        let start = text.find(prefix).expect("a token");
        text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect::<String>()
    };
    let mails = auth.mails().await;
    let token = |prefix: &str| token_in(&mails, prefix);
    let confirm = |path: &'static str, body: Value| {
        let http = auth.http();
        async move { http.post(path, &body).await.status }
    };
    assert_eq!(confirm("/api/auth/email/verify/confirm", json!({"token": token("fb_verify_")})).await, 204, "R16");
    assert_eq!(confirm("/api/auth/email/change/confirm", json!({"token": token("fb_email_")})).await, 204, "R18");
    let reply = bearer.post("/api/auth/password/change", &json!({"password": "a new long password of the user"})).await;
    assert_eq!(reply.status, 204, "R12: {reply:?}");
    // R18 and R12 ended the open mail tokens (review 22, item 1): R13 after them, to the new address of R18.
    assert_eq!(auth.http().post("/api/auth/password/reset/request", &json!({"email": "moved@example.test"})).await.status, 202, "R13");
    let reset_token = token_in(&auth.mails().await, "fb_reset_");
    let reset_body = json!({"token": reset_token, "password": "a third long password"});
    assert_eq!(confirm("/api/auth/password/reset/confirm", reset_body).await, 204, "R14");
    let reply = auth.http().with_bearer(&root_token).post(&reset, &json!({"sendMail": false})).await;
    assert_eq!(reply.status, 200, "R45: {reply:?}");
}

/// The part of `odd_inputs_get_a_code` for the admin routes of Task 20 (R39, R43, R44, R47, R48), with a superuser's
/// token, and the positive controls.
async fn admin_odd_inputs(auth: &TestAuth, bad_bearer: &[(&'static str, Vec<u8>)]) {
    let json_body = |value: Value| serde_json::to_vec(&value).expect("json");
    let root = auth.make_superuser().await;
    let root_token = auth.sign_in(&root).await.access_token;
    let target = auth.make_user("member").await;
    let user = format!("/api/auth/admin/users/{}", target.id);
    let nobody = format!("/api/auth/admin/users/{}", ferrobase_data::test_id("nobody"));
    /// What, the method, the path, the body, with the token, more headers, the status and the code.
    type AdminRow = (&'static str, &'static str, String, Vec<u8>, bool, Vec<(&'static str, Vec<u8>)>, (u16, &'static str));
    let get = |what, path: &str, status, code| -> AdminRow { (what, "GET", path.to_string(), Vec::new(), true, vec![], (status, code)) };
    let patch =
        |what, value: Value, status, code| -> AdminRow { (what, "PATCH", user.clone(), json_body(value), true, vec![], (status, code)) };
    let rows: Vec<AdminRow> = vec![
        get("R39: a limit that is text", "/api/auth/admin/users?limit=abc", 400, "invalid_request"),
        get("R39: a limit over 100", "/api/auth/admin/users?limit=101", 400, "invalid_request"),
        get("R39: an after that is no ULID", "/api/auth/admin/users?after=x", 400, "invalid_request"),
        get("R39: an unknown parameter", "/api/auth/admin/users?before=1", 400, "invalid_request"),
        get("R39: a parameter two times", "/api/auth/admin/users?limit=1&limit=2", 400, "invalid_request"),
        ("R39: no bearer", "GET", "/api/auth/admin/users".into(), Vec::new(), false, vec![], (401, "invalid_token")),
        (
            "R43: an id that is no ULID",
            "PATCH",
            "/api/auth/admin/users/not-a-ulid".into(),
            json_body(json!({"name": "a"})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        patch("R43: a JSON array", json!(["a"]), 400, "invalid_request"),
        patch("R43: an empty object", json!({}), 400, "invalid_request"),
        patch("R43: an unknown field", json!({"email": "a@b.c"}), 400, "invalid_request"),
        patch("R43: a role that is a number", json!({"role": 5}), 400, "invalid_request"),
        patch("R43: a role that breaks its rule", json!({"role": "Hunter2 Secret"}), 422, "invalid_role"),
        patch("R43: disabled that is text", json!({"disabled": "yes"}), 400, "invalid_request"),
        patch("R43: a name of 10 000 characters", json!({"name": "n".repeat(10_000)}), 400, "invalid_request"),
        ("R43: an unknown user", "PATCH", nobody.clone(), json_body(json!({"name": "a"})), true, vec![], (404, "not_found")),
        ("R43: no bearer", "PATCH", user.clone(), json_body(json!({"name": "a"})), false, vec![], (401, "invalid_token")),
        (
            "R44: an id that is not UTF-8",
            "DELETE",
            "/api/auth/admin/users/%ff%fe".into(),
            Vec::new(),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        ("R44: an unknown user", "DELETE", nobody.clone(), Vec::new(), true, vec![], (404, "not_found")),
        ("R44: no bearer", "DELETE", user.clone(), Vec::new(), false, vec![], (401, "invalid_token")),
        (
            "R46: an id that is no ULID",
            "POST",
            "/api/auth/admin/users/not-a-ulid/mfa-reset".into(),
            json_body(json!({})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        // R46 takes no body (the ruling after Task 26): a body is not read, as for R47.
        ("R46: an unknown user", "POST", format!("{nobody}/mfa-reset"), json_body(json!({})), true, vec![], (404, "not_found")),
        ("R46: no bearer", "POST", format!("{user}/mfa-reset"), json_body(json!({})), false, vec![], (401, "invalid_token")),
        (
            "R47: an id of 10 000 characters",
            "POST",
            format!("/api/auth/admin/users/{}/sign-out", "A".repeat(10_000)),
            json_body(json!({})),
            true,
            vec![],
            (400, "invalid_request"),
        ),
        ("R47: an unknown user", "POST", format!("{nobody}/sign-out"), json_body(json!({})), true, vec![], (404, "not_found")),
        (
            "R47: a bearer that is no JWT",
            "POST",
            format!("{user}/sign-out"),
            json_body(json!({})),
            false,
            bad_bearer.to_vec(),
            (401, "invalid_token"),
        ),
        get("R48: a limit of 0", "/api/auth/admin/events?limit=0", 400, "invalid_request"),
        get("R48: an unknown event", "/api/auth/admin/events?event=hunter2", 400, "invalid_request"),
        get("R48: a user of 10 000 characters", &format!("/api/auth/admin/events?user={}", "u".repeat(10_000)), 400, "invalid_request"),
        get("R48: a negative before", "/api/auth/admin/events?before=-1", 400, "invalid_request"),
        get("R48: an unknown parameter", "/api/auth/admin/events?after=1", 400, "invalid_request"),
        get("R48: a since that is text", "/api/auth/admin/events?since=abc", 400, "invalid_request"),
        get("R48: an until that is text", "/api/auth/admin/events?until=abc", 400, "invalid_request"),
        get("R48: a since of 0", "/api/auth/admin/events?since=0", 400, "invalid_request"),
        get("R48: an until over i64", "/api/auth/admin/events?until=9223372036854775808", 400, "invalid_request"),
        get("R48: since equal to until", "/api/auth/admin/events?since=5&until=5", 400, "invalid_request"),
        get("R48: since after until", "/api/auth/admin/events?since=6&until=5", 400, "invalid_request"),
        get("R48: since two times", "/api/auth/admin/events?since=1&since=2", 400, "invalid_request"),
        get("R48: until two times", "/api/auth/admin/events?until=1&until=2", 400, "invalid_request"),
        ("R48: no bearer", "GET", "/api/auth/admin/events".into(), Vec::new(), false, vec![], (401, "invalid_token")),
    ];
    assert!(rows.len() >= 5);
    for (what, method, path, body, with_token, headers, (status, expected)) in rows {
        let mut client = auth.http();
        if with_token {
            client = client.with_bearer(&root_token);
        }
        for (name, value) in &headers {
            client = client.with_header(name, value);
        }
        let reply = client.send(method, &path, Some("application/json"), body).await;
        assert!(reply.status < 500, "{what}: {reply:?}");
        assert_eq!(reply.status, status, "{what}: {reply:?}");
        let (code, message, _) = error_of(&reply);
        assert!(CODES.contains(&code.as_str()), "{what}: {code}");
        assert_eq!(code, expected, "{what}");
        assert!(!message.to_lowercase().contains("hunter2"), "{what}: the message holds a value: {message}");
    }
    // The positive controls: each route with right input.
    let admin = auth.http().with_bearer(&root_token);
    for (method, path, body, status) in [
        ("GET", "/api/auth/admin/users?limit=100".to_string(), Vec::new(), 200),
        ("GET", format!("/api/auth/admin/users?after={}&limit=1", target.id), Vec::new(), 200),
        ("GET", format!("/api/auth/admin/events?user={}&event=sign_in&before=1000&limit=5", root.id), Vec::new(), 200),
        ("GET", "/api/auth/admin/events?since=1&until=9223372036854775807".to_string(), Vec::new(), 200),
        ("PATCH", user.clone(), json_body(json!({"name": "B", "role": "guest", "disabled": false})), 200),
        ("POST", format!("{user}/sign-out"), json_body(json!({})), 204),
        ("DELETE", format!("{user}?dryRun=true"), json_body(json!({"options": {"a": 1}})), 200),
        ("DELETE", user.clone(), Vec::new(), 200),
    ] {
        let reply = admin.send(method, &path, Some("application/json"), body).await;
        assert_eq!(reply.status, status, "{method} {path}: {reply:?}");
    }
}
