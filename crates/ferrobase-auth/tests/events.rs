//! The audit events of spec 23 that Task 10 writes: each row is written in the transaction of its change, keeps the
//! cut IP and the user agent, and holds no secret; failed sign-ins of a known user have a bound, and an unknown name
//! writes no row. No test waits on real time.
use std::{collections::BTreeSet, path::Path, time::Duration};

use ferrobase_auth::{
    Actor,
    events::{EVENTS, EventFields, Source, record},
    test_support::{Reply, SettingsPatch, TestAuth, TestEvent},
};
use ferrobase_data::WriteError;
use serde_json::{Value, json};

use crate::log_lines::test_log;

const AGENT: &str = "events-test-agent/1.0";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

fn sign_in_body(name: &str, password: &str) -> Value {
    json!({"name": name, "password": password})
}

fn named<'a>(events: &'a [TestEvent], name: &str) -> Vec<&'a TestEvent> {
    events.iter().filter(|event| event.event == name).collect()
}

/// The events of spec 23 that this task writes, each with the cut IP and the user agent of its request or session.
#[tokio::test]
async fn each_event_of_this_task() {
    assert!(!EVENTS.is_empty());
    for name in ["sign_in", "sign_in.failed", "sign_out", "sign_out.all", "session.reuse", "session.expired", "user.renamed"] {
        assert!(EVENTS.contains(&name), "{name} is an event of spec 23");
    }
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let client = auth.http().with_header("User-Agent", AGENT);
    let sign_in = || {
        let client = client.clone();
        let body = sign_in_body(&user.email, &user.password);
        async move {
            let reply = client.post("/api/auth/sign-in", &body).await;
            assert_eq!(reply.status, 200, "{reply:?}");
            reply.json()
        }
    };
    // A sign-in, then a sign-out.
    let first = sign_in().await;
    let access = first["accessToken"].as_str().expect("accessToken");
    let out = client.clone().with_bearer(access).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    // A failed sign-in of a known user.
    let failed = client.post("/api/auth/sign-in", &sign_in_body(&user.email, "a wrong password of this user")).await;
    assert_eq!(code(&failed), "invalid_credentials");
    // Sign-out everywhere.
    let everywhere = sign_in().await;
    let access = everywhere["accessToken"].as_str().expect("accessToken");
    assert_eq!(client.clone().with_bearer(access).post("/api/auth/sign-out-all", &json!({})).await.status, 204);
    // Reuse of a refresh token after the grace time.
    let reused = sign_in().await;
    let token_a = reused["refreshToken"].as_str().expect("refreshToken");
    let rotated = client.post("/api/auth/refresh", &json!({"refreshToken": token_a})).await;
    assert_eq!(rotated.status, 200, "{rotated:?}");
    let token_b = rotated.json()["refreshToken"].as_str().expect("refreshToken").to_string();
    assert_eq!(client.post("/api/auth/refresh", &json!({"refreshToken": token_b})).await.status, 200);
    auth.clock().advance(Duration::from_secs(61));
    let reuse = client.post("/api/auth/refresh", &json!({"refreshToken": token_a})).await;
    assert_eq!(code(&reuse), "invalid_refresh");
    // A session that the trim ends at its idle limit.
    let idle = sign_in().await;
    let idle_session = idle["session"]["id"].as_str().expect("session").to_string();
    auth.clock().advance(30 * DAY);
    // The hourly trim can also run now, on its own task; the session ends one time either way.
    auth.auth().trim().expect("the trim");

    let events = auth.events();
    let sign_ins = named(&events, "sign_in");
    assert_eq!(sign_ins.len(), 4, "{events:?}");
    assert_eq!(sign_ins[0].detail, json!({"method": "password", "mfa": false}));
    assert_eq!(sign_ins[0].session.as_deref(), first["session"]["id"].as_str());
    let failures = named(&events, "sign_in.failed");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].detail["method"], "password");
    assert_eq!(named(&events, "sign_out").len(), 1);
    assert_eq!(named(&events, "sign_out.all").len(), 1);
    let reuses = named(&events, "session.reuse");
    assert_eq!(reuses.len(), 1);
    assert_eq!(reuses[0].session.as_deref(), reused["session"]["id"].as_str());
    let expired: Vec<&TestEvent> =
        named(&events, "session.expired").into_iter().filter(|event| event.session.as_deref() == Some(&idle_session)).collect();
    assert_eq!(expired.len(), 1, "{events:?}");
    assert_eq!(expired[0].detail["reason"], "idle");
    for name in ["sign_in", "sign_in.failed", "sign_out", "sign_out.all", "session.reuse", "session.expired"] {
        let rows = named(&events, name);
        assert!(!rows.is_empty(), "{name}");
        for row in rows {
            assert_eq!(row.user.as_deref(), Some(user.id.as_str()), "{name}");
            assert_eq!(row.ip, "127.0.0.0/24", "{name}: the cut IP");
            assert_eq!(row.user_agent, AGENT, "{name}: the user agent");
            assert!(EVENTS.contains(&row.event.as_str()));
        }
    }
}

/// Spec 23: at most 10 rows of `sign_in.failed` in 15 minutes for one user, also when a restart cleared the throttle;
/// an unknown name writes no row.
#[tokio::test]
async fn failed_sign_in_rows_are_bounded() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let wrong = sign_in_body(&user.email, "a wrong password of this user");
    let failed_rows = |auth: &TestAuth| named(&auth.events(), "sign_in.failed").len();
    for n in 0..12 {
        let reply = auth.http().post("/api/auth/sign-in", &wrong).await;
        let expected = if n < 10 { "invalid_credentials" } else { "rate_limited" };
        assert_eq!(code(&reply), expected, "failure {n}");
    }
    assert_eq!(failed_rows(&auth), 10);
    // A restart forgets the throttle; the rows still have their bound.
    let auth = auth.restart().await;
    for _ in 0..3 {
        assert_eq!(code(&auth.http().post("/api/auth/sign-in", &wrong).await), "invalid_credentials");
    }
    assert_eq!(failed_rows(&auth), 10, "at most 10 rows in the window");
    // The positive control: after the window a failure writes a row again.
    auth.clock().advance(Duration::from_secs(15 * 60));
    assert_eq!(code(&auth.http().post("/api/auth/sign-in", &wrong).await), "invalid_credentials");
    assert_eq!(failed_rows(&auth), 11);
    // An unknown name writes no row.
    let before = auth.events().len();
    let unknown = auth.http().post("/api/auth/sign-in", &sign_in_body("nobody-at-all@example.test", "some password text")).await;
    assert_eq!(code(&unknown), "invalid_credentials");
    let events = auth.events();
    assert_eq!(events.len(), before, "{events:?}");
}

/// Spec 23 and 28 `no_secret_in_logs` for the routes so far: marked passwords, tokens and an unknown name are in no
/// row of `_auth_events`, no log line and no error body.
#[tokio::test]
async fn events_have_no_secret() {
    let lines = test_log("events::events_have_no_secret");
    let password = "MARKpw-right-0d1e2f3a4b5c";
    let wrong = "MARKpw-wrong-9f8e7d6c5b4a";
    let unknown = "markunknown-7a6b5c@example.test";
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth
        .make_user_with(ferrobase_auth::test_support::NewTestUser {
            password: Some(password.to_string()),
            ..ferrobase_auth::test_support::NewTestUser::default()
        })
        .await;
    let client = auth.http().with_header("User-Agent", AGENT);
    let mut bodies: Vec<String> = Vec::new();
    let mut keep = |reply: &Reply| bodies.push(String::from_utf8_lossy(&reply.body).into_owned());
    keep(&client.post("/api/auth/sign-in", &sign_in_body(&user.email, wrong)).await);
    keep(&client.post("/api/auth/sign-in", &sign_in_body(unknown, password)).await);
    let signed = auth.sign_in(&user).await;
    let refreshed = client.post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(refreshed.status, 200);
    let refresh_b = refreshed.json()["refreshToken"].as_str().expect("refreshToken").to_string();
    let access_b = refreshed.json()["accessToken"].as_str().expect("accessToken").to_string();
    let bearer = client.clone().with_bearer(&access_b);
    keep(&bearer.get("/api/auth/me").await);
    keep(&bearer.send("PATCH", "/api/auth/me", Some("application/json"), br#"{"name": "Marked Name"}"#.to_vec()).await);
    keep(&bearer.post("/api/auth/reauth", &json!({"password": wrong})).await);
    keep(&bearer.post("/api/auth/reauth", &json!({"password": password})).await);
    keep(&bearer.get("/api/auth/sessions").await);
    keep(&bearer.get("/api/auth/events").await);
    let other = auth.sign_in(&user).await;
    keep(&bearer.send("DELETE", &format!("/api/auth/sessions/{}", other.session), Some("application/json"), Vec::new()).await);
    keep(&client.post("/api/auth/sign-out", &json!({"refreshToken": refresh_b})).await);
    auth.clock().advance(Duration::from_secs(61));
    keep(&client.post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await);
    let last = auth.sign_in(&user).await;
    keep(&client.clone().with_bearer(&last.access_token).post("/api/auth/sign-out-all", &json!({})).await);

    let secrets = [
        password.to_string(),
        wrong.to_string(),
        unknown.to_string(),
        signed.refresh_token.clone(),
        signed.access_token.clone(),
        refresh_b.clone(),
        access_b.clone(),
        other.refresh_token.clone(),
        last.access_token.clone(),
    ];
    let events = auth.events();
    assert!(events.len() >= 8, "the routes wrote their events: {events:?}");
    let rows: Vec<String> = events.iter().map(|event| format!("{event:?}")).collect();
    let logged = lines.text();
    let all = lines.all_text();
    assert!(logged.contains("an unknown name"), "the failed sign-in of an unknown name is a log line: {logged}");
    assert!(!bodies.is_empty());
    for secret in &secrets {
        assert!(!secret.is_empty());
        for row in &rows {
            assert!(!row.contains(secret.as_str()), "a secret in an event row: {row}");
        }
        assert!(!all.contains(secret.as_str()), "a secret in the log");
        for body in &bodies {
            assert!(!body.contains(secret.as_str()), "a secret in an answer body: {body}");
        }
    }
    // The marks are found where they belong: the positive control of the search.
    assert!(rows.iter().any(|row| row.contains("Marked Name")));
}

async fn fail(auth: &TestAuth, wrong: &Value) {
    assert_eq!(code(&auth.http().post("/api/auth/sign-in", wrong).await), "invalid_credentials");
}

/// Review 10, item 2 (probe F3): the bound of `sign_in.failed` rows counts in the database from the start of the
/// window, and neither a success nor a restart clears it. Past the bound, one row `sign_in.failed_suppressed` holds the
/// count of the failures that got no row of their own, so no failure goes unrecorded.
#[tokio::test]
async fn failures_past_the_bound_are_counted() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let wrong = sign_in_body(&user.email, "a wrong password of this user");
    for _ in 0..9 {
        fail(&auth, &wrong).await;
    }
    // A success clears the throttle of the account, not the bound of the rows.
    let right = auth.http().post("/api/auth/sign-in", &sign_in_body(&user.email, &user.password)).await;
    assert_eq!(right.status, 200, "{right:?}");
    for _ in 0..10 {
        fail(&auth, &wrong).await;
    }
    let auth = auth.restart().await;
    for _ in 0..10 {
        fail(&auth, &wrong).await;
    }
    let events = auth.events();
    assert_eq!(named(&events, "sign_in.failed").len(), 10, "the bound");
    let suppressed = named(&events, "sign_in.failed_suppressed");
    assert_eq!(suppressed.len(), 1, "one row for the window: {events:?}");
    assert_eq!(suppressed[0].user.as_deref(), Some(user.id.as_str()));
    assert_eq!(suppressed[0].detail["count"], 19, "29 failures: 10 rows and 19 counted");
    // The positive control: a new window writes rows again.
    auth.clock().advance(Duration::from_secs(15 * 60));
    fail(&auth, &wrong).await;
    assert_eq!(named(&auth.events(), "sign_in.failed").len(), 11);
}

/// Review 10, item 8: the log line of a failed sign-in for an unknown name holds a keyed hash with its own label, not
/// the hash of the throttle maps.
#[tokio::test]
async fn the_unknown_name_log_line_has_its_own_label() {
    let lines = test_log("events::the_unknown_name_log_line_has_its_own_label");
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let name = "label-check-5e4d@example.test";
    let reply = auth.http().post("/api/auth/sign-in", &sign_in_body(name, "some password text")).await;
    assert_eq!(code(&reply), "invalid_credentials");
    let form = ferrobase_auth::names::email(name).expect("an email");
    let throttle = auth.auth().master().mac_key(ferrobase_auth::secrets::MacLabel::Throttle).mac(&[b"name", form.as_bytes()]);
    let throttle = data_encoding::HEXLOWER.encode(&throttle);
    let logged = lines.text();
    assert!(logged.contains("an unknown name"), "{logged}");
    assert!(!lines.all_text().contains(&throttle), "the log line holds the hash of the throttle maps");
}

const CLI: Actor = Actor::Cli { uid: 0 };

/// The `subject_superuser` values of the rows of `event` about `user`, the oldest first.
fn marks(auth: &TestAuth, event: &str, user: Option<&str>) -> Vec<i64> {
    let (event, user) = (event.to_string(), user.map(str::to_string));
    auth.database()
        .auth_read(move |conn| {
            conn.prepare("SELECT subject_superuser FROM _auth_events WHERE event = ?1 AND user IS ?2 ORDER BY id")?
                .query_map(rusqlite::params![event, user], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()
        })
        .expect("the marks")
}

/// One row of `event` about `user`, written with `record` in its own write.
async fn record_about(auth: &TestAuth, event: &'static str, user: Option<&str>) {
    let (db, user) = (auth.database().clone(), user.map(str::to_string));
    ferrobase_spawn::spawn_blocking(move || {
        db.system_write(Vec::new(), move |tx| {
            let fields = EventFields {
                at: 1,
                user: user.as_deref(),
                actor: None,
                session: None,
                api_token: None,
                source: &Source::default(),
                detail: json!({}),
            };
            record(tx, event, fields).map_err(|error| WriteError::Storage(error.message))
        })
    })
    .await
    .expect("the write ends")
    .expect("the write");
}

/// The plan of the read by managers, Task 1: a row about a superuser has `subject_superuser` 1; a row about a member,
/// and a row with no subject, have 0.
#[tokio::test]
async fn a_row_about_a_superuser_is_marked() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let member = auth.make_user("member").await;
    record_about(&auth, "user.renamed", Some(&root.id)).await;
    record_about(&auth, "user.renamed", Some(&member.id)).await;
    record_about(&auth, "mfa.required_changed", None).await;
    assert_eq!(marks(&auth, "user.renamed", Some(&root.id)), [1], "about a superuser");
    assert_eq!(marks(&auth, "user.renamed", Some(&member.id)), [0], "about a member");
    assert_eq!(marks(&auth, "mfa.required_changed", None), [0], "no subject");
}

/// The delete of a superuser sets `superuser` false before its `user.deleted` row is written; the row has 1 all the
/// same (the change row `superuser_removed` of the same transaction).
#[tokio::test]
async fn the_rows_of_a_superuser_delete_are_marked() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let _root = auth.make_superuser().await;
    let gone = auth.make_superuser().await;
    let (service, id) = (auth.auth().clone(), gone.id.clone());
    ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_delete(&service, &CLI, &id))
        .await
        .expect("the delete ends")
        .expect("the delete");
    assert_eq!(marks(&auth, "user.deleted", Some(&gone.id)), [1]);
}

/// A demotion writes `user.superuser_changed` after the update of `users`: the row has 1. After the change worker has
/// drained `_auth_changes`, a row about the demoted user has 0.
#[tokio::test]
async fn a_demotion_marks_its_own_transaction() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let _root = auth.make_superuser().await;
    let demoted = auth.make_superuser().await;
    let (service, id) = (auth.auth().clone(), demoted.id.clone());
    ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_set_superuser(&service, &CLI, &id, false))
        .await
        .expect("the demotion ends")
        .expect("the demotion");
    assert_eq!(marks(&auth, "user.superuser_changed", Some(&demoted.id)), [1], "the row of the demotion");
    auth.user_changes_settled().await;
    let left: i64 =
        auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM _auth_changes", [], |row| row.get(0))).expect("a count");
    assert_eq!(left, 0, "the change worker drained _auth_changes");
    record_about(&auth, "user.renamed", Some(&demoted.id)).await;
    assert_eq!(marks(&auth, "user.renamed", Some(&demoted.id)), [0], "a row after the demotion and the drain");
}

/// Only a change row of the kind `superuser_removed` marks a row: a role change of a member leaves a change row of the
/// kind `role` that is not drained yet (it is in the same transaction), and the event about the member has 0.
#[tokio::test]
async fn a_role_change_row_does_not_mark() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.roles", "member,guest")).await;
    let member = auth.make_user("member").await;
    let (db, id) = (auth.database().clone(), member.id.clone());
    let pending: i64 = ferrobase_spawn::spawn_blocking(move || {
        db.system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET role = 'guest' WHERE id = ?1", [&id])?;
            let pending: i64 =
                tx.query_row("SELECT count(*) FROM _auth_changes WHERE user = ?1 AND kind = 'role'", [&id], |row| row.get(0))?;
            let fields = EventFields {
                at: 1,
                user: Some(&id),
                actor: Some(&CLI),
                session: None,
                api_token: None,
                source: &Source::default(),
                detail: json!({"old": "member", "new": "guest"}),
            };
            record(tx, "user.role_changed", fields).map_err(|error| WriteError::Storage(error.message))?;
            Ok(pending)
        })
    })
    .await
    .expect("the write ends")
    .expect("the write")
    .1;
    assert_eq!(pending, 1, "the change row of the role is there, not drained");
    assert_eq!(marks(&auth, "user.role_changed", Some(&member.id)), [0]);
}

/// The quoted names of the union `AuthEventName` of the client (`client/src/auth/events.ts`): the text from
/// `export type AuthEventName =` to the first blank line. Empty when the file has no such union.
fn client_event_names() -> BTreeSet<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../client/src/auth/events.ts");
    let source = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let Some((_, after)) = source.split_once("export type AuthEventName =") else { return BTreeSet::new() };
    let union = after.split("\n\n").next().unwrap_or_default();
    union.split('\'').skip(1).step_by(2).map(str::to_string).collect()
}

/// The client's `AuthEventName` names each event of [`EVENTS`] and no other: a new kind changes both.
#[test]
fn the_client_union_of_event_names_equals_events() {
    let events: BTreeSet<String> = EVENTS.iter().map(|name| (*name).to_string()).collect();
    assert_eq!(events.len(), EVENTS.len(), "EVENTS has no name two times");
    assert_eq!(client_event_names(), events, "AuthEventName of client/src/auth/events.ts and EVENTS");
}
