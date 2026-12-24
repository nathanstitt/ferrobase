//! Sessions from the route of a package (the package-sessions design, Task 3): the grant `PackageStart`, `proved_at`
//! 0, the column `limited` of `ROUTES` (a package session calls only R3, R4, R6 and R9, and the guard refuses each
//! other route before the body is read), no step-up, and R9 with the own row only.
use std::collections::BTreeSet;

use ferrobase_auth::{
    AuthResult,
    http::{LimitedKinds, ROUTES, StepUp, guard::BODY_LIMIT},
    package_sessions::{DEMO_STARTS_PER_HOUR, EnsureArgs, Ensured, Proof, ProvedEmail, StartArgs, check_reason},
    service::{Actor, Request, SessionAnswer},
    test_support::{HttpClient, NewTestUser, Reply, SettingsPatch, TestAuth, TestUser},
};
use ferrobase_data::{Clock as _, PackageName};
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

/// The session view of each read shows the package and the reason (ruling R4): the start answer, R6 and R9 of a package
/// session. A user session shows them as null, never absent.
#[tokio::test]
async fn r6_and_r9_show_package_and_reason() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let answer = auth.package_session(&user, "demo", "r", Proof::Email).await;
    let started = serde_json::to_value(&answer.session).expect("the session view");
    assert_eq!((started["package"].as_str(), started["reason"].as_str()), (Some("demo"), Some("r")), "the start: {started}");
    let me = auth.http().with_bearer(&answer.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "{me:?}");
    let session = me.json()["session"].clone();
    assert_eq!(
        (session["kind"].as_str(), session["package"].as_str(), session["reason"].as_str(), session["provedAt"].as_i64()),
        (Some("package"), Some("demo"), Some("r"), Some(0)),
        "R6: {session}"
    );
    let list = auth.http().with_bearer(&answer.access_token).get("/api/auth/sessions").await;
    let item = list.json()["sessions"][0].clone();
    assert_eq!(
        (item["kind"].as_str(), item["package"].as_str(), item["reason"].as_str()),
        (Some("package"), Some("demo"), Some("r")),
        "R9: {item}"
    );
    let own = auth.sign_in(&user).await;
    let signed = &own.body["session"];
    assert!(signed["package"].is_null() && signed["reason"].is_null(), "the sign-in: {signed}");
    assert!(signed.as_object().is_some_and(|view| view.contains_key("package") && view.contains_key("reason")), "{signed}");
    let me = auth.http().with_bearer(&own.access_token).get("/api/auth/me").await.json();
    assert!(me["session"]["package"].is_null() && me["session"]["reason"].is_null(), "R6 of a user: {me}");
    assert_eq!(me["session"]["kind"], "user");
    let list = auth.http().with_bearer(&own.access_token).get("/api/auth/sessions").await.json();
    let rows = list["sessions"].as_array().cloned().unwrap_or_default();
    let mine = rows.iter().find(|row| row["id"] == own.session.as_str()).unwrap_or_else(|| panic!("no own row: {list}"));
    assert!(mine.as_object().is_some_and(|view| view.contains_key("package")) && mine["package"].is_null(), "R9 of a user: {mine}");
    assert!(mine.as_object().is_some_and(|view| view.contains_key("reason")) && mine["reason"].is_null(), "R9 of a user: {mine}");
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

/// The `token` frame of a package session with a 5-minute ttl gives an access token that ends with the session, not
/// after the 600 seconds of `accessTokenSeconds`.
#[tokio::test]
async fn a_socket_token_ends_with_a_short_session() {
    let auth = TestAuth::start(start_settings()).await;
    let user = auth.make_user("guest").await;
    let now = auth.clock().now_ms();
    let answer = StartCall { ttl_ms: Some(300_000), ..StartCall::proved(&user) }.on(&auth).await.expect("5 minutes");
    let (mut client, ready) = auth.socket(&answer.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    auth.clock().advance(std::time::Duration::from_secs(60));
    client.send(json!({"t": "token", "id": "t1"})).await;
    let renewed = client.next().await;
    assert_eq!(renewed["expiresAt"].as_i64(), Some(now + 300_000), "{renewed}");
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

/// The settings of the demo marker tests: `admin` is the one manager role and `owner` is `auth.firstRole`, so a superuser,
/// a manager and the first role are three separate targets.
fn demo_settings() -> SettingsPatch {
    SettingsPatch::default().set("auth.roles", "owner,admin,member,guest").set("auth.managerRoles", "admin").set("auth.firstRole", "owner")
}

/// [`ferrobase_auth::service::Auth::set_demo_package`] of `actor` on the user `id`, on a blocking thread.
async fn set_demo(auth: &TestAuth, actor: &Actor, id: &str, package: Option<&str>) -> AuthResult<()> {
    let (service, actor, id) = (auth.auth().clone(), actor.clone(), id.to_string());
    let package = package.map(|name| PackageName::parse(name).expect("a package name"));
    ferrobase_spawn::spawn_blocking(move || service.set_demo_package(&actor, &id, package.as_ref())).await.expect("the call ends")
}

/// The demo marker of the user `id`.
fn marker(auth: &TestAuth, id: &str) -> Option<String> {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT demo_package FROM users WHERE id = ?1", [&id], |row| row.get(0)))
        .expect("the user row")
}

/// The events `user.demo_set` and `user.demo_cleared`, as (event, user, actor, detail).
fn demo_events(auth: &TestAuth) -> Vec<(String, Option<String>, Option<String>, Value)> {
    auth.events()
        .into_iter()
        .filter(|event| event.event.starts_with("user.demo_"))
        .map(|event| (event.event, event.user, event.actor, event.detail))
        .collect()
}

/// R10: `set_demo_package` refuses a superuser, a manager and the first role (`invalid_target`) and a package actor
/// (`forbidden`), and writes no event for a refusal. On a member it sets the marker with one `user.demo_set`; a call
/// that changes nothing writes no event; a change to another package writes `user.demo_cleared` then `user.demo_set`;
/// `None` clears it with one `user.demo_cleared` of the old package.
#[tokio::test]
async fn set_demo_package_refuses_managers_and_superusers() {
    let auth = TestAuth::start(demo_settings()).await;
    let cli = Actor::Cli { uid: 0 };
    let superuser = auth.make_superuser().await;
    let manager = auth.make_user("admin").await;
    let owner = auth.make_user("owner").await;
    for (name, target) in [("a superuser", &superuser), ("a manager", &manager), ("the first role", &owner)] {
        let refused = set_demo(&auth, &cli, &target.id, Some("demo")).await.expect_err(name);
        assert_eq!((refused.code, refused.status), ("invalid_target", 422), "{name}");
        assert_eq!(marker(&auth, &target.id), None, "{name}");
    }
    let member = auth.make_user("member").await;
    let package = Actor::Package { name: "demo".into() };
    let refused = set_demo(&auth, &package, &member.id, Some("demo")).await.expect_err("a package actor");
    assert_eq!(refused.code, "forbidden");
    let missing = set_demo(&auth, &cli, &ferrobase_data::test_id("nobody"), Some("demo")).await.expect_err("no such user");
    assert_eq!(missing.code, "not_found");
    assert_eq!(demo_events(&auth), [], "no event for a refused call");

    set_demo(&auth, &cli, &member.id, Some("demo")).await.expect("a member");
    assert_eq!(marker(&auth, &member.id).as_deref(), Some("demo"));
    let set = ("user.demo_set".to_string(), Some(member.id.clone()), Some("cli".to_string()), json!({"package": "demo", "uid": 0}));
    assert_eq!(demo_events(&auth), std::slice::from_ref(&set));
    set_demo(&auth, &cli, &member.id, Some("demo")).await.expect("the same package again");
    assert_eq!(demo_events(&auth).len(), 1, "a call that changes nothing writes no event");
    set_demo(&auth, &cli, &member.id, Some("other")).await.expect("another package");
    assert_eq!(marker(&auth, &member.id).as_deref(), Some("other"));
    let event = |name: &str, package: &str| {
        (name.to_string(), Some(member.id.clone()), Some("cli".to_string()), json!({"package": package, "uid": 0}))
    };
    assert_eq!(demo_events(&auth), [set.clone(), event("user.demo_cleared", "demo"), event("user.demo_set", "other")]);
    set_demo(&auth, &cli, &member.id, None).await.expect("a clear");
    assert_eq!(marker(&auth, &member.id), None);
    let names: BTreeSet<String> = demo_events(&auth).into_iter().map(|(name, ..)| name).collect();
    assert_eq!(names, BTreeSet::from(["user.demo_set".to_string(), "user.demo_cleared".to_string()]));
    assert_eq!(demo_events(&auth).last(), Some(&event("user.demo_cleared", "other")));
    set_demo(&auth, &cli, &member.id, None).await.expect("a clear of no marker");
    assert_eq!(demo_events(&auth).len(), 4, "a clear of no marker writes no event");
}

/// R19: a clear of the demo marker ends the user's demo sessions of the old package (reason `demo_cleared`) in the
/// write, and closes their sockets (4003). An email-proof session of the same package, and a demo session of another
/// user, stay live. A change of the marker to another package ends the demo sessions of the old package too.
#[tokio::test]
async fn a_marker_clear_ends_demo_sessions() {
    let auth = TestAuth::start(demo_settings()).await;
    let cli = Actor::Cli { uid: 0 };
    let member = marked_member(&auth).await;
    let other = marked_member(&auth).await;
    let demo = auth.package_session(&member, "demo", "r", Proof::Demo).await.session.id;
    let email = auth.package_session(&member, "demo", "r", Proof::Email).await.session.id;
    let kept = auth.package_session(&other, "demo", "r", Proof::Demo).await.session.id;
    let demo_token = auth.package_session(&member, "demo", "r", Proof::Demo).await;
    let (mut client, ready) = auth.socket(&demo_token.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");

    set_demo(&auth, &cli, &member.id, None).await.expect("a clear");
    let rows: std::collections::BTreeMap<String, Option<String>> = package_rows(&auth, &member.id).into_iter().collect();
    let cleared = Some("demo_cleared".to_string());
    let expected = [(demo, cleared.clone()), (email, None), (demo_token.session.id.clone(), cleared.clone())];
    assert_eq!(rows, expected.into_iter().collect());
    assert_eq!(client.close_before_pong().await, Some(4003), "the socket of the demo session closes");
    assert_eq!(package_rows(&auth, &other.id), [(kept, None)], "the session of another user stays");

    set_demo(&auth, &cli, &other.id, Some("other")).await.expect("a change to another package");
    assert_eq!(package_rows(&auth, &other.id)[0].1, cleared, "a change ends the demo sessions of the old package");
}

/// R43 of `id` with `body` and the bearer `token`.
async fn r43(auth: &TestAuth, token: &str, id: &str, body: &Value) -> Reply {
    let bytes = serde_json::to_vec(body).expect("json");
    auth.http().with_bearer(token).send("PATCH", &format!("/api/auth/admin/users/{id}"), Some("application/json"), bytes).await
}

/// The role and the superuser flag of the user `id`.
fn role_of(auth: &TestAuth, id: &str) -> (String, bool) {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row("SELECT role, superuser FROM users WHERE id = ?1", [&id], |row| Ok((row.get(0)?, row.get(1)?)))
        })
        .expect("the user row")
}

/// A member with the demo marker `demo`.
async fn marked_member(auth: &TestAuth) -> TestUser {
    let member = auth.make_user("member").await;
    set_demo(auth, &Actor::Cli { uid: 0 }, &member.id, Some("demo")).await.expect("the marker");
    member
}

/// R10: a role change of a marked user to a manager role or to the first role, and a superuser grant, is
/// `demo_user_role` (409) in R43 and in the CLI ops; the row does not change. The positive control: a change to `guest`
/// passes.
#[tokio::test]
async fn a_marked_user_cannot_become_a_manager() {
    let auth = TestAuth::start(demo_settings()).await;
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let member = marked_member(&auth).await;
    for body in [json!({"role": "admin"}), json!({"role": "owner"}), json!({"superuser": true})] {
        let reply = r43(&auth, &token, &member.id, &body).await;
        assert_eq!((reply.status, code(&reply).as_str()), (409, "demo_user_role"), "{body}: {reply:?}");
        assert_eq!(role_of(&auth, &member.id), ("member".to_string(), false), "{body}");
    }
    for (op, args) in
        [("user.set_role", json!({"user": member.id, "role": "admin"})), ("user.set_superuser", json!({"user": member.id, "on": true}))]
    {
        let answer = auth.control(&json!({"v": 1, "op": op, "args": args})).await;
        assert_eq!(answer["error"]["code"], "demo_user_role", "{op}: {answer}");
    }
    assert_eq!(role_of(&auth, &member.id), ("member".to_string(), false));
    assert_eq!(marker(&auth, &member.id).as_deref(), Some("demo"));
    let reply = r43(&auth, &token, &member.id, &json!({"role": "guest"})).await;
    assert_eq!(reply.status, 200, "the positive control: {reply:?}");
    assert_eq!(role_of(&auth, &member.id).0, "guest");
}

/// R43 `demoPackage`: a manager is `forbidden`; a superuser needs step-up (a proof of 11 minutes is `reauth_required`, as
/// for `superuser`); with a new proof the marker is set, and `null` clears it. The events have the superuser as actor.
#[tokio::test]
async fn r43_demo_package_needs_a_superuser_and_step_up() {
    let auth = TestAuth::start(demo_settings()).await;
    let root = auth.make_superuser().await;
    let manager = auth.make_user("admin").await;
    let member = auth.make_user("member").await;
    let managed = auth.sign_in(&manager).await.access_token;
    let refused = r43(&auth, &managed, &member.id, &json!({"demoPackage": "demo"})).await;
    assert_eq!((refused.status, code(&refused).as_str()), (403, "forbidden"), "a manager: {refused:?}");
    let refresh = auth.sign_in(&root).await.refresh_token;
    auth.clock().advance(std::time::Duration::from_secs(11 * 60));
    // A refresh does not renew the proof (spec 19.3): the proof of the session is 11 minutes old.
    let refreshed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": refresh})).await;
    assert_eq!(refreshed.status, 200, "{refreshed:?}");
    let signed = refreshed.json()["accessToken"].as_str().expect("an access token").to_string();
    let stale = r43(&auth, &signed, &member.id, &json!({"demoPackage": "demo"})).await;
    let step = r43(&auth, &signed, &member.id, &json!({"superuser": true})).await;
    assert_eq!((stale.status, code(&stale)), (step.status, code(&step)), "the refusal of R43 superuser");
    assert_eq!((stale.status, code(&stale).as_str()), (403, "reauth_required"), "{stale:?}");
    assert_eq!(marker(&auth, &member.id), None);
    let fresh = auth.sign_in(&root).await.access_token;
    let set = r43(&auth, &fresh, &member.id, &json!({"demoPackage": "demo"})).await;
    assert_eq!(set.status, 200, "{set:?}");
    assert_eq!(marker(&auth, &member.id).as_deref(), Some("demo"));
    let cleared = r43(&auth, &fresh, &member.id, &json!({"demoPackage": null})).await;
    assert_eq!(cleared.status, 200, "{cleared:?}");
    assert_eq!(marker(&auth, &member.id), None);
    let actors: Vec<(String, Option<String>)> = demo_events(&auth).into_iter().map(|(name, _, actor, _)| (name, actor)).collect();
    let by_root = |name: &str| (name.to_string(), Some(root.id.clone()));
    assert_eq!(actors, [by_root("user.demo_set"), by_root("user.demo_cleared")]);
    let both = r43(&auth, &fresh, &member.id, &json!({"demoPackage": "demo", "name": "Ann"})).await;
    assert_eq!((both.status, code(&both).as_str()), (400, "invalid_request"), "demoPackage is alone in a patch: {both:?}");
    let bad = r43(&auth, &fresh, &member.id, &json!({"demoPackage": "Not A Package"})).await;
    assert_eq!((bad.status, code(&bad).as_str()), (400, "invalid_request"), "a package name: {bad:?}");
}

/// The control error code of `answer`.
fn control_code(answer: &Value) -> String {
    answer["error"]["code"].as_str().unwrap_or_default().to_string()
}

/// The stored password hash of the user `id`, and the count of the mail tokens of the user.
fn password_and_tokens(auth: &TestAuth, id: &str) -> (Option<String>, i64) {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row(
                "SELECT (SELECT password FROM _credentials WHERE user = ?1), (SELECT count(*) FROM _auth_tokens WHERE user = ?1)",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
        .expect("the rows")
}

/// Fix round 1, item 2 (ruling): a password from another person for a marked user is `demo_user_password` (409),
/// checked in the write: R45, the CLI `user.password_reset_link` and `user.set_password`, and the use (R14) of a link that
/// was made before the marker was set (the token stays). The positive control: with the marker cleared, each passes.
#[tokio::test]
async fn a_marked_user_gets_no_password_from_another_person() {
    let auth = TestAuth::start(demo_settings()).await;
    let root = auth.make_superuser().await;
    let member = auth.make_user("member").await;
    let early = auth.control(&json!({"v": 1, "op": "user.password_reset_link", "args": {"user": member.id}})).await;
    let early = early["result"]["token"].as_str().expect("a link before the marker").to_string();
    set_demo(&auth, &Actor::Cli { uid: 0 }, &member.id, Some("demo")).await.expect("the marker");
    let before = password_and_tokens(&auth, &member.id);

    let token = auth.sign_in(&root).await.access_token;
    let reset = format!("/api/auth/admin/users/{}/password-reset", member.id);
    let r45 = auth.http().with_bearer(&token).post(&reset, &json!({})).await;
    assert_eq!((r45.status, code(&r45).as_str()), (409, "demo_user_password"), "R45: {r45:?}");
    let link = auth.control(&json!({"v": 1, "op": "user.password_reset_link", "args": {"user": member.id}})).await;
    assert_eq!(control_code(&link), "demo_user_password", "{link}");
    let set = json!({"v": 1, "op": "user.set_password", "args": {"user": member.id, "password": "a long new password of ann"}});
    assert_eq!(control_code(&auth.control(&set).await), "demo_user_password");
    let confirm = json!({"token": early, "password": "a long new password of ann"});
    let used = auth.http().post("/api/auth/password/reset/confirm", &confirm).await;
    assert_eq!((used.status, code(&used).as_str()), (409, "demo_user_password"), "R14: {used:?}");
    assert_eq!(password_and_tokens(&auth, &member.id), before, "no refusal writes");

    set_demo(&auth, &Actor::Cli { uid: 0 }, &member.id, None).await.expect("the clear");
    let used = auth.http().post("/api/auth/password/reset/confirm", &confirm).await;
    assert_eq!(used.status, 204, "the token stayed: {used:?}");
    let token = auth.sign_in(&root).await.access_token;
    let r45 = auth.http().with_bearer(&token).post(&reset, &json!({})).await;
    assert_eq!(r45.status, 200, "{r45:?}");
    assert_eq!(control_code(&auth.control(&set).await), "", "the positive control of the CLI");
}

/// Fix round 2, item 2 (ruling): R14 refuses a marked user for every source of the token, also the `system` token of the
/// user's own R13 request: the password of a demo user changes only through its seed. The token stays; with the marker
/// cleared it works.
#[tokio::test]
async fn r14_refuses_a_marked_user_also_for_a_self_request() {
    let auth = TestAuth::start(demo_settings()).await;
    let member = marked_member(&auth).await;
    let requested = auth.http().post("/api/auth/password/reset/request", &json!({"email": member.email})).await;
    assert_eq!(requested.status, 202, "R13: {requested:?}");
    let mails = auth.mails().await;
    let mail = mails
        .iter()
        .rev()
        .find(|mail| mail.to == member.email && mail.kind == ferrobase_auth::mail::MailKind::Reset)
        .expect("a reset mail");
    let start = mail.text.find("fb_reset_").expect("a token in the mail");
    let token: String = mail.text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    let before = password_and_tokens(&auth, &member.id);
    let confirm = json!({"token": token, "password": "a long new password of ann"});
    let used = auth.http().post("/api/auth/password/reset/confirm", &confirm).await;
    assert_eq!((used.status, code(&used).as_str()), (409, "demo_user_password"), "{used:?}");
    assert_eq!(password_and_tokens(&auth, &member.id), before, "the refusal writes nothing");
    set_demo(&auth, &Actor::Cli { uid: 0 }, &member.id, None).await.expect("the clear");
    let used = auth.http().post("/api/auth/password/reset/confirm", &confirm).await;
    assert_eq!(used.status, 204, "the token stayed: {used:?}");
}

/// The values of a demo user that a seed of `demo` makes with no password.
fn passwordless(id: &str, email: &str) -> ferrobase_auth::ops::SeedDemoUser {
    ferrobase_auth::ops::SeedDemoUser {
        id: ferrobase_data::test_id(id),
        email: email.to_string(),
        name: Some("Demo".to_string()),
        username: None,
        role: "guest".to_string(),
    }
}

/// Fix round 1, item 3 (ruling): R39 gives a demo user with no password the state `package`, not `invited`; an
/// invited user is still `invited`.
#[tokio::test]
async fn r39_shows_a_passwordless_demo_user_as_package() {
    let auth = TestAuth::start(demo_settings()).await;
    let demo = PackageName::parse("demo").expect("a package name");
    let made = ferrobase_auth::ops::seed_demo_user_create(auth.auth(), &demo, passwordless("demo seed", "demo@example.test"))
        .await
        .expect("a demo user");
    let invited = auth
        .control(&json!({"v": 1, "op": "user.create", "args": {"email": "invited@example.test", "role": "member", "invite": true}}))
        .await;
    let invited = invited["result"]["user"]["id"].as_str().expect("an invited user").to_string();
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let page = auth.http().with_bearer(&token).get("/api/auth/admin/users").await;
    assert_eq!(page.status, 200, "{page:?}");
    let users = page.json()["users"].as_array().expect("users").clone();
    let state = |id: &str| users.iter().find(|user| user["id"] == id).map(|user| user["state"].clone());
    assert_eq!(state(&made.id), Some(json!("package")));
    assert_eq!(state(&invited), Some(json!("invited")));
    assert_eq!(state(&root.id), Some(json!("active")));
}

/// Fix round 1, item 5: a demo user whose email is the sign-in name of another `_credentials` row (data written outside
/// the runtime) is `conflict`, and nothing is written.
#[tokio::test]
async fn a_demo_user_with_a_taken_sign_in_name_is_conflict() {
    let auth = TestAuth::start(demo_settings()).await;
    let ghost = ferrobase_data::test_id("ghost");
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("INSERT INTO _credentials (user, email, password_at) VALUES (?1, 'taken@example.test', 1)", [&ghost])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("a row written outside the runtime");
    let demo = PackageName::parse("demo").expect("a package name");
    let refused = ferrobase_auth::ops::seed_demo_user_create(auth.auth(), &demo, passwordless("demo seed", "taken@example.test"))
        .await
        .expect_err("a taken sign-in name");
    assert_eq!((refused.code, refused.status), ("conflict", 409), "{}", refused.message);
    assert!(auth.auth().user_view(&ferrobase_data::test_id("demo seed")).is_err(), "no user row");
    assert!(demo_events(&auth).is_empty(), "no event");
}

/// Class K of the proof-code mails (T5): 5 for one normal-form email (another case of it is the same email), and 30 for
/// one client address, each request counted.
#[tokio::test]
async fn codes_per_email_and_address() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let address = |n: u8| std::net::IpAddr::from([192, 0, 2, n]);
    let email = |text: &str| ferrobase_auth::names::email(text).expect("an email");
    for n in 0..5u8 {
        let text = if n % 2 == 0 { "A@x.example" } else { "a@X.example" };
        auth.auth().package_code_check(&email(text), address(n)).unwrap_or_else(|error| panic!("check {n}: {error:?}"));
    }
    let refused = auth.auth().package_code_check(&email("a@x.example"), address(9)).expect_err("the 6th code of one email");
    assert_eq!((refused.code, refused.status), ("rate_limited", 429));
    assert!(refused.retry_after.is_some_and(|seconds| seconds > 0), "a wait");
    // The twin: another email passes.
    auth.auth().package_code_check(&email("b@x.example"), address(9)).expect("another email");
    // By one address: 30 in sum (this address has 1 from above), each of another email.
    let one = std::net::IpAddr::from([198, 51, 100, 1]);
    for n in 0..30 {
        auth.auth().package_code_check(&format!("user{n}@y.example"), one).unwrap_or_else(|error| panic!("address check {n}: {error:?}"));
    }
    let refused = auth.auth().package_code_check("other@y.example", one).expect_err("the 31st of one address");
    assert_eq!(refused.code, "rate_limited");
    auth.auth().package_code_check("other@y.example", std::net::IpAddr::from([198, 51, 100, 2])).expect("another address");
}

/// One call of `ensure`: the package, the proof as (package, email), the email, the role and the name.
struct EnsureCall {
    package: &'static str,
    proof: Option<(&'static str, String)>,
    email: String,
    role: String,
    name: Option<String>,
    ip: std::net::IpAddr,
}

impl EnsureCall {
    /// A call of `demo` with the role `guest` and a proof of `email` by `demo`.
    fn proved(email: &str) -> EnsureCall {
        let proof = ferrobase_auth::names::email(email).expect("an email");
        EnsureCall {
            package: "demo",
            proof: Some(("demo", proof)),
            email: email.to_string(),
            role: "guest".to_string(),
            name: None,
            ip: std::net::IpAddr::from([192, 0, 2, 1]),
        }
    }

    /// [`ferrobase_auth::service::Auth::package_ensure`] of this call, on the current thread.
    fn run(&self, auth: &ferrobase_auth::Auth) -> AuthResult<Ensured> {
        let package = PackageName::parse(self.package).expect("a package name");
        let proof_package = self.proof.as_ref().map(|(name, _)| PackageName::parse(name).expect("a package name"));
        let proof = match (&self.proof, &proof_package) {
            (Some((_, email)), Some(package)) => Some(ProvedEmail { package, email }),
            _ => None,
        };
        let args = EnsureArgs {
            package: &package,
            proof,
            email: &self.email,
            role: &self.role,
            name: self.name.as_deref(),
            ip: self.ip,
            user_agent: "ensure-browser/1.0",
        };
        auth.package_ensure(args)
    }

    /// This call on a blocking thread.
    async fn on(self, auth: &TestAuth) -> AuthResult<Ensured> {
        let service = auth.auth().clone();
        ferrobase_spawn::spawn_blocking(move || self.run(&service)).await.expect("the call ends")
    }
}

/// The ids of the users that are not deleted with the email `email`.
fn ids_of_email(auth: &TestAuth, email: &str) -> BTreeSet<String> {
    let email = email.to_string();
    auth.database()
        .auth_read(move |conn| {
            let mut statement = conn.prepare("SELECT id FROM users WHERE email = ?1 AND deleted = 0")?;
            statement.query_map([&email], |row| row.get(0))?.collect()
        })
        .expect("the users")
}

/// The `user.created` events, as (user, actor, detail).
fn created_events(auth: &TestAuth) -> Vec<(Option<String>, Option<String>, Value)> {
    auth.events().into_iter().filter(|event| event.event == "user.created").map(|event| (event.user, event.actor, event.detail)).collect()
}

/// Two threads that call `ensure` for one email at once make one user: both answers have its id, and one of them has
/// `created` true (the unique index of `_credentials.email`; the loser reads the winner).
#[tokio::test]
async fn ensure_creates_once() {
    let auth = TestAuth::start(demo_settings()).await;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let calls = (0..2).map(|_| {
        let (service, barrier) = (auth.auth().clone(), barrier.clone());
        ferrobase_spawn::spawn_blocking(move || {
            barrier.wait();
            EnsureCall::proved("ann@example.com").run(&service)
        })
    });
    let mut answers = Vec::new();
    for call in calls.collect::<Vec<_>>() {
        answers.push(call.await.expect("the call ends").expect("an answer"));
    }
    let ids = ids_of_email(&auth, "ann@example.com");
    assert_eq!(ids.len(), 1, "one user: {ids:?}");
    let created: BTreeSet<bool> = answers.iter().map(|answer| answer.created).collect();
    assert_eq!(created, BTreeSet::from([true, false]), "{answers:?}");
    let answered: BTreeSet<String> = answers.iter().map(|answer| answer.id.clone()).collect();
    assert_eq!(answered, ids, "both answers have the one id");
    assert_eq!(created_events(&auth).len(), 1, "one event");
}

/// A new user of `ensure` has the role of the call, a verified email, the local part as its name, a `_credentials` row
/// with the email, no password and the mark `package_made_at`; it is active (R41 is `conflict`); one event
/// `user.created` with the actor `package:demo`. A given name is kept.
#[tokio::test]
async fn ensure_makes_an_active_guest() {
    let auth = TestAuth::start(demo_settings()).await;
    let made = EnsureCall::proved("Ann@Example.com").on(&auth).await.expect("a new user");
    assert!(made.created);
    assert_eq!((made.role.as_str(), made.name.as_str(), made.email.as_str()), ("guest", "ann", "ann@example.com"));
    assert_eq!(
        made.answer(),
        json!({"user": {"id": made.id, "role": "guest", "name": "ann", "email": "ann@example.com"}, "created": true})
    );
    let id = made.id.clone();
    let (verified, email, password, password_at, mark): (bool, Option<String>, Option<String>, i64, Option<i64>) = auth
        .database()
        .auth_read(move |conn| {
            conn.query_row(
                "SELECT u.email_verified, c.email, c.password, c.password_at, c.package_made_at \
                 FROM users u JOIN _credentials c ON c.user = u.id WHERE u.id = ?1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
        })
        .expect("the rows");
    assert!(verified, "email_verified");
    assert_eq!((email.as_deref(), password, password_at), (Some("ann@example.com"), None, 0));
    assert!(mark.is_some(), "the mark package_made_at");
    let sources: Vec<(String, String)> =
        auth.events().into_iter().filter(|event| event.event == "user.created").map(|event| (event.ip, event.user_agent)).collect();
    assert_eq!(sources, [("192.0.2.0/24".to_string(), "ensure-browser/1.0".to_string())], "the source of the route request");
    assert_eq!(
        created_events(&auth),
        [(Some(made.id.clone()), Some("package:demo".to_string()), json!({"package": "demo", "email": "ann@example.com"}))]
    );
    let manager = auth.make_user("admin").await;
    let token = auth.sign_in(&manager).await.access_token;
    let again = auth.http().with_bearer(&token).post(&format!("/api/auth/admin/users/{}/invite", made.id), &json!({})).await;
    assert_eq!((again.status, code(&again).as_str()), (409, "conflict"), "the user is active: {again:?}");
    let named = EnsureCall { name: Some("Bea B".to_string()), ..EnsureCall::proved("bea@example.com") };
    assert_eq!(named.on(&auth).await.expect("a named user").name, "Bea B");
    let member = EnsureCall { role: "member".to_string(), ..EnsureCall::proved("cy@example.com") };
    assert_eq!(member.on(&auth).await.expect("a member").role, "member", "the role of the call");
}

/// The values of the user `id` that `ensure` must not change, and its credential.
fn user_state(auth: &TestAuth, id: &str) -> String {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row(
                "SELECT u.name, u.email, u.role, u.email_verified, u.disabled, u.superuser, u.demo_package, \
                 c.email, c.password, c.password_at, c.package_made_at FROM users u JOIN _credentials c ON c.user = u.id WHERE u.id = ?1",
                [&id],
                |row| (0..11).map(|index| row.get_ref(index).map(|value| format!("{value:?}"))).collect::<Result<Vec<_>, _>>(),
            )
        })
        .expect("the rows")
        .join("|")
}

/// Q4: `ensure` of the email of an existing member answers that member as it is (its role, `created` false) and
/// changes nothing, also its `email_verified` 0; it writes no event.
#[tokio::test]
async fn ensure_changes_no_existing_user() {
    let auth = TestAuth::start(demo_settings()).await;
    let member = auth.make_user("member").await;
    let id = member.id.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET email_verified = 0 WHERE id = ?1", [&id])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("email_verified 0");
    let before = user_state(&auth, &member.id);
    let found = EnsureCall::proved(&member.email).on(&auth).await.expect("the member");
    assert_eq!((found.id.as_str(), found.role.as_str(), found.created), (member.id.as_str(), "member", false));
    assert_eq!(user_state(&auth, &member.id), before, "the row is unchanged");
    assert!(created_events(&auth).is_empty(), "no event");
}

/// The refusals of `ensure`, in order: a bad name (`invalid_request`) and a bad email (`invalid_email`) before the
/// proof; no proof, a proof of another email and a proof of package `other` (`proof_required`); a role that breaks the
/// fixed bound (`invalid_target`: the manager role `admin`, the first role `owner`, a role that is not in `auth.roles`),
/// also for an email of a user that exists; then class K by the address (30 in 15 minutes; a refusal before it does not
/// count). No refusal writes a user.
#[tokio::test]
async fn ensure_refusals_in_order() {
    let auth = TestAuth::start(demo_settings()).await;
    let held = &auth;
    let refused = move |call: EnsureCall| async move { call.on(held).await.expect_err("refused") };
    let good = || EnsureCall::proved("ann@example.com");
    let long_name = EnsureCall { name: Some("n".repeat(201)), proof: None, ..good() };
    assert_eq!(refused(long_name).await.code, "invalid_request", "a name of 201 bytes, before the proof");
    let bad_email = EnsureCall { email: "not an email".to_string(), proof: None, ..good() };
    assert_eq!(refused(bad_email).await.code, "invalid_email", "before the proof");
    let no_proof = refused(EnsureCall { proof: None, ..good() }).await;
    assert_eq!((no_proof.code, no_proof.status), ("proof_required", 403));
    let other_email = EnsureCall { proof: Some(("demo", "bea@example.com".to_string())), ..good() };
    assert_eq!(refused(other_email).await.code, "proof_required", "a proof of another email");
    let other_package = EnsureCall { proof: Some(("other", "ann@example.com".to_string())), ..good() };
    assert_eq!(refused(other_package).await.code, "proof_required", "a proof of another package");
    let with_role = |role: &str| EnsureCall { role: role.to_string(), ..good() };
    let unproved = refused(EnsureCall { proof: None, ..with_role("admin") }).await;
    assert_eq!(unproved.code, "proof_required", "no proof and a bad role: the proof first");
    for (role, what) in [("admin", "a manager role"), ("owner", "the first role"), ("nosuch", "a role not in auth.roles")] {
        let error = refused(with_role(role)).await;
        assert_eq!((error.code, error.status), ("invalid_target", 422), "{what}: {}", error.message);
    }
    assert!(ids_of_email(&auth, "ann@example.com").is_empty(), "no refusal wrote a user");
    let member = auth.make_user("member").await;
    let found = EnsureCall { role: "admin".to_string(), ..EnsureCall::proved(&member.email) };
    assert_eq!(refused(found).await.code, "invalid_target", "a bad role fails also for a user that exists");
    // Class K by the address: the refusals above did not count, so 30 calls pass and the 31st is `rate_limited`.
    for n in 0..30 {
        EnsureCall::proved(&member.email).on(&auth).await.unwrap_or_else(|error| panic!("call {n}: {error:?}"));
    }
    let limited = refused(EnsureCall::proved(&member.email)).await;
    assert_eq!((limited.code, limited.status), ("rate_limited", 429));
    let other = EnsureCall { ip: std::net::IpAddr::from([192, 0, 2, 2]), ..EnsureCall::proved(&member.email) };
    assert!(other.on(&auth).await.is_ok(), "another address passes");
}

/// A `_credentials` row with the email and no user (data written outside the runtime): the insert loses on the unique
/// index, the new read finds no user, and the answer is `conflict` with nothing written.
#[tokio::test]
async fn ensure_of_a_taken_sign_in_name_is_conflict() {
    let auth = TestAuth::start(demo_settings()).await;
    let ghost = ferrobase_data::test_id("ghost");
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("INSERT INTO _credentials (user, email, password_at) VALUES (?1, 'taken@example.test', 1)", [&ghost])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("a row written outside the runtime");
    let refused = EnsureCall::proved("taken@example.test").on(&auth).await.expect_err("a taken sign-in name");
    assert_eq!((refused.code, refused.status), ("conflict", 409), "{}", refused.message);
    assert!(ids_of_email(&auth, "taken@example.test").is_empty(), "no user row");
    assert!(created_events(&auth).is_empty(), "no event");
}

/// One call of `start`: the package, the proved email, the demo option, the user, the reason, the ttl and the request.
struct StartCall {
    package: &'static str,
    proof_email: Option<String>,
    demo: bool,
    user: String,
    reason: String,
    ttl_ms: Option<i64>,
    ip: std::net::IpAddr,
    browser: bool,
}

impl StartCall {
    /// A native start of `demo` for `user` with a proof of `email` (in its normal form).
    fn proved(user: &TestUser) -> StartCall {
        let proof = ferrobase_auth::names::email(&user.email).expect("an email");
        StartCall { proof_email: Some(proof), ..StartCall::bare(&user.id) }
    }

    /// A native demo start (`demo: true`) of `demo` for the user `id`, with no proof.
    fn demo(id: &str) -> StartCall {
        StartCall { demo: true, ..StartCall::bare(id) }
    }

    /// A native normal start of `demo` for the user `id` with no proof.
    fn bare(id: &str) -> StartCall {
        StartCall {
            package: "demo",
            proof_email: None,
            demo: false,
            user: id.to_string(),
            reason: "the demo".to_string(),
            ttl_ms: None,
            ip: std::net::IpAddr::from([192, 0, 2, 1]),
            browser: false,
        }
    }

    /// [`ferrobase_auth::service::Auth::package_start`] of this call, on the current thread.
    fn run(&self, auth: &ferrobase_auth::Auth) -> AuthResult<SessionAnswer> {
        let package = PackageName::parse(self.package).expect("a package name");
        let request = Request { ip: self.ip, user_agent: "start-browser/1.0", browser: self.browser };
        let args = StartArgs {
            package: &package,
            proof_email: self.proof_email.as_deref(),
            demo: self.demo,
            user: &self.user,
            reason: &self.reason,
            ttl_ms: self.ttl_ms,
            request: &request,
        };
        auth.package_start(args)
    }

    /// This call on a blocking thread.
    async fn on(self, auth: &TestAuth) -> AuthResult<SessionAnswer> {
        let service = auth.auth().clone();
        ferrobase_spawn::spawn_blocking(move || self.run(&service)).await.expect("the call ends")
    }
}

/// One SQL statement on the auth tables, as a system write (the test sets the state of a target); `?1` is `id`, when
/// the statement has it.
fn exec(auth: &TestAuth, sql: &'static str, id: &str) {
    let id = id.to_string();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            if sql.contains("?1") {
                tx.execute(sql, [&id])?;
            } else {
                tx.execute(sql, [])?;
            }
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .unwrap_or_else(|error| panic!("{sql}: {error:?}"));
}

/// The ids of the package sessions of the user `id`, as (id, ended reason).
fn package_rows(auth: &TestAuth, id: &str) -> Vec<(String, Option<String>)> {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            let mut statement = conn.prepare("SELECT id, ended_reason FROM _sessions WHERE user = ?1 AND kind = 'package' ORDER BY seq")?;
            statement.query_map([&id], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
        })
        .expect("the sessions")
}

/// The settings of the start tests: the roles of the demo marker tests, and a plain-http public URL that is not local,
/// so that a browser start is `insecure_transport`.
fn start_settings() -> SettingsPatch {
    demo_settings().set("http.publicUrl", "http://192.168.1.5:8080")
}

/// R13: one user breaks each check at once; each step removes one cause, in the order of R13, and the next refusal comes:
/// `not_found` (deleted: a twin, because a delete cannot be undone), `user_disabled`, `invalid_target` (a superuser
/// with the role `guest`; the manager role `admin`; the first role `owner`; a role that is not in `auth.roles`),
/// `proof_required` (a normal start with no proof; a demo start with no marker and with the marker of another package; a
/// normal start of a user with the marker of this package), `mfa_enrolled`, `mfa_required`, `insecure_transport`. Each
/// call is a browser request on a plain-http
/// public URL until the `insecure_transport` step, so that check is the last one; then a native start passes. No refusal
/// writes a session row.
#[tokio::test]
async fn start_refusals_in_order() {
    let auth = TestAuth::start(start_settings()).await;
    // Another superuser and another owner, so that the target can stop being one.
    auth.make_superuser().await;
    auth.make_user("owner").await;
    let new = || NewTestUser { role: "guest".to_string(), superuser: true, disabled: true, ..NewTestUser::default() };
    // A delete cannot be undone, so the first step is a twin of the target with each cause and the delete.
    let deleted = auth.make_user_with(new()).await;
    auth.enrol_totp(&deleted.id).await;
    exec(&auth, "UPDATE users SET deleted = 1 WHERE id = ?1", &deleted.id);
    let error = StartCall { browser: true, ..StartCall::proved(&deleted) }.on(&auth).await.expect_err("deleted");
    assert_eq!((error.code, error.status), ("not_found", 404), "deleted");
    assert!(package_rows(&auth, &deleted.id).is_empty(), "deleted: no session row");
    let target = auth.make_user_with(new()).await;
    let id = target.id.clone();
    auth.enrol_totp(&id).await;
    exec(&auth, "INSERT INTO _settings (key, value, updated_at) VALUES ('requireMfa', 'true', 0)", "");
    let (held, kept) = (&auth, id.clone());
    let refused = move |call: StartCall, what: &'static str| {
        let kept = kept.clone();
        async move {
            let error = call.on(held).await.expect_err(what);
            assert!(package_rows(held, &kept).is_empty(), "{what}: no session row");
            (error.code, error.status)
        }
    };
    // A browser request until the `insecure_transport` step.
    let proved = || StartCall { browser: true, ..StartCall::proved(&target) };
    let bare = || StartCall { browser: true, ..StartCall::bare(&id) };
    let demo = || StartCall { browser: true, ..StartCall::demo(&id) };
    assert_eq!(refused(proved(), "disabled").await, ("user_disabled", 403));
    exec(&auth, "UPDATE users SET disabled = 0 WHERE id = ?1", &id);
    assert_eq!(refused(proved(), "a superuser of the role guest").await, ("invalid_target", 422));
    exec(&auth, "UPDATE users SET superuser = 0, role = 'admin' WHERE id = ?1", &id);
    assert_eq!(refused(proved(), "the manager role admin").await, ("invalid_target", 422));
    exec(&auth, "UPDATE users SET role = 'owner' WHERE id = ?1", &id);
    assert_eq!(refused(proved(), "the first role owner").await, ("invalid_target", 422));
    exec(&auth, "UPDATE users SET role = 'nosuch' WHERE id = ?1", &id);
    assert_eq!(refused(proved(), "a role not in auth.roles").await, ("invalid_target", 422));
    exec(&auth, "UPDATE users SET role = 'guest' WHERE id = ?1", &id);
    assert_eq!(refused(bare(), "a normal start with no proof").await, ("proof_required", 403));
    assert_eq!(refused(demo(), "a demo start with no marker").await, ("proof_required", 403));
    exec(&auth, "UPDATE users SET demo_package = 'other' WHERE id = ?1", &id);
    assert_eq!(refused(demo(), "a demo start with the marker of another package").await, ("proof_required", 403));
    exec(&auth, "UPDATE users SET demo_package = 'demo' WHERE id = ?1", &id);
    assert_eq!(refused(bare(), "the marker, but a normal start with no proof").await, ("proof_required", 403));
    assert_eq!(refused(demo(), "a confirmed TOTP").await, ("mfa_enrolled", 403));
    exec(&auth, "DELETE FROM _totp WHERE user = ?1", &id);
    assert_eq!(refused(demo(), "requireMfa").await, ("mfa_required", 403));
    exec(&auth, "DELETE FROM _settings WHERE key = 'requireMfa'", "");
    assert_eq!(refused(demo(), "a browser on plain http").await, ("insecure_transport", 403));
    let started = StartCall::demo(&id).on(&auth).await.expect("a native demo start passes");
    assert_eq!(package_rows(&auth, &id), [(started.session.id.clone(), None)], "one live row");
    assert_eq!(row(&auth, &started.session.id).1, "demo", "a demo start");
}

/// `owner` and `admin` are refused by name (`POWER_ROLES`), also when they are not manager roles and not the first role:
/// `ensure` does not give them, `start` and a demo start do not start a session of them, and they do not get the demo
/// marker. `guest` of the same settings passes, so the refusal is the role.
#[tokio::test]
async fn power_roles_are_refused_by_name() {
    let settings =
        SettingsPatch::default().set("auth.roles", "lead,owner,admin,guest").set("auth.managerRoles", "lead").set("auth.firstRole", "lead");
    let auth = TestAuth::start(settings).await;
    let cli = Actor::Cli { uid: 0 };
    for role in ["owner", "admin"] {
        let call = EnsureCall { role: role.to_string(), ..EnsureCall::proved("ann@example.com") };
        let error = call.on(&auth).await.expect_err("ensure of a power role");
        assert_eq!((error.code, error.status), ("invalid_target", 422), "ensure {role}: {}", error.message);
        let user = auth.make_user(role).await;
        let error = StartCall::proved(&user).on(&auth).await.expect_err("start of a power role");
        assert_eq!(error.code, "invalid_target", "start {role}");
        let error = set_demo(&auth, &cli, &user.id, Some("demo")).await.expect_err("the marker on a power role");
        assert_eq!(error.code, "invalid_target", "the marker on {role}");
        assert!(package_rows(&auth, &user.id).is_empty(), "{role}: no session row");
    }
    assert!(ids_of_email(&auth, "ann@example.com").is_empty(), "no refusal wrote a user");
    let guest = EnsureCall::proved("ann@example.com").on(&auth).await.expect("ensure of guest");
    assert!(guest.created, "a new guest");
}

/// A start with an email proof writes the row (kind `package`, package `demo`, the reason, method `email`, `proved_at`
/// 0) and one event `session.package_start` with the actor `package:demo`; a native answer has a refresh token and the
/// session kind `package`.
#[tokio::test]
async fn start_writes_the_row_and_event() {
    let auth = TestAuth::start(demo_settings()).await;
    let user = auth.make_user("guest").await;
    let answer = StartCall::proved(&user).on(&auth).await.expect("a start");
    let id = answer.session.id.clone();
    assert_eq!(row(&auth, &id), ("package".into(), "email".into(), Some("demo".into()), Some("the demo".into()), 0));
    assert_eq!((answer.session.kind, answer.session.proved_at, answer.session.mfa), ("package", 0, false));
    assert!(answer.refresh_token.as_deref().is_some_and(|token| token.starts_with("fb_rt_")), "a refresh token");
    assert_eq!(answer.user.id, user.id);
    let events: Vec<_> = auth.events().into_iter().filter(|event| event.event == "session.package_start").collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].actor.as_deref(), Some("package:demo"));
    assert_eq!(events[0].detail, json!({"package": "demo", "reason": "the demo", "proof": "email"}));
    assert_eq!((events[0].user.as_deref(), events[0].session.as_deref()), (Some(user.id.as_str()), Some(id.as_str())));
    assert_eq!((events[0].ip.as_str(), events[0].user_agent.as_str()), ("192.0.2.0/24", "start-browser/1.0"));
}

/// The proof of `ANN@Example.com` (the normal form, as the proof slot keeps it) matches the user `ann@example.com`.
#[tokio::test]
async fn a_proof_of_another_case_matches() {
    let auth = TestAuth::start(demo_settings()).await;
    let new = NewTestUser { role: "guest".to_string(), email: Some("ann@example.com".to_string()), ..NewTestUser::default() };
    let user = auth.make_user_with(new).await;
    let proof = ferrobase_auth::names::email("ANN@Example.com").expect("an email");
    let answer = StartCall { proof_email: Some(proof), ..StartCall::bare(&user.id) }.on(&auth).await.expect("a start");
    assert_eq!(row(&auth, &answer.session.id).1, "email");
}

/// A proof of `ann@example.com`, then the user's email changes to `bob@example.com`: the start is `proof_required`.
#[tokio::test]
async fn a_proof_of_the_old_email_is_refused() {
    let auth = TestAuth::start(demo_settings()).await;
    let new = NewTestUser { role: "guest".to_string(), email: Some("ann@example.com".to_string()), ..NewTestUser::default() };
    let user = auth.make_user_with(new).await;
    let call = || StartCall { proof_email: Some("ann@example.com".to_string()), ..StartCall::bare(&user.id) };
    exec(&auth, "UPDATE _credentials SET email = 'bob@example.com' WHERE user = ?1", &user.id);
    exec(&auth, "UPDATE users SET email = 'bob@example.com' WHERE id = ?1", &user.id);
    let refused = call().on(&auth).await.expect_err("the old email");
    assert_eq!(refused.code, "proof_required");
    assert!(package_rows(&auth, &user.id).is_empty());
    // The twin: the proof of the new email passes.
    let proved = StartCall { proof_email: Some("bob@example.com".to_string()), ..StartCall::bare(&user.id) };
    assert!(proved.on(&auth).await.is_ok());
}

/// The `expires_at` of the session row `id`.
fn expires_at(auth: &TestAuth, id: &str) -> i64 {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT expires_at FROM _sessions WHERE id = ?1", [&id], |row| row.get(0)))
        .expect("the session row")
}

/// R14: a ttl under 300000 ms and over `auth.sessionMaxDays` is `invalid_request`; a ttl of 300000 gives `expires_at` =
/// now + 300000; no ttl gives now + `auth.sessionMaxDays`.
#[tokio::test]
async fn ttl_bounds() {
    let auth = TestAuth::start(demo_settings().set("auth.sessionMaxDays", "2").set("auth.sessionIdleDays", "1")).await;
    let user = auth.make_user("guest").await;
    let max = 2 * 24 * 60 * 60 * 1000;
    for ttl in [299_999, max + 1, -1] {
        let refused = StartCall { ttl_ms: Some(ttl), ..StartCall::proved(&user) }.on(&auth).await.expect_err("a ttl out of bounds");
        assert_eq!((refused.code, refused.status), ("invalid_request", 400), "ttl {ttl}");
    }
    assert!(package_rows(&auth, &user.id).is_empty());
    let now = auth.clock().now_ms();
    let short = StartCall { ttl_ms: Some(300_000), ..StartCall::proved(&user) }.on(&auth).await.expect("5 minutes");
    assert_eq!(expires_at(&auth, &short.session.id), now + 300_000);
    // The access token (600 s by default) does not outlive the session, also after a refresh.
    assert_eq!(short.expires_at, now + 300_000, "the access token of the start");
    auth.clock().advance(std::time::Duration::from_secs(60));
    let token = short.refresh_token.clone().expect("a refresh token");
    let refreshed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": token})).await;
    assert_eq!(refreshed.status, 200, "{refreshed:?}");
    assert_eq!(refreshed.json()["expiresAt"].as_i64(), Some(now + 300_000), "the access token of a refresh");
    let now = auth.clock().now_ms();
    let longest = StartCall { ttl_ms: Some(max), ..StartCall::proved(&user) }.on(&auth).await.expect("sessionMaxDays");
    assert_eq!(expires_at(&auth, &longest.session.id), now + max);
    let normal = StartCall::proved(&user).on(&auth).await.expect("no ttl");
    assert_eq!(expires_at(&auth, &normal.session.id), now + max);
}

/// R21: with `auth.packageSessions.maxPerUser` 2, the third start ends the first (reason `replaced`) and the other two
/// stay live. A session of the same user and another package is not counted and stays live.
#[tokio::test]
async fn the_cap_ends_the_oldest() {
    let auth = TestAuth::start(demo_settings().set("auth.packageSessions.maxPerUser", "2")).await;
    let user = auth.make_user("guest").await;
    let other = StartCall { package: "other", ..StartCall::demo(&user.id) };
    exec(&auth, "UPDATE users SET demo_package = 'other' WHERE id = ?1", &user.id);
    let kept = other.on(&auth).await.expect("a session of package other").session.id;
    let mut ids = Vec::new();
    for n in 0..3 {
        ids.push(StartCall::proved(&user).on(&auth).await.unwrap_or_else(|error| panic!("start {n}: {error:?}")).session.id);
    }
    let rows: std::collections::BTreeMap<String, Option<String>> = package_rows(&auth, &user.id).into_iter().collect();
    let expected: std::collections::BTreeMap<String, Option<String>> =
        [(kept, None), (ids[0].clone(), Some("replaced".to_string())), (ids[1].clone(), None), (ids[2].clone(), None)]
            .into_iter()
            .collect();
    assert_eq!(rows, expected);
}

/// Class K of the starts: 10 email-proof starts of one target pass and the 11th is `rate_limited`. Demo starts of one
/// target from different addresses are not limited by the target (11 pass), but by the demo ceiling
/// [`DEMO_STARTS_PER_HOUR`] (the next one is `rate_limited`). One address passes 30 starts and ensures in sum; the 31st
/// is `rate_limited`.
#[tokio::test]
async fn limits_of_class_k() {
    let auth = TestAuth::start(demo_settings()).await;
    let address = |n: u8| std::net::IpAddr::from([198, 51, 100, n]);
    let target = auth.make_user("guest").await;
    for n in 0..10u8 {
        let call = StartCall { ip: address(n), ..StartCall::proved(&target) };
        call.on(&auth).await.unwrap_or_else(|error| panic!("email start {n}: {error:?}"));
    }
    let limited = StartCall { ip: address(10), ..StartCall::proved(&target) }.on(&auth).await.expect_err("the 11th of one target");
    assert_eq!((limited.code, limited.status), ("rate_limited", 429));
    let demo = auth.make_user("guest").await;
    exec(&auth, "UPDATE users SET demo_package = 'demo' WHERE id = ?1", &demo.id);
    for n in 0..11u8 {
        let call = StartCall { ip: address(20 + n), ..StartCall::demo(&demo.id) };
        call.on(&auth).await.unwrap_or_else(|error| panic!("demo start {n}: {error:?}"));
    }
    // The demo ceiling: each start from its own address, so class K by the address does not stop it first.
    let capped = auth.make_user("guest").await;
    exec(&auth, "UPDATE users SET demo_package = 'demo' WHERE id = ?1", &capped.id);
    let spread = |n: u32| std::net::IpAddr::from([10, 1, u8::try_from(n / 256).unwrap(), u8::try_from(n % 256).unwrap()]);
    for n in 0..DEMO_STARTS_PER_HOUR {
        let call = StartCall { ip: spread(n), ..StartCall::demo(&capped.id) };
        call.on(&auth).await.unwrap_or_else(|error| panic!("ceiling start {n}: {error:?}"));
    }
    let over = StartCall { ip: spread(DEMO_STARTS_PER_HOUR), ..StartCall::demo(&capped.id) };
    let over = over.on(&auth).await.expect_err("one over the ceiling");
    assert_eq!(over.code, "rate_limited", "{}", over.message);
    // One address: 15 demo starts and 15 ensures pass, the 31st request is `rate_limited`.
    let one = std::net::IpAddr::from([203, 0, 113, 1]);
    let member = auth.make_user("member").await;
    for n in 0..15 {
        StartCall { ip: one, ..StartCall::demo(&demo.id) }.on(&auth).await.unwrap_or_else(|error| panic!("start {n}: {error:?}"));
        let ensure = EnsureCall { ip: one, ..EnsureCall::proved(&member.email) };
        ensure.on(&auth).await.unwrap_or_else(|error| panic!("ensure {n}: {error:?}"));
    }
    let limited = StartCall { ip: one, ..StartCall::demo(&demo.id) }.on(&auth).await.expect_err("the 31st of one address");
    assert_eq!(limited.code, "rate_limited");
}

/// The demo option of a start (`demo: true`): a demo start of a user whose marker is this package starts with no proof
/// (method `demo`). The same demo start from another package, or of a user with no marker, is `proof_required`. A
/// normal start of the marked user still needs the email proof. No grant and no manifest field is read: a user of the
/// role `member` starts too, as each role that is not a manager role or the first role.
#[tokio::test]
async fn a_demo_start_needs_the_marker_of_this_package() {
    let auth = TestAuth::start(demo_settings()).await;
    let marked = auth.make_user("member").await;
    exec(&auth, "UPDATE users SET demo_package = 'demo' WHERE id = ?1", &marked.id);
    let plain = auth.make_user("guest").await;

    let started = StartCall::demo(&marked.id).on(&auth).await.expect("a demo start of a marked user");
    assert_eq!(row(&auth, &started.session.id).1, "demo", "the method of a demo start");
    let other = StartCall { package: "other", ..StartCall::demo(&marked.id) }.on(&auth).await.expect_err("another package");
    assert_eq!((other.code, other.status), ("proof_required", 403), "{}", other.message);
    let unmarked = StartCall::demo(&plain.id).on(&auth).await.expect_err("an unmarked user");
    assert_eq!((unmarked.code, unmarked.status), ("proof_required", 403), "{}", unmarked.message);
    let normal = StartCall::bare(&marked.id).on(&auth).await.expect_err("a normal start with no proof");
    assert_eq!(normal.code, "proof_required");
    let proved = StartCall::proved(&marked).on(&auth).await.expect("a normal start with the proof");
    assert_eq!(row(&auth, &proved.session.id).1, "email");
    assert_eq!(package_rows(&auth, &plain.id), [], "a refused start writes no row");
}

/// [`ferrobase_auth::service::Auth::set_installed_packages`] with `packages`, on a blocking thread: how many sessions
/// ended.
async fn set_installed(auth: &TestAuth, packages: &[&str]) -> AuthResult<usize> {
    let (service, packages) = (auth.auth().clone(), packages.iter().map(ToString::to_string).collect::<BTreeSet<_>>());
    ferrobase_spawn::spawn_blocking(move || service.set_installed_packages(&packages)).await.expect("the call ends")
}

/// R19, review I2: the check of the installed packages is in the write. A start of a package that is not installed is
/// `not_found` (404) and writes no row. An uninstall takes the package out of the set and ends its live session
/// (`package_revoked`); a start after it is refused; an install gives the start back.
#[tokio::test]
async fn a_start_needs_an_installed_package() {
    let auth = TestAuth::start(demo_settings()).await;
    let user = auth.make_user("guest").await;
    let live = StartCall::proved(&user).on(&auth).await.expect("a start of demo").session.id;
    let ghost = StartCall { package: "ghost", ..StartCall::proved(&user) }.on(&auth).await.expect_err("ghost is not installed");
    assert_eq!((ghost.code, ghost.status), ("not_found", 404), "{}", ghost.message);

    assert_eq!(set_installed(&auth, &["other"]).await.expect("an uninstall of demo"), 1, "one session ended");
    assert_eq!(package_rows(&auth, &user.id), [(live.clone(), Some("package_revoked".to_string()))]);
    let refused = StartCall::proved(&user).on(&auth).await.expect_err("a start after the uninstall");
    assert_eq!(refused.code, "not_found");
    assert_eq!(package_rows(&auth, &user.id).len(), 1, "a refused start writes no row");

    assert_eq!(set_installed(&auth, &["demo", "other"]).await.expect("an install"), 0);
    let back = StartCall::proved(&user).on(&auth).await.expect("a start after the install").session.id;
    let ids: BTreeSet<String> = package_rows(&auth, &user.id).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, BTreeSet::from([live, back]));
}

/// The reason of the end of each package session of the user `id`, by session id (`None`: live).
fn reasons(auth: &TestAuth, id: &str) -> std::collections::BTreeMap<String, Option<String>> {
    package_rows(auth, id).into_iter().collect()
}

/// R19: the installed packages of the app (a start of the server, an operation) end in one write each live package
/// session of a package that is not installed, of each proof. Each session of an installed package stays live, the demo
/// sessions too.
#[tokio::test]
async fn the_installed_packages_end_the_sessions_of_the_others() {
    let auth = TestAuth::start(demo_settings()).await;
    let (guest, member) = (auth.make_user("guest").await, auth.make_user("member").await);
    let kept = auth.package_session(&guest, "demo", "r", Proof::Email).await.session.id;
    let by_demo = auth.package_session(&guest, "demo", "r", Proof::Demo).await.session.id;
    let ghost = auth.package_session(&guest, "ghost", "r", Proof::Email).await.session.id;
    let ghost_demo = auth.package_session(&member, "ghost", "r", Proof::Demo).await.session.id;
    let of_member = auth.package_session(&member, "other", "r", Proof::Email).await.session.id;
    assert_eq!(set_installed(&auth, &["demo", "other"]).await.expect("the packages of the app"), 2);
    let revoked = Some("package_revoked".to_string());
    assert_eq!(reasons(&auth, &guest.id), [(kept, None), (by_demo, None), (ghost, revoked.clone())].into());
    assert_eq!(reasons(&auth, &member.id), [(ghost_demo, revoked), (of_member, None)].into());
}

/// R19: an ensure needs an installed package, as a start does. After an uninstall it is `not_found` (404): it makes no
/// user, and it does not give a user that exists. An install gives the ensure back.
#[tokio::test]
async fn an_ensure_needs_an_installed_package() {
    let auth = TestAuth::start(demo_settings()).await;
    let made = EnsureCall::proved("first@example.test").on(&auth).await.expect("an ensure");
    assert!(made.created);
    set_installed(&auth, &["other"]).await.expect("an uninstall of demo");
    for email in ["new@example.test", "first@example.test"] {
        let refused = EnsureCall::proved(email).on(&auth).await.expect_err("an ensure after the uninstall");
        assert_eq!((refused.code, refused.status), ("not_found", 404), "{email}: {}", refused.message);
    }
    assert!(ids_of_email(&auth, "new@example.test").is_empty(), "no user row");
    set_installed(&auth, &["demo", "other"]).await.expect("an install");
    let back = EnsureCall::proved("new@example.test").on(&auth).await.expect("an ensure after the install");
    assert!(back.created);
}

/// R43 `demoPackage`, final review: a clear of the marker gives how many demo sessions of the old package it ended (an
/// email session stays); a patch that changes nothing gives 0.
#[tokio::test]
async fn a_clear_of_the_marker_counts_the_sessions_it_ends() {
    let auth = TestAuth::start(demo_settings()).await;
    let member = marked_member(&auth).await;
    for _ in 0..2 {
        auth.package_session(&member, "demo", "r", Proof::Demo).await;
    }
    let email = auth.package_session(&member, "demo", "r", Proof::Email).await.session.id;
    let cli = Actor::Cli { uid: 0 };
    assert_eq!(auth.patch_user(&cli, &member.id, &json!({"demoPackage": null})).await.expect("a clear"), 2);
    assert_eq!(reasons(&auth, &member.id).get(&email), Some(&None), "the email session stays");
    assert_eq!(auth.patch_user(&cli, &member.id, &json!({"demoPackage": null})).await.expect("no change"), 0);
}

/// Two threads that start for one user at once make two sessions: two rows, two ids.
#[tokio::test]
async fn parallel_starts_are_separate() {
    let auth = TestAuth::start(demo_settings()).await;
    let user = auth.make_user("guest").await;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let calls: Vec<_> = (0..2)
        .map(|_| {
            let (service, barrier, call) = (auth.auth().clone(), barrier.clone(), StartCall::proved(&user));
            ferrobase_spawn::spawn_blocking(move || {
                barrier.wait();
                call.run(&service)
            })
        })
        .collect();
    let mut answered = BTreeSet::new();
    for call in calls {
        answered.insert(call.await.expect("the call ends").expect("a start").session.id);
    }
    let rows: BTreeSet<String> = package_rows(&auth, &user.id).into_iter().map(|(id, _)| id).collect();
    assert_eq!(answered.len(), 2, "two ids");
    assert_eq!(rows, answered, "two rows");
}

/// A user delete (R44 with its offboard, here from the CLI) ends each live package session of the user with the reason
/// `deleted`, as each other session: the row is ended, and R3 with its refresh token is `invalid_refresh`. A new start
/// of the deleted user, with a proof of its old email, is `not_found`.
#[tokio::test]
async fn a_user_delete_ends_the_package_sessions() {
    let auth = TestAuth::start(start_settings()).await;
    let user = auth.make_user("guest").await;
    let answer = auth.package_session(&user, "demo", "r", Proof::Email).await;
    let refresh = answer.refresh_token.clone().expect("a refresh token");
    assert_eq!(package_rows(&auth, &user.id), [(answer.session.id.clone(), None)], "the session is live");

    let (service, id) = (auth.auth().clone(), user.id.clone());
    ferrobase_spawn::spawn_blocking(move || {
        ferrobase_auth::ops::user_delete_to(&service, &Actor::Cli { uid: 0 }, &id, &ferrobase_auth::ops::DeleteRequest::default())
    })
    .await
    .expect("the delete ends")
    .expect("the delete");

    assert_eq!(package_rows(&auth, &user.id), [(answer.session.id.clone(), Some("deleted".to_string()))], "the row is ended");
    let reply = auth.http().post("/api/auth/refresh", &json!({"refreshToken": refresh})).await;
    assert_eq!((reply.status, code(&reply).as_str()), (401, "invalid_refresh"), "{reply:?}");
    let error = StartCall::proved(&user).on(&auth).await.expect_err("a deleted user");
    assert_eq!((error.code, error.status), ("not_found", 404));
}
