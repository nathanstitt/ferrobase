//! The FCM client of part 1e-7 (Task 4): the service account, the grant, the access token cache, the answers.
//!
//! Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input (the keys are the fixtures of
//! Task 1). Time moves on a `TestClock` that the test moves. A log line is not tested here: `fcm.rs` writes none (C4).
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_push::endpoints::Endpoints;
use ferrobase_push::fcm::{Fcm, ServiceAccount};
use ferrobase_push::message::{MessageParts, PushMessage};
use ferrobase_push::secret::StaticSecret;
use ferrobase_push::test_server::{FcmAnswer, FcmServer, pkcs1_public_of_pkcs8_pem};
use ferrobase_push::{Delivery, DisableReason, PushError};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const RSA: &str = include_str!("fixtures/test-only-rsa-2048.pem");
const RSA_1024: &str = include_str!("fixtures/test-only-rsa-1024.pem");
const RSA_2047: &str = include_str!("fixtures/test-only-rsa-2047.pem");
const P256: &str = include_str!("fixtures/test-only-p256.pem");
const EMAIL: &str = "push@demo-project.iam.gserviceaccount.com";
const OTHER_EMAIL: &str = "other@demo-project.iam.gserviceaccount.com";
const T0: i64 = 1_700_000_000_000;
const M3_BODY: &str = r#"{"message":{"token":"tok-1","notification":{"title":"Hi","body":"There"},"data":{"room":"r1"},"android":{"priority":"HIGH","ttl":"60s","collapse_key":"c1","notification":{"sound":"ping.caf","notification_count":3}}}}"#;

fn account(email: &str, private_key: &str) -> String {
    json!({
        "type": "service_account",
        "project_id": "demo-project",
        "client_email": email,
        "private_key": private_key,
        "token_uri": "http://evil.example/token",
    })
    .to_string()
}

struct Rig {
    server: FcmServer,
    clock: TestClock,
    secret: Arc<StaticSecret>,
    fcm: Arc<Fcm>,
}

async fn rig_with(secret: Arc<StaticSecret>) -> Rig {
    let server = FcmServer::start(EMAIL, pkcs1_public_of_pkcs8_pem(RSA)).await.expect("an FCM server");
    let mut endpoints = Endpoints::apple_and_google().expect("the endpoints of Apple and Google");
    endpoints.fcm_token = server.token_url();
    endpoints.fcm_send = server.send_url();
    let clock = TestClock::at(T0);
    let fcm = Fcm::new(secret.clone(), &endpoints, Arc::new(clock.clone())).expect("a client");
    Rig { server, clock, secret, fcm: Arc::new(fcm) }
}

async fn rig() -> Rig {
    rig_with(StaticSecret::new(Some(&account(EMAIL, RSA)))).await
}

fn message() -> PushMessage {
    PushMessage::new(MessageParts {
        title: Some("Hi".into()),
        body: Some("There".into()),
        data: [("room".to_owned(), "r1".to_owned())].into_iter().collect(),
        badge: Some(3),
        sound: Some("ping.caf".into()),
        collapse_key: Some("c1".into()),
        tag: None,
        ttl_seconds: Some(60),
    })
    .expect("the message of M3")
}

async fn send_to(rig: &Rig, token: &str) -> Delivery {
    rig.fcm.send(token, &message()).await
}

async fn send(rig: &Rig) -> Delivery {
    send_to(rig, "tok-1").await
}

/// How many sends the server got for the device `token`.
fn sends_for(rig: &Rig, token: &str) -> usize {
    rig.server.sends().iter().filter(|request| request.body["message"]["token"] == token).count()
}

#[tokio::test]
async fn f1_a_send_with_a_granted_token() {
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grants(), 1);
    let sends = rig.server.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].project, "demo-project");
    assert_eq!(sends[0].access_token, "fcm-access-1");
    assert_eq!(sends[0].body, serde_json::from_str::<Value>(M3_BODY).expect("the body of M3"));
}

#[tokio::test]
async fn f2_the_token_is_kept_until_5_minutes_before_its_end() {
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    rig.clock.advance(Duration::from_secs(54 * 60 + 59));
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grants(), 1, "54 min 59 s: the same token");
    rig.clock.advance(Duration::from_secs(1));
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grants(), 2, "55 min: a new grant");
    let tokens: Vec<String> = rig.server.sends().into_iter().map(|request| request.access_token).collect();
    assert_eq!(tokens, ["fcm-access-1", "fcm-access-1", "fcm-access-2"]);
}

#[tokio::test]
async fn f3_one_grant_for_many_sends() {
    let rig = rig().await;
    rig.server.hold();
    let tasks: Vec<_> = (0..8)
        .map(|n| {
            let fcm = Arc::clone(&rig.fcm);
            ferrobase_spawn::spawn(async move { fcm.send(&format!("tok-{n}"), &message()).await })
        })
        .collect();
    tokio::time::timeout(HANG_GUARD, rig.server.held_reach(8)).await.expect("the 8 sends are held");
    rig.server.release();
    for task in tasks {
        assert_eq!(tokio::time::timeout(HANG_GUARD, task).await.expect("the send ends").expect("the task"), Delivery::Sent);
    }
    assert_eq!(rig.server.grants(), 1);
    assert_eq!(rig.server.sends().len(), 8);
}

#[tokio::test]
async fn f4_unregistered_is_invalid() {
    let rig = rig().await;
    let error = |status, error_code| FcmAnswer::Error { status, error_code };
    let cases = [
        ("a", error(404, Some("UNREGISTERED")), Delivery::Invalid(DisableReason::Unregistered)),
        ("b", error(400, Some("UNREGISTERED")), Delivery::Invalid(DisableReason::Unregistered)),
        ("c", error(400, Some("INVALID_ARGUMENT")), Delivery::Failed("rejected")),
        ("d", error(429, None), Delivery::Failed("throttled")),
        ("e", error(500, None), Delivery::Failed("unavailable")),
        ("f", error(404, None), Delivery::Failed("rejected")),
        ("g", error(403, None), Delivery::Failed("auth")),
        ("h", FcmAnswer::Ok, Delivery::Sent),
    ];
    for (token, answer, _) in &cases {
        rig.server.answer(token, answer.clone());
    }
    for (token, _, expected) in cases {
        assert_eq!(send_to(&rig, token).await, expected, "the device {token}");
    }
    assert_eq!(rig.server.grants(), 1);
}

#[tokio::test]
async fn f5_a_401_refreshes_once() {
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    rig.server.expire_access_tokens();
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grants(), 2);
    let tokens: Vec<String> = rig.server.sends().into_iter().map(|request| request.access_token).collect();
    assert_eq!(tokens, ["fcm-access-1", "fcm-access-1", "fcm-access-2"], "the refused try, then the refreshed one");

    // A device that gets 401 with a fresh token too: one refresh and one more try, not more.
    rig.server.answer("x", FcmAnswer::Error { status: 401, error_code: None });
    assert_eq!(send_to(&rig, "x").await, Delivery::Failed("auth"));
    assert_eq!(sends_for(&rig, "x"), 2);
    assert_eq!(rig.server.grants(), 3);
}

#[tokio::test]
async fn f6_a_new_account_makes_a_new_grant() {
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grants(), 1);
    rig.secret.set(Some(&account(OTHER_EMAIL, RSA)));
    // The server checks `iss` of each grant: a grant of the old account would be refused.
    rig.server.set_key(OTHER_EMAIL, pkcs1_public_of_pkcs8_pem(RSA));
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grants(), 2);
    let tokens: Vec<String> = rig.server.sends().into_iter().map(|request| request.access_token).collect();
    assert_eq!(tokens, ["fcm-access-1", "fcm-access-2"], "the old access token is not used again");

    // The twin: a new account that the server does not know is refused at the grant, and nothing is sent.
    rig.secret.set(Some(&account(EMAIL, RSA)));
    assert_eq!(send(&rig).await, Delivery::Failed("auth"));
    assert_eq!(rig.server.sends().len(), 2);
}

#[test]
fn f7_account_rules() {
    let good = account(EMAIL, RSA);
    let parsed = ServiceAccount::parse(&good).expect("the fixture account passes, with a token_uri that is ignored");
    assert_eq!(parsed.project_id(), "demo-project");

    let with = |member: &str, value: Value| {
        let mut object: Value = serde_json::from_str(&good).expect("JSON");
        object[member] = value;
        object.to_string()
    };
    let escaped = RSA.replace('\n', "\\n");
    assert!(ServiceAccount::parse(&with("private_key", json!(escaped))).is_ok(), "a key on one line with \\n escapes");

    let refused = [
        ("not JSON", "nope".to_owned()),
        ("a JSON array", "[]".to_owned()),
        ("type user", with("type", json!("user"))),
        ("project Demo", with("project_id", json!("Demo"))),
        ("project a", with("project_id", json!("a"))),
        ("project with a path", with("project_id", json!("x/../y"))),
        ("project of 31 characters", with("project_id", json!("a".repeat(31)))),
        ("project with a dash at the end", with("project_id", json!("demo-project-"))),
        ("email with no @", with("client_email", json!("nobody"))),
        ("email with two @", with("client_email", json!("a@b@c"))),
        ("email with a control character", with("client_email", json!("a@b\nc"))),
        ("an empty email", with("client_email", json!(""))),
        ("an email of 255 bytes", with("client_email", json!(format!("a@{}", "b".repeat(253))))),
        ("an EC key", with("private_key", json!(P256))),
        ("an RSA key of 1024 bits", with("private_key", json!(RSA_1024))),
        ("an RSA key of 2047 bits", with("private_key", json!(RSA_2047))),
        ("a key that is no PEM", with("private_key", json!("not a pem"))),
        ("a key that is not a string", with("private_key", json!(7))),
        ("a document over 64 KiB", with("padding", json!("p".repeat(64 * 1024)))),
    ];
    for (name, text) in refused {
        assert_eq!(ServiceAccount::parse(&text).err(), Some(PushError::BadServiceAccount), "{name}");
    }
    // The twins of the limits: the edge values pass.
    assert!(ServiceAccount::parse(&with("project_id", json!("abcde-"))).is_err(), "a dash at the end");
    assert!(ServiceAccount::parse(&with("project_id", json!("abcde1"))).is_ok());
    assert!(ServiceAccount::parse(&with("project_id", json!(format!("a{}", "b".repeat(29))))).is_ok(), "30 characters");
    assert!(ServiceAccount::parse(&with("client_email", json!(format!("a@{}", "b".repeat(252))))).is_ok(), "254 bytes");
}

#[tokio::test]
async fn f7_the_token_endpoint_is_fixed() {
    // `token_uri` of the account is `http://evil.example/token`: the grant still goes to the endpoint of the client.
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grants(), 1);
}

#[tokio::test]
async fn f8_no_secret_in_a_debug_text_or_a_delivery() {
    let rig = rig().await;
    rig.server.answer("tok-gone", FcmAnswer::Error { status: 404, error_code: Some("UNREGISTERED") });
    let deliveries = [send(&rig).await, send_to(&rig, "tok-gone").await];
    // The twin: the secrets do reach the server, so the checks below can fail.
    let sends = rig.server.sends();
    assert_eq!(sends.len(), 2);
    assert!(sends[0].access_token.starts_with("fcm-access-"));
    assert!(sends[0].body.to_string().contains("tok-1"));

    let parsed = ServiceAccount::parse(&account(EMAIL, RSA)).expect("an account");
    let access = rig.fcm.access_token().await.expect("an access token");
    assert_eq!(access.as_str(), sends[0].access_token);
    let shown = format!("{parsed:?} {:?} {deliveries:?} {:?} {:?}", rig.fcm, rig.secret, message());
    for secret in ["BEGIN", "demo-project.iam", "fcm-access-", "tok-", RSA.lines().nth(1).unwrap_or("")] {
        assert!(!secret.is_empty());
        assert!(!shown.contains(secret), "no `{secret}` in a Debug text");
    }
    assert!(format!("{parsed:?}").contains("demo-project"), "the project id is shown");
    assert_eq!(deliveries, [Delivery::Sent, Delivery::Invalid(DisableReason::Unregistered)]);
}

#[tokio::test]
async fn f9_a_stalled_send_is_a_timeout() {
    let rig = rig().await;
    rig.server.hold();
    let task = {
        let fcm = Arc::clone(&rig.fcm);
        ferrobase_spawn::spawn(async move { fcm.send("tok-1", &message()).await })
    };
    tokio::time::timeout(HANG_GUARD, rig.server.held_reach(1)).await.expect("the request is held");
    rig.clock.advance(Duration::from_secs(10));
    let delivery = tokio::time::timeout(HANG_GUARD, task).await.expect("the send ends").expect("the task");
    assert_eq!(delivery, Delivery::Failed("timeout"));
    rig.server.release();
    // The twin: with no hold the same send is taken, and the lock of the cache was freed.
    assert_eq!(send(&rig).await, Delivery::Sent);
}

#[tokio::test]
async fn f10_the_grant_answer_is_checked() {
    for (expires_in, expected) in
        [(599, Delivery::Failed("bad_answer")), (600, Delivery::Sent), (86_400, Delivery::Sent), (86_401, Delivery::Failed("bad_answer"))]
    {
        let rig = rig().await;
        rig.server.set_expires_in(expires_in);
        assert_eq!(send(&rig).await, expected, "expires_in {expires_in}");
        let sent = usize::from(expected == Delivery::Sent);
        assert_eq!(rig.server.sends().len(), sent, "expires_in {expires_in}");
    }
    // 600 s is kept for 300 s only: the margin comes off the end.
    let rig = rig().await;
    rig.server.set_expires_in(600);
    assert_eq!(send(&rig).await, Delivery::Sent);
    rig.clock.advance(Duration::from_secs(299));
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grants(), 1);
    rig.clock.advance(Duration::from_secs(1));
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grants(), 2);
}

#[tokio::test]
async fn f11_faults_with_no_request() {
    let rig = rig().await;
    for token in ["", "a b", "a/b", "tok\n1", &"a".repeat(1025)] {
        assert_eq!(send_to(&rig, token).await, Delivery::Failed("rejected"), "{token:?}");
    }
    assert_eq!(rig.server.grants(), 0, "a bad token makes no grant");
    assert!(rig.server.sends().is_empty());
    assert_eq!(send_to(&rig, &"a".repeat(1024)).await, Delivery::Sent, "1024 characters pass");
    assert_eq!(send_to(&rig, "Az09_:-").await, Delivery::Sent);

    let none = rig_with(StaticSecret::new(None)).await;
    assert_eq!(send(&none).await, Delivery::Failed("not_configured"));
    let bad = rig_with(StaticSecret::new(Some("this is not an account"))).await;
    assert_eq!(send(&bad).await, Delivery::Failed("bad_account"));
    for other in [&none, &bad] {
        assert_eq!(other.server.grants(), 0);
        assert!(other.server.sends().is_empty());
    }
}

#[tokio::test]
async fn f12_a_refused_grant_has_a_fixed_code() {
    for (status, code) in
        [(400, "auth"), (401, "auth"), (403, "auth"), (429, "throttled"), (500, "unavailable"), (503, "unavailable"), (418, "bad_answer")]
    {
        let rig = rig().await;
        rig.server.fail_grants(Some(status));
        assert_eq!(send(&rig).await, Delivery::Failed(code), "grant status {status}");
        assert!(rig.server.sends().is_empty(), "no send with no access token");
    }
}

#[tokio::test]
async fn f14_a_grant_cut_by_the_deadline_is_remembered() {
    let rig = rig().await;
    rig.server.hold_grants();
    let first = {
        let fcm = Arc::clone(&rig.fcm);
        ferrobase_spawn::spawn(async move { fcm.send("tok-0", &message()).await })
    };
    tokio::time::timeout(HANG_GUARD, rig.server.held_grants_reach(1)).await.expect("the grant is held");
    rig.clock.advance(Duration::from_secs(10));
    let delivery = tokio::time::timeout(HANG_GUARD, first).await.expect("the send ends").expect("the task");
    assert_eq!(delivery, Delivery::Failed("timeout"));
    // The later devices of the call do not start a grant each: the grant that hangs is remembered as `unavailable`.
    for number in 1..4 {
        let delivery = tokio::time::timeout(HANG_GUARD, send_to(&rig, &format!("tok-{number}"))).await.expect("the send ends");
        assert_eq!(delivery, Delivery::Failed("unavailable"));
    }
    assert_eq!(rig.server.grant_attempts(), 1, "four devices, one grant POST");

    // The twin: after the 60 s of memory the next device tries again and a good grant clears it.
    rig.server.release_grants();
    rig.clock.advance(Duration::from_secs(60));
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grant_attempts(), 2);
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grant_attempts(), 2);
}

#[tokio::test]
async fn f13_a_failed_grant_is_remembered() {
    let rig = rig().await;
    rig.server.fail_grants(Some(401));
    for number in 0..5 {
        assert_eq!(send_to(&rig, &format!("tok-{number}")).await, Delivery::Failed("auth"));
    }
    assert_eq!(rig.server.grant_attempts(), 1, "five devices, one grant POST");

    // 60 s on the clock: the next device tries again, and the fault is the same one.
    rig.clock.advance(Duration::from_secs(59));
    assert_eq!(send(&rig).await, Delivery::Failed("auth"));
    assert_eq!(rig.server.grant_attempts(), 1);
    rig.clock.advance(Duration::from_secs(1));
    assert_eq!(send(&rig).await, Delivery::Failed("auth"));
    assert_eq!(rig.server.grant_attempts(), 2);

    // A new secret generation tries at once, and a good grant clears the memory.
    rig.server.fail_grants(None);
    assert_eq!(send(&rig).await, Delivery::Failed("auth"), "still remembered for the same secret");
    assert_eq!(rig.server.grant_attempts(), 2);
    rig.secret.set(Some(&account(EMAIL, RSA)));
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grant_attempts(), 3);
    assert_eq!(send(&rig).await, Delivery::Sent);
    assert_eq!(rig.server.grant_attempts(), 3);
}

/// A secret that cannot be read is read once for the devices of a call, and again after the memory of the fault ends.
#[tokio::test]
async fn f16_an_unreadable_secret_is_read_once_for_the_devices_of_a_call() {
    struct Unreadable(std::sync::atomic::AtomicUsize);
    impl ferrobase_push::secret::PushSecret for Unreadable {
        fn generation(&self) -> u64 {
            0
        }

        fn read(&self) -> Result<Option<zeroize::Zeroizing<String>>, PushError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(PushError::Secret)
        }
    }
    let secret = Arc::new(Unreadable(0.into()));
    let server = FcmServer::start(EMAIL, pkcs1_public_of_pkcs8_pem(RSA)).await.expect("an FCM server");
    let mut endpoints = Endpoints::apple_and_google().expect("the endpoints of Apple and Google");
    endpoints.fcm_token = server.token_url();
    endpoints.fcm_send = server.send_url();
    let clock = TestClock::at(T0);
    let fcm = Fcm::new(secret.clone(), &endpoints, Arc::new(clock.clone())).expect("a client");
    for number in 0..5 {
        assert_eq!(fcm.send(&format!("tok-{number}"), &message()).await, Delivery::Failed("secret"));
    }
    assert_eq!(secret.0.load(std::sync::atomic::Ordering::SeqCst), 1, "five devices, one read");
    clock.advance(Duration::from_secs(60));
    assert_eq!(fcm.send("tok-9", &message()).await, Delivery::Failed("secret"));
    assert_eq!(secret.0.load(std::sync::atomic::Ordering::SeqCst), 2, "a later call reads again");
}

/// A service account that is missing or bad is read and parsed once for each generation of the secret.
#[tokio::test]
async fn f15_a_missing_or_bad_account_is_read_once_for_each_generation() {
    for (value, code) in [(None, "not_configured"), (Some("this is not an account"), "bad_account")] {
        let rig = rig_with(StaticSecret::new(value)).await;
        for number in 0..3 {
            assert_eq!(send_to(&rig, &format!("tok-{number}")).await, Delivery::Failed(code));
        }
        assert_eq!(rig.secret.reads(), 1, "{code}");
        rig.secret.set(Some(&account(EMAIL, RSA)));
        assert_eq!(send(&rig).await, Delivery::Sent, "the new account is read");
        assert_eq!(rig.secret.reads(), 2);
    }
}
