//! Sessions from the route of a package (the package-sessions design, Task 3): the grant `PackageStart`, `proved_at`
//! 0, the column `limited` of `ROUTES` (a package session calls only R3, R4, R6 and R9, and the guard refuses each
//! other route before the body is read), no step-up, and R9 with the own row only.
use std::collections::BTreeSet;

use ferrobase_auth::{
    http::{LimitedKinds, ROUTES, StepUp, guard::BODY_LIMIT},
    package_sessions::{Proof, check_reason},
    service::SessionAnswer,
    test_support::{HttpClient, Reply, SettingsPatch, TestAuth},
};
use serde_json::{Value, json};

/// The error code of `reply`; empty for an answer with no JSON error (such as 204).
fn code(reply: &Reply) -> String {
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    body["error"]["code"].as_str().unwrap_or_default().to_string()
}

/// The values of the session row `id`: kind, method, package, reason, `proved_at`.
fn row(auth: &TestAuth, id: &str) -> (String, String, Option<String>, Option<String>, i64) {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row("SELECT kind, method, package, reason, proved_at FROM _sessions WHERE id = ?1", [&id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
            })
        })
        .expect("the session row")
}

/// The request of a route of `ROUTES` with `client`: its method, its path with an id, and `body` for a method with a
/// body.
async fn call(client: &HttpClient, method: &str, path: &str, body: &[u8]) -> Reply {
    let path = format!("/api/auth{}", path.replace("{id}", &ferrobase_data::test_id("anyone")));
    let body = if method == "GET" { Vec::new() } else { body.to_vec() };
    client.send(method, &path, Some("application/json"), body).await
}

/// A JSON object larger than `BODY_LIMIT`.
fn too_large_body() -> Vec<u8> {
    format!("{{\"a\":\"{}\"}}", "x".repeat(BODY_LIMIT)).into_bytes()
}

async fn started(auth: &TestAuth) -> SessionAnswer {
    let user = auth.make_user("member").await;
    auth.package_session(&user, "demo", "r", Proof::Email).await
}

/// The ids of the items of an R9 answer.
fn ids(reply: &Reply) -> BTreeSet<String> {
    let rows = reply.json()["sessions"].as_array().unwrap_or_else(|| panic!("no sessions: {reply:?}")).clone();
    rows.iter().map(|row| row["id"].as_str().expect("an id").to_string()).collect()
}

/// A package session has `proved_at` 0, the kind `package`, the method of its proof, its package and reason, a refresh
/// token, and one event `session.package_start`.
#[tokio::test]
async fn a_package_session_has_proved_at_zero() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let answer = auth.package_session(&user, "demo", "r", Proof::Email).await;
    let id = answer.session.id.clone();
    assert_eq!(row(&auth, &id), ("package".into(), "email".into(), Some("demo".into()), Some("r".into()), 0), "the row");
    assert_eq!(answer.session.proved_at, 0, "the answer");
    assert_eq!(answer.session.kind, "package");
    assert!(!answer.session.mfa);
    assert!(answer.refresh_token.as_deref().is_some_and(|token| !token.is_empty()), "a refresh token");
    let events: Vec<_> = auth.events().into_iter().filter(|event| event.event == "session.package_start").collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].detail, json!({"package": "demo", "reason": "r", "proof": "email"}));
    assert_eq!(events[0].actor, None);
    assert_eq!((events[0].user.as_deref(), events[0].session.as_deref()), (Some(user.id.as_str()), Some(id.as_str())));
    let demo = auth.package_session(&user, "demo", "r", Proof::Demo).await;
    assert_eq!(row(&auth, &demo.session.id).1, "demo", "the method of a demo start");
    // The positive control: a sign-in has a proof of now.
    let signed = auth.sign_in(&user).await;
    assert_ne!(row(&auth, &signed.session).4, 0, "a user session has a proof");
}

/// Each route of `ROUTES` but R3, R4, R6 and R9 answers `not_allowed` to a package session, before the body is read (a
/// body over `BODY_LIMIT` is `not_allowed`, not `too_large`). R7 (rename) is one of them.
#[tokio::test]
async fn every_route_but_r3_r4_r6_r9_refuses_a_package_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    assert!(ROUTES.len() > 4, "the table");
    let mut passed = BTreeSet::new();
    for route in ROUTES {
        let answer = started(&auth).await;
        let client = auth.http().with_bearer(&answer.access_token);
        let reply = call(&client, route.method.as_str(), route.path, b"{}").await;
        if (reply.status, code(&reply).as_str()) == (403, "not_allowed") {
            if route.method != "GET" {
                let large = call(&client, route.method.as_str(), route.path, &too_large_body()).await;
                assert_eq!((large.status, code(&large).as_str()), (403, "not_allowed"), "{}: a large body: {large:?}", route.id);
            }
        } else {
            passed.insert(route.id);
        }
    }
    assert_eq!(passed, BTreeSet::from(["R3", "R4", "R6", "R9"]), "the routes that a package session can call");
    let r7 = ROUTES.iter().find(|route| route.id == "R7").expect("R7");
    assert_eq!((r7.method.as_str(), r7.path), ("PATCH", "/me"), "R7 is the rename");
    let answer = started(&auth).await;
    let rename = auth
        .http()
        .with_bearer(&answer.access_token)
        .send("PATCH", "/api/auth/me", Some("application/json"), br#"{"name":"x"}"#.to_vec())
        .await;
    assert_eq!((rename.status, code(&rename).as_str()), (403, "not_allowed"), "R7: {rename:?}");
}

/// HEAD with a package bearer on R1 (`/config`, no caller check) and on R11 (`/events`) answers `not_allowed`: axum
/// serves HEAD with the GET route, so the guard reads the column of that route. A HEAD answer has no body, so the test
/// reads the status; the same GET answers 403 `not_allowed`. The positive control: HEAD on R6.
#[tokio::test]
async fn head_with_a_package_bearer_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let answer = started(&auth).await;
    let client = auth.http().with_bearer(&answer.access_token);
    for path in ["/api/auth/config", "/api/auth/events"] {
        let reply = client.send("HEAD", path, None, Vec::new()).await;
        assert_eq!(reply.status, 403, "HEAD {path}: {reply:?}");
        let get = client.get(path).await;
        assert_eq!((get.status, code(&get).as_str()), (403, "not_allowed"), "GET {path}: {get:?}");
    }
    let me = client.send("HEAD", "/api/auth/me", None, Vec::new()).await;
    assert_eq!(me.status, 200, "HEAD /me: {me:?}");
}

/// Each route of `ROUTES` with step-up answers `not_allowed` to a package session, and the step-up check of the service
/// refuses its caller too.
#[tokio::test]
async fn every_step_up_route_refuses_a_package_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let answer = started(&auth).await;
    let client = auth.http().with_bearer(&answer.access_token);
    let mut found = BTreeSet::new();
    for route in ROUTES.iter().filter(|route| route.step_up != StepUp::No) {
        found.insert(route.id);
        let reply = call(&client, route.method.as_str(), route.path, b"{}").await;
        assert_eq!((reply.status, code(&reply).as_str()), (403, "not_allowed"), "{}: {reply:?}", route.id);
    }
    assert!(found.is_superset(&BTreeSet::from(["R12", "R33", "R43"])), "the step routes: {found:?}");
    let caller = auth.auth().bearer(Some(&answer.access_token)).await.expect("the package caller");
    assert_eq!(caller.kind, ferrobase_sync::auth::SessionKind::Package);
    let refused = auth.auth().require_step_up(&caller).expect_err("no step-up for a package session");
    assert_eq!(refused.code, "reauth_required", "{refused:?}");
}

/// R9 with a package bearer shows only its own row; with the user's own bearer it shows both.
#[tokio::test]
async fn r9_shows_only_the_own_row() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let own = auth.sign_in(&user).await;
    let package = auth.package_session(&user, "demo", "r", Proof::Email).await;
    let by_package = auth.http().with_bearer(&package.access_token).get("/api/auth/sessions").await;
    assert_eq!(by_package.status, 200, "{by_package:?}");
    assert_eq!(ids(&by_package), BTreeSet::from([package.session.id.clone()]), "the package bearer");
    let item: Value = by_package.json()["sessions"][0].clone();
    assert_eq!((item["current"].as_bool(), item["kind"].as_str()), (Some(true), Some("package")), "{item}");
    let by_user = auth.http().with_bearer(&own.access_token).get("/api/auth/sessions").await;
    assert_eq!(ids(&by_user), BTreeSet::from([own.session.clone(), package.session.id.clone()]), "the user bearer");
}

/// R3 with the refresh token of a package session gives a new access token; the row keeps its kind, package, reason and
/// `proved_at` 0.
#[tokio::test]
async fn a_package_session_refreshes() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let answer = started(&auth).await;
    let token = answer.refresh_token.clone().expect("a refresh token");
    let reply = auth.http().post("/api/auth/refresh", &json!({"refreshToken": token})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    assert!(body["accessToken"].as_str().is_some_and(|access| !access.is_empty()), "{body}");
    assert!(body["refreshToken"].as_str().is_some_and(|next| Some(next) != answer.refresh_token.as_deref()), "a new refresh token: {body}");
    assert_eq!((body["session"]["kind"].as_str(), body["session"]["provedAt"].as_i64()), (Some("package"), Some(0)), "{body}");
    let refreshed = body["accessToken"].as_str().unwrap_or_default().to_string();
    let me = auth.http().with_bearer(&refreshed).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "R6 with the new token: {me:?}");
    assert_eq!(row(&auth, &answer.session.id), ("package".into(), "email".into(), Some("demo".into()), Some("r".into()), 0));
}

/// The socket of a package session renews its access token with the `token` frame (ruling R2), and the new token is of
/// the kind `package`, never `user`.
#[tokio::test]
async fn a_package_socket_renews_by_the_token_frame() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let answer = started(&auth).await;
    let (mut client, ready) = auth.socket(&answer.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    auth.clock().advance(std::time::Duration::from_secs(60));
    client.send(json!({"t": "token", "id": "t1"})).await;
    let renewed = client.next().await;
    assert_eq!((renewed["t"].as_str(), renewed["id"].as_str()), (Some("token"), Some("t1")), "{renewed}");
    let token = renewed["token"].as_str().unwrap_or_else(|| panic!("no token: {renewed}"));
    let caller = auth.auth().bearer(Some(token)).await.expect("the new token verifies");
    assert_eq!((caller.kind, caller.session.as_str()), (ferrobase_sync::auth::SessionKind::Package, answer.session.id.as_str()));
}

/// The column `limited`: R4, R6 and R9 for both limited kinds, R3 for a package session only.
#[test]
fn limited_kinds_column() {
    let of =
        |kinds: LimitedKinds| -> BTreeSet<&str> { ROUTES.iter().filter(|route| route.limited == kinds).map(|route| route.id).collect() };
    assert_eq!(of(LimitedKinds::ImpersonationAndPackage), BTreeSet::from(["R4", "R6", "R9"]));
    assert_eq!(of(LimitedKinds::Package), BTreeSet::from(["R3"]));
}

/// The reason is 1 to 200 bytes with no control, format or line character.
#[test]
fn reason_limits() {
    assert!(check_reason(&"a".repeat(200)).is_ok(), "200 bytes");
    assert!(check_reason("a reason").is_ok());
    for bad in ["a".repeat(201), String::new(), "a\nb".into(), "a\rb".into(), "a\u{2028}b".into(), "a\u{2029}b".into(), "a\u{200B}b".into()]
    {
        let refused = check_reason(&bad).expect_err(&format!("{bad:?} is refused"));
        assert_eq!(refused.code, "invalid_request", "{bad:?}");
    }
    // 200 bytes of two-byte characters pass; one more byte does not.
    assert!(check_reason(&"é".repeat(100)).is_ok());
    assert!(check_reason(&format!("{}a", "é".repeat(100))).is_err());
}
