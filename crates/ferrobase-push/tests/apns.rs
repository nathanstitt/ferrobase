//! The APNs client of part 1e-7 (Task 3): the provider token, the answers, the faults.
//!
//! Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input (the keys are the fixtures of
//! Task 1). Time moves on a `TestClock` that the test moves. The TLS chain comes from an `rcgen` CA of the test.
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_push::apns::{Apns, ApnsConfig, DeviceAddress};
use ferrobase_push::endpoints::{Endpoints, Roots};
use ferrobase_push::message::{MessageParts, PushMessage};
use ferrobase_push::secret::{PushSecret, StaticSecret};
use ferrobase_push::test_server::{ApnsAnswer, ApnsRequest, ApnsServer, sec1_of_pkcs8_pem};
use ferrobase_push::{Delivery, DisableReason, Environment, PushError};
use ferrobase_sync::test_support::HANG_GUARD;
use rustls::pki_types::CertificateDer;
use serde_json::Value;

use crate::common::chain;

const P256: &str = include_str!("fixtures/test-only-p256.pem");
const P256_B: &str = include_str!("fixtures/test-only-p256-b.pem");
const TEAM: &str = "TEAM123456";
const KEY: &str = "KEY1234567";
const TOPIC: &str = "org.example.app";
const T0: i64 = 1_700_000_000_000;

struct Rig {
    production: ApnsServer,
    sandbox: ApnsServer,
    clock: TestClock,
    secret: Arc<StaticSecret>,
    apns: Arc<Apns>,
}

fn config() -> ApnsConfig {
    ApnsConfig { team_id: TEAM.into(), key_id: KEY.into(), topic: TOPIC.into() }
}

/// A client whose endpoints are two test servers; `trusted` is the CA that the client trusts.
async fn rig_with(secret: Arc<StaticSecret>, trusted: Option<CertificateDer<'static>>) -> Rig {
    rig_over(secret.clone(), secret, trusted).await
}

/// A client over `secret`; `shown` is the `StaticSecret` that the test reads or sets (the same, or a stand-in).
async fn rig_over(secret: Arc<dyn PushSecret>, shown: Arc<StaticSecret>, trusted: Option<CertificateDer<'static>>) -> Rig {
    let chain = chain();
    let production = ApnsServer::start(Arc::clone(&chain.server), TEAM, KEY, sec1_of_pkcs8_pem(P256)).await.expect("a production server");
    let sandbox = ApnsServer::start(Arc::clone(&chain.server), TEAM, KEY, sec1_of_pkcs8_pem(P256)).await.expect("a sandbox server");
    let mut endpoints = Endpoints::apple_and_google().expect("the endpoints of Apple and Google");
    endpoints.apns_production = production.url();
    endpoints.apns_sandbox = sandbox.url();
    endpoints.roots = Roots::Only(vec![trusted.unwrap_or_else(|| chain.ca.clone())]);
    let clock = TestClock::at(T0);
    let apns = Apns::new(config(), secret, &endpoints, Arc::new(clock.clone())).expect("a client");
    Rig { production, sandbox, clock, secret: shown, apns: Arc::new(apns) }
}

/// A secret whose first read finds that the key changed at that moment (the write comes after the client took the
/// generation): the value that it gives is the new key, the generation that the client holds is the old one.
struct ChangesAtTheFirstRead {
    inner: Arc<StaticSecret>,
    first: std::sync::atomic::AtomicBool,
}

impl PushSecret for ChangesAtTheFirstRead {
    fn generation(&self) -> u64 {
        self.inner.generation()
    }

    fn read(&self) -> Result<Option<zeroize::Zeroizing<String>>, PushError> {
        if self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.inner.set(Some(P256_B));
        }
        self.inner.read()
    }
}

/// A secret that cannot be read; it counts the reads.
struct Unreadable {
    reads: std::sync::atomic::AtomicUsize,
}

impl PushSecret for Unreadable {
    fn generation(&self) -> u64 {
        0
    }

    fn read(&self) -> Result<Option<zeroize::Zeroizing<String>>, PushError> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(PushError::Secret)
    }
}

async fn rig() -> Rig {
    rig_with(StaticSecret::new(Some(P256)), None).await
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
    .expect("the message of M1")
}

fn hex(letter: char) -> String {
    letter.to_string().repeat(64)
}

async fn send_to(rig: &Rig, token: &str, environment: Environment) -> Delivery {
    rig.apns.send(DeviceAddress { token, environment }, &message()).await
}

async fn send(rig: &Rig) -> Delivery {
    send_to(rig, &hex('a'), Environment::Production).await
}

fn jwts(requests: &[ApnsRequest]) -> Vec<&str> {
    requests.iter().map(|request| request.provider_token.as_str()).collect()
}

#[tokio::test]
async fn a1_an_alert_reaches_apns_with_its_headers() {
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    let requests = rig.production.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.version, reqwest::Version::HTTP_2);
    assert_eq!(request.path, format!("/3/device/{}", hex('a')));
    let header = |name: &str| request.headers.get(name).map(String::as_str);
    assert_eq!(header("apns-topic"), Some(TOPIC));
    assert_eq!(header("apns-push-type"), Some("alert"));
    assert_eq!(header("apns-priority"), Some("10"));
    assert_eq!(header("apns-expiration"), Some("1700000060"));
    assert_eq!(header("apns-collapse-id"), Some("c1"));
    assert_eq!(header("content-type"), Some("application/json"));
    let expected: Value =
        serde_json::from_str(r#"{"aps":{"alert":{"title":"Hi","body":"There"},"badge":3,"sound":"ping.caf"},"room":"r1"}"#)
            .expect("the body of M1");
    assert_eq!(request.body, expected);
    assert_eq!((request.kid.as_str(), request.iss.as_str(), request.iat), (KEY, TEAM, 1_700_000_000));
}

#[tokio::test]
async fn a2_the_environment_picks_the_host() {
    let rig = rig().await;
    assert_eq!(send_to(&rig, &hex('b'), Environment::Sandbox).await, Delivery::Sent);
    assert_eq!(rig.sandbox.requests().len(), 1);
    assert!(rig.production.requests().is_empty());
    assert_eq!(send_to(&rig, &hex('c'), Environment::Production).await, Delivery::Sent);
    assert_eq!(rig.sandbox.requests().len(), 1);
    assert_eq!(rig.production.requests().len(), 1);
    assert_eq!(rig.sandbox.requests()[0].token, hex('b'));
    assert_eq!(rig.production.requests()[0].token, hex('c'));
}

#[tokio::test]
async fn a3_the_provider_token_lives_50_minutes_on_the_clock() {
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    rig.clock.advance(Duration::from_secs(49 * 60 + 59));
    assert_eq!(send(&rig).await, Delivery::Sent);
    rig.clock.advance(Duration::from_secs(1));
    assert_eq!(send(&rig).await, Delivery::Sent);
    let requests = rig.production.requests();
    assert_eq!(requests.len(), 3);
    let tokens = jwts(&requests);
    assert!(!tokens[0].is_empty());
    assert_eq!(tokens[0], tokens[1], "49 min 59 s: the same token");
    assert_ne!(tokens[1], tokens[2], "50 min: a new token");
    assert_eq!(requests[0].iat, 1_700_000_000);
    assert_eq!(requests[1].iat, 1_700_000_000);
    assert_eq!(requests[2].iat, 1_700_000_000 + 3000);
}

#[tokio::test]
async fn a4_a_410_and_bad_device_token_are_invalid() {
    let rig = rig().await;
    let status = |status, reason| ApnsAnswer::Status { status, reason };
    let cases = [
        ('a', status(410, "Unregistered"), Delivery::Invalid(DisableReason::Unregistered)),
        ('b', status(400, "BadDeviceToken"), Delivery::Invalid(DisableReason::BadToken)),
        ('c', status(400, "DeviceTokenNotForTopic"), Delivery::Failed("rejected")),
        ('d', status(429, "TooManyRequests"), Delivery::Failed("throttled")),
        ('e', status(503, "ServiceUnavailable"), Delivery::Failed("unavailable")),
        ('f', status(403, "Forbidden"), Delivery::Failed("auth")),
        ('1', ApnsAnswer::Ok, Delivery::Sent),
    ];
    for (letter, answer, _) in &cases {
        rig.production.answer(&hex(*letter), answer.clone());
    }
    for (letter, _, expected) in cases {
        assert_eq!(send_to(&rig, &hex(letter), Environment::Production).await, expected, "the device {letter}");
    }
}

#[tokio::test]
async fn a5_a_new_key_makes_a_new_token() {
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    rig.secret.set(Some(P256_B));
    rig.production.set_key(KEY, sec1_of_pkcs8_pem(P256_B));
    assert_eq!(send(&rig).await, Delivery::Sent);
    let requests = rig.production.requests();
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0].provider_token, requests[1].provider_token);
    assert_eq!(requests[1].iat, 1_700_000_000, "the same clock time");

    let twin = rig_with(StaticSecret::new(Some(P256)), None).await;
    assert_eq!(send(&twin).await, Delivery::Sent);
    // One second on, a new token would carry another `iat`: the same text proves the token was reused.
    twin.clock.advance(Duration::from_secs(1));
    assert_eq!(send(&twin).await, Delivery::Sent);
    let requests = twin.production.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].provider_token, requests[1].provider_token, "with no new key the token is reused");
}

#[tokio::test]
async fn a6_an_expired_provider_token_is_renewed_once() {
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    rig.clock.advance(Duration::from_secs(25 * 60));
    rig.production.expire_provider_token_once();
    assert_eq!(send(&rig).await, Delivery::Sent);
    let requests = rig.production.requests();
    assert_eq!(requests.len(), 3, "one send, then the refused try and the renewed try");
    assert_eq!(requests[0].provider_token, requests[1].provider_token);
    assert_ne!(requests[1].provider_token, requests[2].provider_token);
    assert_eq!(requests[2].iat, 1_700_000_000 + 25 * 60);

    // A token younger than 20 minutes is kept: Apple refuses a renewal, and the device fails.
    let young = rig_with(StaticSecret::new(Some(P256)), None).await;
    assert_eq!(send(&young).await, Delivery::Sent);
    young.clock.advance(Duration::from_secs(60));
    young.production.expire_provider_token_once();
    assert_eq!(send(&young).await, Delivery::Failed("auth"));
    assert_eq!(young.production.requests().len(), 2, "no second try");
}

/// Each device that got the 403 gets one more try with a token newer than its own, also when another device signed it.
#[tokio::test]
async fn a11_each_device_of_an_expired_token_is_tried_again() {
    let rig = rig().await;
    assert_eq!(send(&rig).await, Delivery::Sent);
    rig.clock.advance(Duration::from_secs(25 * 60));
    // Every request with the token of the first send is expired, whoever asks and whenever.
    rig.production.expire_provider_tokens_before(1_700_000_000 + 25 * 60);
    let tasks: Vec<_> = (0..6)
        .map(|n: u8| {
            let apns = Arc::clone(&rig.apns);
            let token = hex(char::from(b'0' + n));
            ferrobase_spawn::spawn(async move {
                apns.send(DeviceAddress { token: &token, environment: Environment::Production }, &message()).await
            })
        })
        .collect();
    for task in tasks {
        assert_eq!(tokio::time::timeout(HANG_GUARD, task).await.expect("the send ends").expect("the task"), Delivery::Sent);
    }
    let requests = rig.production.requests();
    assert_eq!(requests.len(), 1 + 6 * 2, "the first send, then a refused try and a new try for each device");
    let mut tokens = jwts(&requests);
    tokens.sort_unstable();
    tokens.dedup();
    assert_eq!(tokens.len(), 2, "one new token was signed, not one for each device");
}

/// A key that is missing or bad is read and parsed once for each generation of the secret, and again after a change.
#[tokio::test]
async fn a12_a_missing_or_bad_key_is_read_once_for_each_generation() {
    for (value, code) in [(None, "not_configured"), (Some("this is not a key"), "bad_key")] {
        let rig = rig_with(StaticSecret::new(value), None).await;
        for _ in 0..3 {
            assert_eq!(send(&rig).await, Delivery::Failed(code));
        }
        assert_eq!(rig.secret.reads(), 1, "{code}");
        rig.secret.set(Some(P256));
        assert_eq!(send(&rig).await, Delivery::Sent, "the new key is read");
        assert_eq!(rig.secret.reads(), 2);
    }
}

/// The generation and the key come from one read: a key that changes between the generation and the read is signed once,
/// and the next call (new generation, same key) keeps that token.
#[tokio::test]
async fn a13_a_change_between_the_generation_and_the_read_signs_once() {
    let inner = StaticSecret::new(Some(P256));
    let racy = Arc::new(ChangesAtTheFirstRead { inner: inner.clone(), first: true.into() });
    let rig = rig_over(racy, inner, None).await;
    rig.production.set_key(KEY, sec1_of_pkcs8_pem(P256_B));
    assert_eq!(send(&rig).await, Delivery::Sent, "a token of the new key");
    // A new token would carry another `iat`: the same text proves the token was kept.
    rig.clock.advance(Duration::from_secs(1));
    assert_eq!(send(&rig).await, Delivery::Sent);
    let requests = rig.production.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].provider_token, requests[1].provider_token, "one signing");
}

/// A secret that cannot be read is read once for the devices of a call, and again after the memory of the fault ends.
#[tokio::test]
async fn a14_an_unreadable_secret_is_read_once_for_the_devices_of_a_call() {
    let secret = Arc::new(Unreadable { reads: 0.into() });
    let rig = rig_over(secret.clone(), StaticSecret::new(None), None).await;
    for number in 0..5 {
        assert_eq!(send_to(&rig, &hex(char::from(b'a' + number)), Environment::Production).await, Delivery::Failed("secret"));
    }
    assert_eq!(secret.reads.load(std::sync::atomic::Ordering::SeqCst), 1, "five devices, one read");
    rig.clock.advance(Duration::from_secs(60));
    assert_eq!(send(&rig).await, Delivery::Failed("secret"));
    assert_eq!(secret.reads.load(std::sync::atomic::Ordering::SeqCst), 2, "a later call reads again");
}

#[tokio::test]
async fn a7_a_stalled_answer_is_a_timeout() {
    let rig = rig().await;
    rig.production.hold();
    let task = {
        let apns = Arc::clone(&rig.apns);
        ferrobase_spawn::spawn(async move {
            apns.send(DeviceAddress { token: &hex('a'), environment: Environment::Production }, &message()).await
        })
    };
    tokio::time::timeout(HANG_GUARD, rig.production.held_reach(1)).await.expect("the request is held");
    rig.clock.advance(Duration::from_secs(10));
    let delivery = tokio::time::timeout(HANG_GUARD, task).await.expect("the send ends").expect("the task");
    assert_eq!(delivery, Delivery::Failed("timeout"));
    rig.production.release();
    // The twin: with no hold the same send is taken.
    assert_eq!(send(&rig).await, Delivery::Sent);
}

#[tokio::test]
async fn a8_faults_with_no_request() {
    let rig = rig().await;
    for token in ["xyz", "ABCD", &"a".repeat(63), &"a".repeat(201), &format!("{}/x", hex('a'))] {
        assert_eq!(send_to(&rig, token, Environment::Production).await, Delivery::Failed("rejected"), "{token}");
    }
    assert!(rig.production.requests().is_empty(), "a bad token makes no request");

    let none = rig_with(StaticSecret::new(None), None).await;
    assert_eq!(send(&none).await, Delivery::Failed("not_configured"));
    assert!(none.production.requests().is_empty());

    let bad = rig_with(StaticSecret::new(Some("this is not a key")), None).await;
    assert_eq!(send(&bad).await, Delivery::Failed("bad_key"));
    assert!(bad.production.requests().is_empty());

    // The key of another kind (a PEM with a PKCS #8 body that is no EC key).
    let wrong = rig_with(StaticSecret::new(Some("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----")), None).await;
    assert_eq!(send(&wrong).await, Delivery::Failed("bad_key"));

    // A server whose certificate is of another CA.
    let other = chain();
    let untrusted = rig_with(StaticSecret::new(Some(P256)), Some(other.ca)).await;
    assert_eq!(send(&untrusted).await, Delivery::Failed("connect"));
    assert!(untrusted.production.requests().is_empty());
}

#[tokio::test]
async fn a10_a_topic_that_is_no_header_value_is_a_config_error() {
    let endpoints = Endpoints::apple_and_google().expect("the endpoints of Apple and Google");
    let new = |topic: &str| {
        let config = ApnsConfig { topic: topic.into(), ..config() };
        Apns::new(config, StaticSecret::new(Some(P256)), &endpoints, Arc::new(TestClock::at(T0))).map(|_| ())
    };
    assert_eq!(new("org.example\napp"), Err(PushError::Client));
    assert_eq!(new(TOPIC), Ok(()));
}

/// Fact B5: the error of a failed TLS handshake.
#[tokio::test]
async fn b5_a_failed_handshake_is_a_connect_error() {
    let server_chain = chain();
    let server = ApnsServer::start(Arc::clone(&server_chain.server), TEAM, KEY, sec1_of_pkcs8_pem(P256)).await.expect("a server");
    let other = chain();
    let roots = ferrobase_client_tls::Roots::Only(vec![other.ca.clone()]);
    let client = ferrobase_client_tls::ring_tls(reqwest::Client::builder(), &roots, ferrobase_client_tls::Alpn::H2)
        .expect("the TLS")
        .http2_prior_knowledge()
        .no_proxy()
        .build()
        .expect("a client");
    let url = server.url().join("/3/device/aa").expect("a URL");
    let error = client.post(url).send().await.expect_err("the certificate is of another CA");
    assert!(error.is_connect());
    assert!(!error.is_timeout());
}

#[tokio::test]
async fn a9_no_token_or_key_in_a_debug_text_or_a_delivery() {
    let token = "ab".repeat(32);
    let rig = rig().await;
    rig.production.answer(&token, ApnsAnswer::Status { status: 400, reason: "BadDeviceToken" });
    let delivery = send_to(&rig, &token, Environment::Production).await;
    let seen = rig.production.requests();
    // The twin: the token and the provider token do reach the server, so the checks below can fail.
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].token, token);
    let jwt = seen[0].provider_token.clone();
    assert!(!jwt.is_empty());
    let provider = rig.apns.provider_token().await.expect("a provider token");
    assert_eq!(provider.as_str(), jwt);

    let bad = rig_with(StaticSecret::new(Some(P256)), Some(chain().ca)).await;
    let faults = [delivery, send_to(&bad, &token, Environment::Production).await];
    let shown = format!("{:?} {:?} {:?} {:?} {:?}", rig.apns, config(), faults, rig.secret, message());
    for secret in ["abab", "BEGIN", jwt.as_str(), "https://", P256.lines().nth(1).unwrap_or("")] {
        assert!(!secret.is_empty());
        assert!(!shown.contains(secret), "no `{secret}` in a Debug text");
    }
    assert!(shown.contains(TOPIC));
    assert_eq!(faults, [Delivery::Invalid(DisableReason::BadToken), Delivery::Failed("connect")]);
}
