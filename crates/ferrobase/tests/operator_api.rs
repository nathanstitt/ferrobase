//! The operator routes of the v1 API (plan G16 PR 2, Task 6): the checks of rulings 3 and 22, `GET operator/me`, the
//! step-up grant routes, the test change route and the log line. The router is the v1 router of the scene, with
//! `oneshot`. The clock is a `TestClock`: no test waits on real time.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. `HANG_GUARD` is a failure path only.
use ferrobase_auth::package_sessions::Proof;
use std::collections::BTreeSet;
use std::task::Poll;
use std::time::Duration;

use axum::body::Body;
use bytes::Bytes;
use ferrobase_auth::operator::GroupSet;
use ferrobase_auth::test_support::{SettingsPatch, Signed};
use ferrobase_data::Clock as _;
use serde_json::{Value, json};

use crate::common::operator_scene::{OPERATOR_TARGET, OperatorScene, code, patch, refusal};
use crate::remote_support::{RemoteApp, request};

const MINUTE: Duration = Duration::from_secs(60);

/// Each operator route of this task (ruling 2), with a path that the route takes.
const ROUTES: [(&str, &str); 18] = [
    ("GET", "operator/settings"),
    ("PUT", "operator/settings/backup.keep"),
    ("DELETE", "operator/settings/backup.keep"),
    ("GET", "operator/packages"),
    ("GET", "operator/packages/ops"),
    ("GET", "operator/packages/notes/grants"),
    ("GET", "operator/backups"),
    ("GET", "operator/mfa"),
    ("PUT", "operator/mfa"),
    ("GET", "operator/me"),
    ("POST", "operator/grants"),
    ("GET", "operator/grants"),
    ("DELETE", "operator/grants/abcdefabcdef"),
    ("POST", "operator/_test/change"),
    ("GET", "operator/runs"),
    ("GET", "operator/runs/01J0000000000000000000000"),
    ("POST", "operator/_test/runs"),
    ("POST", "operator/_test/runs/01J0000000000000000000000"),
];

/// The routes of [`ROUTES`] that need a group: the grant create and the test change.
const GROUP_ROUTES: [(&str, &str); 2] = [("POST", "operator/grants"), ("POST", "operator/_test/change")];

/// The fixed names of the routes of the log line (ruling 2).
const ROUTE_NAMES: [&str; 19] = [
    "settings.read",
    "settings.set",
    "settings.remove",
    "me",
    "grants.create",
    "grants.list",
    "grants.revoke",
    "runs.list",
    "runs.get",
    "packages.list",
    "packages.ops",
    "packages.grants",
    "backups.list",
    "mfa.read",
    "mfa.set",
    "test.change",
    "test.runs",
    "unknown",
    "method",
];

/// The id of an API token text `<prefix>_<id>_<secret>`.
fn token_id(token: &str) -> &str {
    token.split('_').nth(2).expect("a token of three parts")
}

/// A new grant of the session `signed`: its text and its id.
async fn new_grant(scene: &OperatorScene, signed: &Signed, body: &Value) -> (String, String) {
    let answer = scene.send("POST", "operator/grants", Some(&signed.access_token), &[], Some(body)).await;
    assert_eq!(answer.0, 201, "{}", answer.2);
    (answer.2["grant"].as_str().expect("a grant").to_string(), answer.2["id"].as_str().expect("an id").to_string())
}

/// The test change `body` by `bearer`, with one grant header for each of `grants`.
async fn test_change(scene: &OperatorScene, bearer: &str, grants: &[&str], body: &Value) -> (u16, Value) {
    let headers: Vec<(&str, &str)> = grants.iter().map(|grant| ("x-ferrobase-step-up", *grant)).collect();
    let answer = scene.send("POST", "operator/_test/change", Some(bearer), &headers, Some(body)).await;
    (answer.0, answer.2)
}

/// The reason of a refusal body.
fn reason(body: &Value) -> Option<&str> {
    body.pointer("/error/reason").and_then(Value::as_str)
}

fn names(value: &Value) -> BTreeSet<String> {
    value.as_array().expect("a list").iter().map(|name| name.as_str().expect("a name").to_string()).collect()
}

#[tokio::test]
async fn me_gives_the_user_the_groups_and_the_proof() {
    let scene = OperatorScene::start().await;
    let proved_at = scene.auth.clock().now_ms();
    let (root, signed) = scene.superuser().await;
    let (status, headers, body) = scene.send("GET", "operator/me", Some(&signed.access_token), &[], None).await;
    assert_eq!(status, 200, "{body}");
    assert!(headers.contains_key("x-request-id"));
    assert_eq!(body["user"], json!({"id": root.id, "role": body["user"]["role"], "superuser": true}));
    assert_eq!(names(&body["groups"]), GroupSet::all().names().into_iter().collect::<BTreeSet<_>>());
    assert_eq!(body["stepUp"]["validUntil"], json!(proved_at + 10 * 60 * 1000));
    assert_eq!(body["grant"], Value::Null);

    let (member, signed) = scene.user("member").await;
    scene.auth.clock().advance(11 * MINUTE);
    let (status, headers, body) = scene.send("GET", "operator/me", Some(&signed.access_token), &[], None).await;
    assert_eq!(status, 200, "{body}");
    assert!(headers.contains_key("x-request-id"));
    assert_eq!(body["user"], json!({"id": member.id, "role": "member", "superuser": false}));
    assert_eq!(names(&body["groups"]), BTreeSet::from(["backups".to_string()]));
    assert_eq!(body["stepUp"]["validUntil"], Value::Null);
}

/// A body of 2 MiB that sends one frame and then never ends: an answer to it comes with no read of it (a read would
/// be 413 or a hang).
fn endless_body() -> Body {
    let mut sent = false;
    Body::from_stream(futures_util::stream::poll_fn(move |_| {
        if sent {
            return Poll::Pending;
        }
        sent = true;
        Poll::Ready(Some(Ok::<_, std::io::Error>(Bytes::from_static(b"{\"group\": "))))
    }))
}

#[tokio::test]
async fn each_route_refuses_before_the_body() {
    let scene = OperatorScene::start().await;
    // In the scene, the role `owner` holds no group.
    let (owner, signed) = scene.user("owner").await;
    let (root, _) = scene.superuser().await;
    let read_only = scene.auth.api_token(&root, &["read"]).await;
    let demoted = scene.auth.make_superuser().await;
    let demoted_token = scene.auth.api_token(&demoted, &["read", "admin"]).await;
    scene.set_superuser(&demoted, false).await;
    let headers = [("content-type", "application/json"), ("content-length", "2097152")];
    for (method, path) in GROUP_ROUTES {
        let answer = scene.send(method, path, Some(&signed.access_token), &[], Some(&json!({"group": "backups"}))).await;
        assert_eq!(refusal(&answer), (403, "forbidden"), "{method} {path}");
        let answer = scene.send_body(method, path, Some(&signed.access_token), &headers, endless_body()).await;
        assert_eq!(refusal(&answer), (403, "forbidden"), "{method} {path} with a body that never ends");
        // The scope and superuser checks of a token run before the body, so before the step-up check of a change.
        let answer = scene.send_body(method, path, Some(&read_only), &headers, endless_body()).await;
        assert_eq!(refusal(&answer), (403, "insufficient_scope"), "{method} {path}: a token with no admin");
        let answer = scene.send_body(method, path, Some(&demoted_token), &headers, endless_body()).await;
        assert_eq!(refusal(&answer), (403, "forbidden"), "{method} {path}: a token of a user who is not a superuser now");
        assert_eq!(answer.2["error"]["message"], "the scope admin works only while the user is a superuser", "{method} {path}");
    }
    // Ruling 12: each `forbidden` of `POST grants` before its body is one bounded event with no group. The test change
    // writes none (ruling 22), a scope refusal writes none, and no grant is read.
    let events = scene.auth.events();
    let operator: Vec<_> = events.iter().filter(|event| event.event.starts_with("operator.")).collect();
    assert!(operator.iter().all(|event| event.event == "operator.grant.created"), "{operator:?}");
    let users: Vec<_> = operator.iter().map(|event| event.user.clone().unwrap_or_default()).collect();
    let mut expected = vec![owner.id.clone(), owner.id.clone(), demoted.id.clone()];
    let mut found = users.clone();
    expected.sort();
    found.sort();
    assert_eq!(found, expected, "{operator:?}");
    for event in &operator {
        assert_eq!((event.detail["outcome"].as_str(), &event.detail["group"]), (Some("forbidden"), &Value::Null), "{event:?}");
    }
}

#[tokio::test]
async fn a_flood_of_refused_grant_creates_is_bounded() {
    let scene = OperatorScene::start_with(patch().set("auth.throttle.accountFailures", "2")).await;
    let (owner, signed) = scene.user("owner").await;
    for _ in 0..5 {
        let answer = scene.send("POST", "operator/grants", Some(&signed.access_token), &[], Some(&json!({"group": "backups"}))).await;
        assert_eq!(refusal(&answer), (403, "forbidden"));
    }
    let rows: Vec<_> = scene.auth.events().into_iter().filter(|event| event.event == "operator.grant.created").collect();
    assert_eq!(rows.len(), 2, "the bound of the user: {rows:?}");
    assert!(rows.iter().all(|row| row.user.as_deref() == Some(owner.id.as_str())), "{rows:?}");
    let newest = rows.iter().max_by_key(|row| row.id).expect("a row");
    assert_eq!(newest.detail["count"], json!(3), "the newest row counts the rest: {newest:?}");
}

#[tokio::test]
async fn a_token_needs_admin_and_read_and_a_superuser() {
    let scene = OperatorScene::start().await;
    let (root, _) = scene.superuser().await;
    let read = scene.auth.api_token(&root, &["read"]).await;
    let answer = scene.send("GET", "operator/me", Some(&read), &[], None).await;
    assert_eq!(refusal(&answer), (403, "insufficient_scope"));
    assert_eq!(answer.2["error"]["message"], "the token has no scope admin");
    let admin = scene.auth.api_token(&root, &["admin"]).await;
    let answer = scene.send("GET", "operator/me", Some(&admin), &[], None).await;
    assert_eq!(refusal(&answer), (403, "insufficient_scope"));
    assert_eq!(answer.2["error"]["message"], "the token has no scope read");
    let both = scene.auth.api_token(&root, &["read", "admin"]).await;
    let answer = scene.send("GET", "operator/me", Some(&both), &[], None).await;
    assert_eq!(answer.0, 200, "{}", answer.2);
    assert_eq!(answer.2["stepUp"]["validUntil"], Value::Null, "a token has no proof");

    scene.auth.make_superuser().await;
    scene.set_superuser(&root, false).await;
    let answer = scene.send("GET", "operator/me", Some(&both), &[], None).await;
    assert_eq!(refusal(&answer), (403, "forbidden"));
    assert!(answer.2["error"]["message"].as_str().is_some_and(|message| message.contains("only while the user is a superuser")));
}

#[tokio::test]
async fn each_read_route_needs_admin_read_and_a_superuser() {
    let scene = OperatorScene::start().await;
    let (root, _) = scene.superuser().await;
    let read = scene.auth.api_token(&root, &["read"]).await;
    let admin = scene.auth.api_token(&root, &["admin"]).await;
    let both = scene.auth.api_token(&root, &["read", "admin"]).await;
    let reads = || ROUTES.iter().filter(|(method, _)| *method == "GET").map(|(_, path)| *path);
    for path in reads() {
        for token in [&read, &admin] {
            let answer = scene.send("GET", path, Some(token), &[], None).await;
            assert_eq!(refusal(&answer), (403, "insufficient_scope"), "{path}: {}", answer.2);
        }
    }
    scene.auth.make_superuser().await;
    scene.set_superuser(&root, false).await;
    for path in reads() {
        let answer = scene.send("GET", path, Some(&both), &[], None).await;
        assert_eq!(refusal(&answer), (403, "forbidden"), "{path}: {}", answer.2);
    }
}

#[tokio::test]
async fn an_impersonation_session_is_not_allowed_on_each_route() {
    let scene = OperatorScene::start().await;
    let root = scene.auth.make_superuser().await;
    let member = scene.auth.make_user("member").await;
    let signed = scene.auth.impersonation_session(&member, &root).await;
    for (method, path) in ROUTES {
        let answer = scene.send(method, path, Some(&signed.access_token), &[], Some(&json!({"group": "backups"}))).await;
        assert_eq!(refusal(&answer), (403, "not_allowed"), "{method} {path}");
    }
}

/// A package session proves only an email or a demo marker, so the groups of its role give it nothing here.
#[tokio::test]
async fn a_package_session_is_not_allowed_on_each_route() {
    let scene = OperatorScene::start().await;
    let member = scene.auth.make_user("member").await;
    let signed = scene.auth.package_session(&member, "notes", "a test", Proof::Email).await;
    for (method, path) in ROUTES {
        let answer = scene.send(method, path, Some(&signed.access_token), &[], Some(&json!({"group": "backups"}))).await;
        assert_eq!(refusal(&answer), (403, "not_allowed"), "{method} {path}");
    }
}

#[tokio::test]
async fn a_grant_is_made_listed_and_revoked_over_http() {
    let scene = OperatorScene::start().await;
    let (root, signed) = scene.superuser().await;
    let answer = scene.send("POST", "operator/grants", Some(&signed.access_token), &[], Some(&json!({"group": "backups"}))).await;
    assert_eq!(answer.0, 201, "{}", answer.2);
    let keys: BTreeSet<&str> = answer.2.as_object().expect("an object").keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["grant", "id", "expiresAt"]));
    let id = answer.2["id"].as_str().expect("an id").to_string();

    let (status, _, list) = scene.send("GET", "operator/grants", Some(&signed.access_token), &[], None).await;
    assert_eq!(status, 200, "{list}");
    let rows = list.as_array().expect("a list");
    assert_eq!(rows.len(), 1, "{list}");
    assert_eq!((rows[0]["id"].as_str(), rows[0]["group"].as_str(), &rows[0]["fn"]), (Some(id.as_str()), Some("backups"), &Value::Null));
    assert!(rows[0].get("grant").is_none(), "the list holds no grant text: {list}");

    let (status, _, _) = scene.send("DELETE", &format!("operator/grants/{id}"), Some(&signed.access_token), &[], None).await;
    assert_eq!(status, 204);
    let answer = scene.send("DELETE", &format!("operator/grants/{id}"), Some(&signed.access_token), &[], None).await;
    assert_eq!(refusal(&answer), (404, "not_found"));

    let token = scene.auth.api_token(&root, &["read", "admin"]).await;
    let answer = scene.send("POST", "operator/grants", Some(&token), &[], Some(&json!({"group": "backups"}))).await;
    assert_eq!(refusal(&answer), (403, "not_allowed"));
    let answer = scene.send("POST", "operator/grants", Some(&signed.access_token), &[], Some(&json!({"group": "backups", "x": 1}))).await;
    assert_eq!(refusal(&answer), (400, "invalid_request"));

    let (_, member) = scene.user("member").await;
    let answer = scene.send("POST", "operator/grants", Some(&member.access_token), &[], Some(&json!({"group": "restore"}))).await;
    assert_eq!(refusal(&answer), (403, "forbidden"));
    let answer = scene.send("POST", "operator/grants", Some(&member.access_token), &[], Some(&json!({"group": "backups"}))).await;
    assert_eq!(answer.0, 201, "the twin: the member holds backups: {}", answer.2);
}

#[tokio::test]
async fn the_test_change_runs_the_step_up_check() {
    let scene = OperatorScene::start().await;
    let (root, signed) = scene.superuser().await;
    let backups = json!({"group": "backups"});
    assert_eq!(test_change(&scene, &signed.access_token, &[], &backups).await, (200, json!({"proof": "session"})));

    let token = scene.auth.api_token(&root, &["read", "admin"]).await;
    let (grant, _) = new_grant(&scene, &signed, &json!({"group": "backups"})).await;
    assert_eq!(test_change(&scene, &token, &[&grant], &backups).await, (200, json!({"proof": "grant"})));
    let (status, body) = test_change(&scene, &token, &[&grant, &grant], &backups).await;
    assert_eq!((status, code(&body)), (400, "invalid_request"), "two grant headers");
    let (restore, _) = new_grant(&scene, &signed, &json!({"group": "restore"})).await;
    let (status, body) = test_change(&scene, &token, &[&restore], &backups).await;
    assert_eq!((status, code(&body), reason(&body)), (403, "reauth_required", Some("grant_other_scope")));
    let (status, body) = test_change(&scene, &token, &[], &backups).await;
    assert_eq!((status, code(&body), reason(&body)), (403, "reauth_required", Some("grant_missing")));
    let session_only = json!({"group": "backups", "sessionOnly": true});
    let (status, body) = test_change(&scene, &token, &[&grant], &session_only).await;
    assert_eq!((status, code(&body), reason(&body)), (403, "reauth_required", Some("session_only")));

    scene.auth.clock().advance(11 * MINUTE);
    let (status, body) = test_change(&scene, &signed.access_token, &[], &backups).await;
    assert_eq!((status, code(&body), reason(&body)), (403, "reauth_required", None), "a stale session proof");

    let off = OperatorScene::start_with(patch().set("api.tokenStepUp", "off")).await;
    let (root, signed) = off.superuser().await;
    let token = off.auth.api_token(&root, &["read", "admin"]).await;
    assert_eq!(test_change(&off, &token, &[], &backups).await, (200, json!({"proof": "notRequired"})));
    // `off` changes nothing else: a bad grant is refused, a session still needs its proof, and a demoted user's token
    // is refused.
    let (status, body) = test_change(&off, &token, &["fb_grant_x"], &backups).await;
    assert_eq!((status, code(&body), reason(&body)), (403, "reauth_required", Some("grant_unknown")));
    let demoted = off.auth.make_superuser().await;
    let demoted_token = off.auth.api_token(&demoted, &["read", "admin"]).await;
    off.set_superuser(&demoted, false).await;
    let (status, body) = test_change(&off, &demoted_token, &[], &backups).await;
    assert_eq!((status, code(&body)), (403, "forbidden"), "{body}");
    off.auth.clock().advance(11 * MINUTE);
    let (status, body) = test_change(&off, &signed.access_token, &[], &backups).await;
    assert_eq!((status, code(&body), reason(&body)), (403, "reauth_required", None), "a stale session proof with off");
}

/// The group of `PUT mfa` comes from the route, so the gate refuses before it reads the body.
#[tokio::test]
async fn the_gate_refuses_before_the_body_for_a_path_group() {
    let scene = OperatorScene::start().await;
    let (member, signed) = scene.user("member").await;
    let headers = [("content-type", "application/json"), ("content-length", "2097152")];
    let answer = scene.send_body("PUT", "operator/mfa", Some(&signed.access_token), &headers, endless_body()).await;
    assert_eq!(refusal(&answer), (403, "forbidden"), "{}", answer.2);
    let rows: Vec<_> = scene.auth.events().into_iter().filter(|event| event.event.starts_with("operator.")).collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].event.as_str(), rows[0].user.as_deref()), ("operator.mfa.set", Some(member.id.as_str())));
    assert_eq!((&rows[0].detail["group"], &rows[0].detail["outcome"]), (&json!("mfa"), &json!("forbidden")), "{rows:?}");
}

/// The body names the group of the test change. Its refusal after the body writes no event: it has no kind.
#[tokio::test]
async fn a_post_body_forbidden_of_the_test_change_writes_no_event() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.user("member").await;
    let before = scene.auth.events().len();
    let (status, body) = test_change(&scene, &signed.access_token, &[], &json!({"group": "restore"})).await;
    assert_eq!((status, code(&body)), (403, "forbidden"), "{body}");
    assert_eq!(scene.auth.events().len(), before, "{:?}", scene.auth.events());
}

#[tokio::test]
async fn the_grant_list_needs_no_step_up_and_shows_only_own_grants() {
    let scene = OperatorScene::start().await;
    let (member_user, member) = scene.user("member").await;
    // A grant ends with the proof that made it. So the old session goes stale while a newer session's grant lives.
    scene.auth.clock().advance(6 * MINUTE);
    let fresh = scene.auth.sign_in(&member_user).await;
    let (_, root) = scene.superuser().await;
    let (_, root_id) = new_grant(&scene, &root, &json!({"group": "backups"})).await;
    let (_, member_id) = new_grant(&scene, &fresh, &json!({"group": "backups"})).await;
    let ids = |list: &Value| -> BTreeSet<String> {
        list.as_array().expect("a list").iter().map(|row| row["id"].as_str().expect("an id").to_string()).collect()
    };
    scene.auth.clock().advance(5 * MINUTE);
    let (status, _, me) = scene.send("GET", "operator/me", Some(&member.access_token), &[], None).await;
    assert_eq!((status, &me["stepUp"]["validUntil"]), (200, &Value::Null), "the old session is stale: {me}");
    let (status, _, list) = scene.send("GET", "operator/grants", Some(&member.access_token), &[], None).await;
    assert_eq!(status, 200, "a stale proof still lists: {list}");
    assert_eq!(ids(&list), BTreeSet::from([member_id.clone()]), "only the grants of the member");
    let answer = scene.send("DELETE", &format!("operator/grants/{root_id}"), Some(&member.access_token), &[], None).await;
    assert_eq!(refusal(&answer), (404, "not_found"), "the grant of another user");
    let (status, _, list) = scene.send("GET", "operator/grants", Some(&root.access_token), &[], None).await;
    assert_eq!((status, ids(&list)), (200, BTreeSet::from([root_id])), "the grant of the superuser stays");
}

#[tokio::test]
async fn a_demoted_token_user_is_forbidden_before_the_grant_is_read() {
    let scene = OperatorScene::start().await;
    let (root, signed) = scene.superuser().await;
    let token = scene.auth.api_token(&root, &["read", "admin"]).await;
    let (grant, _) = new_grant(&scene, &signed, &json!({"group": "backups", "singleUse": true})).await;
    scene.auth.make_superuser().await;
    scene.set_superuser(&root, false).await;
    let backups = json!({"group": "backups"});
    let (status, body) = test_change(&scene, &token, &[&grant], &backups).await;
    assert_eq!((status, code(&body)), (403, "forbidden"), "{body}");
    let used: Vec<_> = scene.auth.events().into_iter().filter(|event| event.event == "operator.grant.used").collect();
    assert!(used.is_empty(), "the grant was not read: {used:?}");
    scene.set_superuser(&root, true).await;
    assert_eq!(test_change(&scene, &token, &[&grant], &backups).await, (200, json!({"proof": "grant"})), "the grant was not used");
}

#[tokio::test]
async fn me_shows_the_scope_of_a_grant_header() {
    let scene = OperatorScene::start().await;
    let (root, signed) = scene.superuser().await;
    let token = scene.auth.api_token(&root, &["read", "admin"]).await;
    let (grant, id) = new_grant(&scene, &signed, &json!({"group": "backups", "singleUse": true})).await;
    let (status, _, body) = scene.send("GET", "operator/me", Some(&token), &[("x-ferrobase-step-up", &grant)], None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["grant"]["id"], json!(id));
    assert_eq!(body["grant"]["group"], "backups");
    assert_eq!(body["grant"]["fn"], Value::Null);
    assert!(body["grant"]["expiresAt"].is_i64(), "{body}");
    assert_eq!(test_change(&scene, &token, &[&grant], &json!({"group": "backups"})).await, (200, json!({"proof": "grant"})));
    let answer = scene.send("GET", "operator/me", Some(&token), &[("x-ferrobase-step-up", &grant)], None).await;
    assert_eq!((refusal(&answer), reason(&answer.2)), ((403, "reauth_required"), Some("grant_used")));
}

#[tokio::test]
async fn the_log_line_names_no_secret() {
    let scene = OperatorScene::start().await;
    let (root, signed) = scene.superuser().await;
    let token = scene.auth.api_token(&root, &["read", "admin"]).await;
    let body = json!({"group": "backups", "singleUse": true});
    let (grant, id) = new_grant(&scene, &signed, &body).await;
    scene.send("GET", "operator/me", Some(&token), &[("x-ferrobase-step-up", &grant)], None).await;
    test_change(&scene, &token, &[&grant], &json!({"group": "backups"})).await;
    test_change(&scene, &token, &[&grant], &json!({"group": "backups"})).await;
    scene.send("GET", "operator/grants", Some(&signed.access_token), &[], None).await;
    scene.send("DELETE", &format!("operator/grants/{id}"), Some(&signed.access_token), &[], None).await;
    scene.send("PUT", "operator/me", Some(&token), &[], None).await;

    let lines = scene.lines();
    let routes: BTreeSet<&str> = lines.iter().filter_map(|line| line.field("route")).collect();
    assert_eq!(routes, BTreeSet::from(["grants.create", "me", "test.change", "grants.list", "grants.revoke", "method"]));
    let credentials = BTreeSet::from([format!("token:{}", token_id(&token)), format!("session:{}", signed.session)]);
    let secret = &grant[grant.len() - 43..];
    for line in &lines {
        assert_eq!(line.field("event"), Some("operator_api"), "{line:?}");
        assert!(ROUTE_NAMES.contains(&line.field("route").unwrap_or("")), "{line:?}");
        assert!(credentials.contains(line.field("credential").unwrap_or("")), "{line:?}");
        assert_eq!(line.field("user"), Some(root.id.as_str()), "{line:?}");
        for field in ["request_id", "group", "status", "code", "ms"] {
            assert!(line.field(field).is_some(), "no {field} in {line:?}");
        }
    }
    let group_of = |route: &str| lines.iter().find(|line| line.field("route") == Some(route)).and_then(|line| line.field("group"));
    assert_eq!(group_of("grants.create"), Some("backups"));
    assert_eq!(group_of("test.change"), Some("backups"));
    assert_eq!(group_of("me"), Some(""));
    let used =
        lines.iter().filter(|line| line.field("route") == Some("test.change")).filter_map(|line| line.field("code")).collect::<Vec<_>>();
    assert_eq!(used, ["", "reauth_required"], "the second use of a single-use grant");
    // No line of the whole log holds a grant, a bearer or a body.
    for line in scene.all_lines() {
        let text = format!("{line:?}");
        for held in [grant.as_str(), secret, token.as_str(), signed.access_token.as_str(), "singleUse"] {
            assert!(!text.contains(held), "{held:?} in {text}");
        }
    }
}

#[tokio::test]
async fn an_unknown_operator_path_is_logged_by_the_operator_api() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.superuser().await;
    let answer = scene.send("GET", "operator/nope", Some(&signed.access_token), &[], None).await;
    assert_eq!(refusal(&answer), (404, "not_found"));
    let lines = scene.lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!((lines[0].field("route"), lines[0].field("status")), (Some("unknown"), Some("404")));
    // The bare path and the path with a slash are operator paths too.
    for path in ["operator", "operator/"] {
        let answer = scene.send("POST", path, Some(&signed.access_token), &[], None).await;
        assert_eq!(refusal(&answer), (404, "not_found"), "{path}");
    }
    let lines = scene.lines();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines.iter().all(|line| line.field("route") == Some("unknown")), "{lines:?}");

    let answer = scene.send("GET", "records/users/x", Some(&signed.access_token), &[], None).await;
    assert_eq!(answer.0, 503, "no backend: {}", answer.2);
    assert_eq!(scene.lines().len(), 3, "a data path is not an operator path");
    let data = scene.all_lines().into_iter().filter(|line| line.target == "ferrobase::data_api").count();
    assert_eq!(data, 1, "the data path has its own line");
    assert!(scene.all_lines().iter().all(|line| line.target != OPERATOR_TARGET || line.field("route") == Some("unknown")));

    let none = OperatorScene::start_without_operator().await;
    let (_, signed) = none.superuser().await;
    let answer = none.send("GET", "operator/me", Some(&signed.access_token), &[], None).await;
    assert_eq!(refusal(&answer), (404, "not_found"), "a server with no operator service");
}

#[tokio::test]
async fn a_patch_with_no_permissions_gives_a_member_no_group() {
    let scene = OperatorScene::start_with(SettingsPatch::default().set("auth.roles", "owner,member")).await;
    let (_, signed) = scene.user("member").await;
    let (status, _, body) = scene.send("GET", "operator/me", Some(&signed.access_token), &[], None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["groups"], json!([]));
    let answer = scene.send("POST", "operator/grants", Some(&signed.access_token), &[], Some(&json!({"group": "backups"}))).await;
    assert_eq!(refusal(&answer), (403, "forbidden"));
}

/// The wiring of `serve`: the instance gives the operator routes its own auth service.
#[test]
fn me_answers_through_the_wiring_of_serve() {
    let app = RemoteApp::start();
    let session = app.sign_in("opwire");
    let (status, body) = request(app.url(), "GET", "/api/ferrobase/v1/operator/me", Some(&session.access), None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["user"]["id"], json!(RemoteApp::user_id("opwire")), "{body}");
    let (status, body) = request(app.url(), "GET", "/api/ferrobase/v1/operator/me", None, None);
    assert_eq!(status, 401, "the twin: no bearer: {body}");
}

/// A fault of the storage: the body has a fixed message and the request id. The text of the database is in the log only.
#[tokio::test]
async fn a_storage_fault_shows_no_database_text() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.superuser().await;
    let drop_table = |tx: &rusqlite::Transaction<'_>| {
        tx.execute("DROP TABLE _operator_grants", [])?;
        Ok(())
    };
    scene.auth.database().system_write(Vec::new(), drop_table).expect("the table is gone");
    let (status, headers, body) = scene.send("GET", "operator/grants", Some(&signed.access_token), &[], None).await;
    assert_eq!((status, code(&body)), (500, "storage"), "{body}");
    assert_eq!(body["error"]["message"], "the server could not read the data", "{body}");
    let request_id = headers.get("x-request-id").and_then(|value| value.to_str().ok()).expect("a request id");
    assert_eq!(body["error"]["requestId"], request_id, "{body}");
    let lines = scene.lines();
    let fault = lines.iter().find(|line| line.field("event") == Some("operator_api_error")).expect("an error line");
    assert!(fault.field("error").is_some_and(|text| text.contains("_operator_grants")), "{fault:?}");
}

/// A refusal of the read-only mode is no fault of the server: it writes no error line.
#[tokio::test]
async fn a_read_only_refusal_is_not_logged_as_an_error() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.superuser().await;
    scene.auth.database().enter_read_only().await.expect("read-only");
    let answer = scene.send("POST", "operator/grants", Some(&signed.access_token), &[], Some(&json!({"group": "backups"}))).await;
    assert_eq!(refusal(&answer), (503, "read_only"), "{}", answer.2);
    let errors: Vec<_> = scene.lines().into_iter().filter(|line| line.level == tracing::Level::ERROR).collect();
    assert!(errors.is_empty(), "{errors:?}");
}
