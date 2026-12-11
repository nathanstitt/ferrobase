//! The audit events of spec 23 that Task 10 writes: each row is written in the transaction of its change, keeps the
//! cut IP and the user agent, and holds no secret; failed sign-ins of a known user have a bound, and an unknown name
//! writes no row. No test waits on real time.
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use ferrobase_auth::{
    events::EVENTS,
    test_support::{Reply, SettingsPatch, TestAuth, TestEvent},
};
use serde_json::{Value, json};

const AGENT: &str = "events-test-agent/1.0";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The log lines of this test binary: one subscriber for the whole process, so that the lines of the blocking
/// threads of the server are in it too.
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

fn log_lines() -> &'static Lines {
    static LINES: OnceLock<Lines> = OnceLock::new();
    LINES.get_or_init(|| {
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber =
            tracing_subscriber::fmt().with_writer(move || writer.clone()).with_ansi(false).with_max_level(tracing::Level::DEBUG).finish();
        tracing::subscriber::set_global_default(subscriber).expect("one subscriber for the process");
        lines
    })
}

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
    auth.clock().advance(Duration::from_secs(31));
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
    let lines = log_lines();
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
    auth.clock().advance(Duration::from_secs(31));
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
    let logged = String::from_utf8(lines.0.lock().expect("lock").clone()).expect("text");
    assert!(logged.contains("an unknown name"), "the failed sign-in of an unknown name is a log line: {logged}");
    assert!(!bodies.is_empty());
    for secret in &secrets {
        assert!(!secret.is_empty());
        for row in &rows {
            assert!(!row.contains(secret.as_str()), "a secret in an event row: {row}");
        }
        assert!(!logged.contains(secret.as_str()), "a secret in the log");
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
    let lines = log_lines();
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let name = "label-check-5e4d@example.test";
    let reply = auth.http().post("/api/auth/sign-in", &sign_in_body(name, "some password text")).await;
    assert_eq!(code(&reply), "invalid_credentials");
    let form = ferrobase_auth::names::email(name).expect("an email");
    let throttle = auth.auth().master().mac_key(ferrobase_auth::secrets::MacLabel::Throttle).mac(&[b"name", form.as_bytes()]);
    let throttle = data_encoding::HEXLOWER.encode(&throttle);
    let logged = String::from_utf8(lines.0.lock().expect("lock").clone()).expect("text");
    assert!(logged.contains("an unknown name"), "{logged}");
    assert!(!logged.contains(&throttle), "the log line holds the hash of the throttle maps");
}
