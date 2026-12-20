//! The fan-out of part 1e-7 (Task 5): both platforms in one call, the bounds, the deadline.
//!
//! Test rules: no sleep, no poll with a deadline, no upper bound on time (the one time bound is `HANG_GUARD`, on a
//! failure path), no random input (the keys are the fixtures of Task 1). Time moves on a `TestClock`.
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_push::apns::{Apns, ApnsConfig};
use ferrobase_push::endpoints::{Endpoints, Roots};
use ferrobase_push::fcm::Fcm;
use ferrobase_push::message::{MessageParts, PushMessage};
use ferrobase_push::pusher::{Outcome, PushLimits, PushTarget, Pusher, Transport};
use ferrobase_push::secret::StaticSecret;
use ferrobase_push::test_server::{ApnsAnswer, ApnsServer, FcmServer, pkcs1_public_of_pkcs8_pem, sec1_of_pkcs8_pem};
use ferrobase_push::{Delivery, DisableReason, Environment, Platform};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::json;
use zeroize::Zeroizing;

mod common;
use common::chain;

const P256: &str = include_str!("fixtures/test-only-p256.pem");
const RSA: &str = include_str!("fixtures/test-only-rsa-2048.pem");
const TEAM: &str = "TEAM123456";
const KEY: &str = "KEY1234567";
const TOPIC: &str = "org.example.app";
const EMAIL: &str = "push@demo-project.iam.gserviceaccount.com";
const T0: i64 = 1_700_000_000_000;

struct Rig {
    production: ApnsServer,
    sandbox: ApnsServer,
    fcm_server: FcmServer,
    clock: TestClock,
    apns: Arc<Apns>,
    fcm: Arc<Fcm>,
}

async fn rig() -> Rig {
    let chain = chain();
    let production = ApnsServer::start(Arc::clone(&chain.server), TEAM, KEY, sec1_of_pkcs8_pem(P256)).await.expect("a production server");
    let sandbox = ApnsServer::start(Arc::clone(&chain.server), TEAM, KEY, sec1_of_pkcs8_pem(P256)).await.expect("a sandbox server");
    let fcm_server = FcmServer::start(EMAIL, pkcs1_public_of_pkcs8_pem(RSA)).await.expect("an FCM server");
    let mut endpoints = Endpoints::apple_and_google().expect("the endpoints of Apple and Google");
    endpoints.apns_production = production.url();
    endpoints.apns_sandbox = sandbox.url();
    endpoints.fcm_token = fcm_server.token_url();
    endpoints.fcm_send = fcm_server.send_url();
    endpoints.roots = Roots::Only(vec![chain.ca.clone()]);
    let clock = TestClock::at(T0);
    let config = ApnsConfig { team_id: TEAM.into(), key_id: KEY.into(), topic: TOPIC.into() };
    let apns = Apns::new(config, StaticSecret::new(Some(P256)), &endpoints, Arc::new(clock.clone())).expect("an APNs client");
    let account = json!({
        "type": "service_account", "project_id": "demo-project", "client_email": EMAIL, "private_key": RSA,
    })
    .to_string();
    let fcm = Fcm::new(StaticSecret::new(Some(&account)), &endpoints, Arc::new(clock.clone())).expect("an FCM client");
    Rig { production, sandbox, fcm_server, clock, apns: Arc::new(apns), fcm: Arc::new(fcm) }
}

fn pusher(rig: &Rig, apns: bool, fcm: bool, limits: PushLimits) -> Pusher {
    let transport = Transport::Send { apns: apns.then(|| Arc::clone(&rig.apns)), fcm: fcm.then(|| Arc::clone(&rig.fcm)) };
    Pusher::new(transport, Arc::new(rig.clock.clone()), limits)
}

fn message() -> PushMessage {
    PushMessage::new(MessageParts { title: Some("Hi".into()), body: Some("There".into()), ..MessageParts::default() }).expect("a message")
}

fn hex(number: usize) -> String {
    format!("{number:064x}")
}

fn ios(id: &str, environment: Environment, token: &str) -> PushTarget {
    PushTarget {
        id: id.into(),
        user: "u1".into(),
        platform: Platform::Ios,
        environment,
        bundle: TOPIC.into(),
        token: Zeroizing::new(token.into()),
    }
}

fn android(id: &str, token: &str) -> PushTarget {
    PushTarget {
        id: id.into(),
        user: "u1".into(),
        platform: Platform::Android,
        environment: Environment::Production,
        bundle: TOPIC.into(),
        token: Zeroizing::new(token.into()),
    }
}

fn deliveries(outcomes: &[Outcome]) -> Vec<Delivery> {
    outcomes.iter().map(|outcome| outcome.delivery).collect()
}

async fn within_guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the fan-out ended before the guard")
}

#[tokio::test]
async fn u1_ios_and_android_in_one_call() {
    let rig = rig().await;
    let pusher = pusher(&rig, true, true, PushLimits::default());
    let targets = vec![ios("d1", Environment::Production, &hex(1)), ios("d2", Environment::Sandbox, &hex(2)), android("d3", "tok-u1")];
    let outcomes = within_guard(pusher.push(&message(), targets)).await;
    assert_eq!(deliveries(&outcomes), [Delivery::Sent, Delivery::Sent, Delivery::Sent]);
    assert_eq!(outcomes.iter().map(|outcome| outcome.id.as_str()).collect::<Vec<_>>(), ["d1", "d2", "d3"]);
    let production = rig.production.requests();
    let sandbox = rig.sandbox.requests();
    let sends = rig.fcm_server.sends();
    assert_eq!(production.iter().map(|request| request.token.clone()).collect::<Vec<_>>(), [hex(1)]);
    assert_eq!(sandbox.iter().map(|request| request.token.clone()).collect::<Vec<_>>(), [hex(2)]);
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].body["message"]["token"], "tok-u1");
    assert_eq!(pusher.transport_name(), "send");
    assert!(pusher.captured().is_empty());
}

#[tokio::test]
async fn u2_at_most_16_in_flight() {
    let rig = rig().await;
    rig.production.hold();
    let pusher = Arc::new(pusher(&rig, true, true, PushLimits::default()));
    let message = Arc::new(message());
    let targets = (0..40).map(|number| ios(&format!("d{number}"), Environment::Production, &hex(number))).collect::<Vec<_>>();
    let task = ferrobase_spawn::spawn({
        let pusher = Arc::clone(&pusher);
        async move { pusher.push(&message, targets).await }
    });
    within_guard(rig.production.held_reach(16)).await;
    rig.production.release();
    let outcomes = within_guard(task).await.expect("the push task");
    assert_eq!(outcomes.len(), 40);
    assert!(deliveries(&outcomes).iter().all(|delivery| *delivery == Delivery::Sent));
    assert_eq!(rig.production.max_in_flight(), 16);
    assert_eq!(rig.production.requests().len(), 40);
}

#[tokio::test]
async fn u3_the_call_deadline() {
    let rig = rig().await;
    rig.production.hold();
    let limits = PushLimits { in_flight: 1, call_limit: Duration::from_secs(60) };
    let pusher = Arc::new(pusher(&rig, true, true, limits));
    let message = Arc::new(message());
    let targets = (0..3).map(|number| ios(&format!("d{number}"), Environment::Production, &hex(number))).collect::<Vec<_>>();
    let task = ferrobase_spawn::spawn({
        let pusher = Arc::clone(&pusher);
        async move { pusher.push(&message, targets).await }
    });
    within_guard(rig.production.held_reach(1)).await;
    rig.clock.advance(Duration::from_secs(60));
    let outcomes = within_guard(task).await.expect("the push task");
    assert_eq!(deliveries(&outcomes), [Delivery::Failed("timeout"); 3]);
    assert_eq!(outcomes.iter().map(|outcome| outcome.id.as_str()).collect::<Vec<_>>(), ["d0", "d1", "d2"]);
    rig.production.release();
}

#[tokio::test]
async fn u4_a_platform_with_no_client() {
    let rig = rig().await;
    let pusher = pusher(&rig, false, true, PushLimits::default());
    let outcomes = within_guard(pusher.push(&message(), vec![ios("d1", Environment::Production, &hex(1)), android("d2", "tok-u4")])).await;
    assert_eq!(deliveries(&outcomes), [Delivery::Failed("not_configured"), Delivery::Sent]);
    assert!(rig.production.requests().is_empty());
    assert_eq!(rig.fcm_server.sends().len(), 1);
    // The twin: with no FCM client the Android device is the one that fails.
    let pusher = self::pusher(&rig, true, false, PushLimits::default());
    let outcomes = within_guard(pusher.push(&message(), vec![ios("d1", Environment::Production, &hex(1)), android("d2", "tok-u4")])).await;
    assert_eq!(deliveries(&outcomes), [Delivery::Sent, Delivery::Failed("not_configured")]);
}

#[tokio::test]
async fn u5_invalid_devices_keep_their_token_in_the_outcome() {
    let rig = rig().await;
    let gone = hex(7);
    rig.production.answer(&gone, ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    let pusher = pusher(&rig, true, true, PushLimits::default());
    let target = ios("d-gone", Environment::Production, &gone);
    let debug_target = format!("{target:?}");
    let outcomes = within_guard(pusher.push(&message(), vec![target, ios("d-ok", Environment::Production, &hex(8))])).await;
    assert_eq!(deliveries(&outcomes), [Delivery::Invalid(DisableReason::Unregistered), Delivery::Sent]);
    assert_eq!(outcomes[0].token.as_str(), gone);
    assert_eq!(outcomes[1].token.as_str(), hex(8));
    let debug_outcome = format!("{:?}", outcomes[0]);
    assert!(debug_target.contains("d-gone") && debug_outcome.contains("d-gone"));
    assert!(!debug_target.contains(&gone[..16]) && !debug_outcome.contains(&gone[..16]), "a token in Debug");
}

#[tokio::test]
async fn u6_a_panic_in_one_device_keeps_the_others() {
    let rig = rig().await;
    let gone = hex(7);
    rig.production.answer(&gone, ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    let pusher = pusher(&rig, true, true, PushLimits::default());
    pusher.panic_for_device("d-boom");
    let targets = vec![
        ios("d-ok", Environment::Production, &hex(1)),
        ios("d-boom", Environment::Production, &hex(2)),
        ios("d-gone", Environment::Production, &gone),
    ];
    let outcomes = within_guard(pusher.push(&message(), targets)).await;
    assert_eq!(deliveries(&outcomes), [Delivery::Sent, Delivery::Failed("internal"), Delivery::Invalid(DisableReason::Unregistered)]);
    assert_eq!(outcomes[1].token.as_str(), hex(2));
    // The twin: with one permit, a panic in one device gives the permit back, so the next device is sent.
    let calm = self::pusher(&rig, true, true, PushLimits { in_flight: 1, ..PushLimits::default() });
    calm.panic_for_device("d-boom");
    let _ = within_guard(calm.push(&message(), vec![ios("d-boom", Environment::Production, &hex(3))])).await;
    let again = within_guard(calm.push(&message(), vec![ios("d-fine", Environment::Production, &hex(4))])).await;
    assert_eq!(deliveries(&again), [Delivery::Sent], "the permit of a panicked device is back");
}
