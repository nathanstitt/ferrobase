//! The endpoints, the secret, the deadline and the test APNs and FCM servers (part 1e-7, Task 2).
//!
//! Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input (the keys are the fixtures of
//! Task 1). The TLS chain comes from an `rcgen` CA of the test.
use std::future::{Future, pending, poll_fn, ready};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use data_encoding::BASE64;
use ferrobase_data::{Clock, TestClock};
use ferrobase_push::PushError;
use ferrobase_push::deadline::before;
use ferrobase_push::endpoints::{Endpoints, Roots};
use ferrobase_push::secret::{PushSecret, StaticSecret};
use ferrobase_push::test_server::{ApnsAnswer, ApnsServer, FcmAnswer, FcmServer, pkcs1_public_of_pkcs8_pem, sec1_of_pkcs8_pem};
use ferrobase_sync::test_support::HANG_GUARD;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value, json};
use url::Url;

const P256: &str = include_str!("fixtures/test-only-p256.pem");
const P256_B: &str = include_str!("fixtures/test-only-p256-b.pem");
const RSA: &str = include_str!("fixtures/test-only-rsa-2048.pem");
const TEAM: &str = "TEAMID1234";
const KEY: &str = "KEYID12345";
const ACCOUNT: &str = "push@test-project.iam.example";
const GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const AUDIENCE: &str = "https://oauth2.googleapis.com/token";
const DEVICE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn der_of(pem: &str) -> Vec<u8> {
    let body: String = pem.lines().filter(|line| !line.starts_with("-----")).collect();
    BASE64.decode(body.as_bytes()).expect("the fixture is base64")
}

/// The chain of the test: a CA, and a server certificate for `localhost` that the CA signs.
struct Chain {
    server: Arc<rustls::ServerConfig>,
    ca: CertificateDer<'static>,
}

#[expect(
    deprecated,
    reason = "rustls 0.23.48 marks the ring provider deprecated (no post-quantum key exchange); a test server on loopback needs none"
)]
fn chain() -> Chain {
    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("a CA key");
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca = ca_params.self_signed(&ca_key).expect("a CA certificate").der().clone();
    let issuer = Issuer::from_ca_cert_der(&ca, ca_key).expect("an issuer");
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("a server key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("the names");
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = params.signed_by(&key, &issuer).expect("a server certificate").der().clone();
    let private = PrivateKeyDer::try_from(key.serialize_der()).expect("a private key");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![leaf], private)
        .expect("a server config");
    Chain { server: Arc::new(server), ca }
}

fn es256(pem: &str, kid: &str, iss: &str) -> String {
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(kid.to_owned());
    let claims = json!({"iss": iss, "iat": 1_700_000_000_i64});
    jsonwebtoken::encode(&header, &claims, &EncodingKey::from_ec_der(&der_of(pem))).expect("ES256 signs")
}

fn grant_jwt(audience: &str) -> String {
    let rsa = rsa_private_der();
    let claims = json!({"iss": ACCOUNT, "scope": SCOPE, "aud": audience, "iat": 1_700_000_000_i64, "exp": 1_700_003_600_i64});
    jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, &EncodingKey::from_rsa_der(&rsa)).expect("RS256 signs")
}

fn rsa_private_der() -> Vec<u8> {
    use rsa::pkcs1::EncodeRsaPrivateKey;
    use rsa::pkcs8::DecodePrivateKey;
    let key = rsa::PrivateKey::from_pkcs8_der(&der_of(RSA)).expect("the RSA fixture is PKCS #8");
    key.to_pkcs1_der().expect("PKCS #1 private").as_bytes().to_vec()
}

fn h2_client(chain: &Chain) -> reqwest::Client {
    reqwest::Client::builder()
        .http2_prior_knowledge()
        .tls_certs_only([reqwest::Certificate::from_der(&chain.ca).expect("the CA")])
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("an h2 client")
}

async fn apns() -> (Chain, ApnsServer) {
    let chain = chain();
    let server = ApnsServer::start(Arc::clone(&chain.server), TEAM, KEY, sec1_of_pkcs8_pem(P256)).await.expect("an APNs server");
    (chain, server)
}

async fn fcm() -> (FcmServer, reqwest::Client) {
    let server = FcmServer::start(ACCOUNT, pkcs1_public_of_pkcs8_pem(RSA)).await.expect("an FCM server");
    (server, reqwest::Client::builder().no_proxy().http1_only().build().expect("a client"))
}

async fn push(client: &reqwest::Client, server: &ApnsServer, device: &str, token: &str) -> reqwest::Response {
    let url = server.url().join(&format!("/3/device/{device}")).expect("a URL");
    client
        .post(url)
        .header("authorization", format!("bearer {token}"))
        .header("apns-topic", "org.example.app")
        .json(&json!({"aps": {"alert": "hi"}}))
        .send()
        .await
        .expect("the request reaches the server")
}

async fn grant(client: &reqwest::Client, server: &FcmServer, assertion: &str) -> reqwest::Response {
    client.post(server.token_url()).form(&[("grant_type", GRANT), ("assertion", assertion)]).send().await.expect("a grant request")
}

async fn send(client: &reqwest::Client, server: &FcmServer, access: &str, device: &str) -> reqwest::Response {
    let url = server.send_url().join("/v1/projects/test-project/messages:send").expect("a URL");
    client
        .post(url)
        .bearer_auth(access)
        .json(&json!({"message": {"token": device, "data": {"k": "v"}}}))
        .send()
        .await
        .expect("a send request")
}

async fn access_token(client: &reqwest::Client, server: &FcmServer) -> String {
    let answer: Value = grant(client, server, &grant_jwt(AUDIENCE)).await.json().await.expect("a JSON grant");
    answer["access_token"].as_str().expect("an access token").to_owned()
}

#[test]
fn s1_endpoints_are_https_or_loopback_http() {
    assert!(Endpoints::apple_and_google().check().is_ok());
    let with = |url: &str| {
        let mut all = Vec::new();
        for field in 0..4 {
            let mut endpoints = Endpoints::apple_and_google();
            let url = Url::parse(url).expect("a URL");
            match field {
                0 => endpoints.apns_production = url,
                1 => endpoints.apns_sandbox = url,
                2 => endpoints.fcm_token = url,
                _ => endpoints.fcm_send = url,
            }
            all.push(endpoints.check());
        }
        all
    };
    for refused in ["http://push.example", "http://10.0.0.1:9", "http://[::2]:9", "http://localhost.example:9"] {
        assert!(with(refused).iter().all(|result| *result == Err(PushError::Endpoint)), "{refused} is refused");
    }
    for accepted in ["http://127.0.0.1:9", "http://[::1]:9", "http://localhost:9", "http://127.9.9.9:9", "https://push.example"] {
        assert!(with(accepted).iter().all(Result::is_ok), "{accepted} is accepted");
    }
    let mut endpoints = Endpoints::apple_and_google();
    endpoints.roots = Roots::Only(vec![]);
    assert_eq!(endpoints.check(), Err(PushError::Endpoint));
    endpoints.roots = Roots::Only(vec![chain().ca]);
    assert_eq!(endpoints.check(), Ok(()));
    let shown = format!("{:?}", Endpoints::apple_and_google());
    assert!(shown.contains("api.push.apple.com") && !shown.contains("https://"), "Debug shows the hosts only: {shown}");
}

#[tokio::test]
async fn s2_the_apns_server_speaks_h2_only() {
    let (chain, server) = apns().await;
    let token = es256(P256, KEY, TEAM);
    let response = push(&h2_client(&chain), &server, DEVICE, &token).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.version(), reqwest::Version::HTTP_2);
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].token, DEVICE);
    assert_eq!(requests[0].version, reqwest::Version::HTTP_2);
    assert_eq!(requests[0].provider_token, token);
    assert_eq!((requests[0].kid.as_str(), requests[0].iss.as_str(), requests[0].iat), (KEY, TEAM, 1_700_000_000));
    assert_eq!(requests[0].headers.get("apns-topic").map(String::as_str), Some("org.example.app"));
    assert_eq!(requests[0].body, json!({"aps": {"alert": "hi"}}));

    // B4: a client that offers `http/1.1` only has no shared ALPN with the server.
    let http1 = reqwest::Client::builder()
        .http1_only()
        .tls_certs_only([reqwest::Certificate::from_der(&chain.ca).expect("the CA")])
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("an h1 client");
    let refused = http1.post(server.url().join("/3/device/bb").expect("a URL")).send().await.expect_err("no shared ALPN");
    println!("B4 http1_only client: is_connect={}", refused.is_connect());
    assert!(refused.is_connect());
    assert_eq!(server.requests().len(), 1, "the refused client recorded nothing");
}

#[tokio::test]
async fn s3_the_apns_server_checks_the_provider_token() {
    let (chain, server) = apns().await;
    let client = h2_client(&chain);
    let invalid = |response: reqwest::Response| async move {
        assert_eq!(response.status(), 403);
        let body: Value = response.json().await.expect("a JSON body");
        body
    };
    assert_eq!(push(&client, &server, DEVICE, &es256(P256, KEY, TEAM)).await.status(), 200);
    assert_eq!(invalid(push(&client, &server, DEVICE, &es256(P256_B, KEY, TEAM)).await).await, json!({"reason": "InvalidProviderToken"}));
    assert_eq!(invalid(push(&client, &server, DEVICE, &es256(P256, "OTHERKEY12", TEAM)).await).await["reason"], "InvalidProviderToken");
    assert_eq!(invalid(push(&client, &server, DEVICE, &es256(P256, KEY, "OTHERTEAM1")).await).await["reason"], "InvalidProviderToken");
    assert_eq!(invalid(push(&client, &server, DEVICE, "not-a-jwt").await).await["reason"], "InvalidProviderToken");

    server.answer("gone", ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    let gone = push(&client, &server, "gone", &es256(P256, KEY, TEAM)).await;
    assert_eq!(gone.status(), 410);
    assert_eq!(gone.json::<Value>().await.expect("a JSON body"), json!({"reason": "Unregistered"}));

    server.expire_provider_token_once();
    let expired = push(&client, &server, DEVICE, &es256(P256, KEY, TEAM)).await;
    assert_eq!(invalid(expired).await, json!({"reason": "ExpiredProviderToken"}));
    assert_eq!(push(&client, &server, DEVICE, &es256(P256, KEY, TEAM)).await.status(), 200);

    // A new key (ruling 17): the old key is refused, the new one passes.
    server.set_key("NEWKEY1234", sec1_of_pkcs8_pem(P256_B));
    assert_eq!(push(&client, &server, DEVICE, &es256(P256, KEY, TEAM)).await.status(), 403);
    assert_eq!(push(&client, &server, DEVICE, &es256(P256_B, "NEWKEY1234", TEAM)).await.status(), 200);
}

#[tokio::test]
async fn s4_the_fcm_server_grants_and_sends() {
    let (server, client) = fcm().await;
    let first: Value = grant(&client, &server, &grant_jwt(AUDIENCE)).await.json().await.expect("a JSON grant");
    assert_eq!(first, json!({"access_token": "fcm-access-1", "expires_in": 3_600, "token_type": "Bearer"}));
    assert_eq!(server.grants(), 1);

    assert_eq!(grant(&client, &server, &grant_jwt("https://other.example/token")).await.status(), 400);
    let wrong_type = client.post(server.token_url()).form(&[("grant_type", "other"), ("assertion", &grant_jwt(AUDIENCE))]).send().await;
    assert_eq!(wrong_type.expect("a response").status(), 400);
    assert_eq!(server.grants(), 1, "a refused grant gives no token");

    let sent = send(&client, &server, "fcm-access-1", "dev-1").await;
    assert_eq!(sent.status(), 200);
    let sends = server.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!((sends[0].project.as_str(), sends[0].access_token.as_str()), ("test-project", "fcm-access-1"));
    assert_eq!(sends[0].body["message"]["token"], "dev-1");
    assert_eq!(send(&client, &server, "fcm-unknown", "dev-1").await.status(), 401);

    server.expire_access_tokens();
    assert_eq!(send(&client, &server, "fcm-access-1", "dev-1").await.status(), 401);
    let second = access_token(&client, &server).await;
    assert_eq!(second, "fcm-access-2");
    server.set_expires_in(900);
    let third: Value = grant(&client, &server, &grant_jwt(AUDIENCE)).await.json().await.expect("a JSON grant");
    assert_eq!(third["expires_in"], 900);

    server.answer("dev-2", FcmAnswer::Error { status: 404, error_code: Some("UNREGISTERED") });
    let missing = send(&client, &server, &second, "dev-2").await;
    assert_eq!(missing.status(), 404);
    let body: Value = missing.json().await.expect("a JSON body");
    assert_eq!(body["error"]["code"], 404);
    assert_eq!(body["error"]["details"][0]["errorCode"], "UNREGISTERED");
    assert_eq!(send(&client, &server, &second, "dev-3").await.status(), 200);

    // A new account (ruling 17): the old grant is refused.
    server.set_key("other@test-project.iam.example", pkcs1_public_of_pkcs8_pem(RSA));
    assert_eq!(grant(&client, &server, &grant_jwt(AUDIENCE)).await.status(), 400);
}

#[tokio::test]
async fn s5_hold_and_release() {
    let (server, client) = fcm().await;
    let access = access_token(&client, &server).await;
    assert_eq!(send(&client, &server, &access, "dev-0").await.status(), 200, "with no hold a send answers at once");

    server.hold();
    let sends: Vec<_> = ["dev-1", "dev-2"]
        .into_iter()
        .map(|device| {
            let (client, url, access) =
                (client.clone(), server.send_url().join("/v1/projects/test-project/messages:send").expect("a URL"), access.clone());
            tokio::spawn(async move {
                client.post(url).bearer_auth(access).json(&json!({"message": {"token": device}})).send().await.map(|answer| answer.status())
            })
        })
        .collect();
    tokio::time::timeout(HANG_GUARD, server.held_reach(2)).await.expect("two sends are held");
    tokio::time::timeout(HANG_GUARD, server.sends_reach(3)).await.expect("the held sends are recorded");
    server.release();
    for task in sends {
        assert_eq!(task.await.expect("the task ends").expect("an answer"), 200);
    }

    let (chain, apns) = apns().await;
    let token = es256(P256, KEY, TEAM);
    apns.hold();
    let h2 = h2_client(&chain);
    let first = tokio::spawn({
        let (h2, apns_url, token) = (h2.clone(), apns.url(), token.clone());
        async move { h2.post(apns_url.join("/3/device/aa").expect("a URL")).bearer_auth(token).send().await.map(|answer| answer.status()) }
    });
    let second = tokio::spawn({
        let (h2, apns_url, token) = (h2.clone(), apns.url(), token.clone());
        async move { h2.post(apns_url.join("/3/device/bb").expect("a URL")).bearer_auth(token).send().await.map(|answer| answer.status()) }
    });
    tokio::time::timeout(HANG_GUARD, apns.held_reach(2)).await.expect("two requests are held");
    assert_eq!(apns.max_in_flight(), 2);
    apns.release();
    assert_eq!(first.await.expect("the task ends").expect("an answer"), 200);
    assert_eq!(second.await.expect("the task ends").expect("an answer"), 200);
    tokio::time::timeout(HANG_GUARD, apns.requests_reach(2)).await.expect("two requests");
}

/// Polls a future one time; the first poll of `before` reads the clock and takes its wait.
async fn is_ready<F: Future + Unpin>(future: &mut F) -> bool {
    poll_fn(|cx| Poll::Ready(Pin::new(&mut *future).poll(cx).is_ready())).await
}

#[tokio::test]
async fn s6_a_deadline_on_the_test_clock() {
    let clock = TestClock::at(1_000);
    let mut late = Box::pin(before(&clock, Duration::from_secs(10), pending::<u8>()));
    assert!(!is_ready(&mut late).await, "the limit has not passed");
    clock.advance(Duration::from_secs(9));
    assert!(!is_ready(&mut late).await, "9 s of 10 s have passed");
    clock.advance(Duration::from_secs(1));
    assert_eq!(late.await, None);

    assert_eq!(before(&clock, Duration::from_secs(10), ready(5)).await, Some(5));
    assert_eq!(clock.now_ms(), 11_000, "`before` does not move the clock");
}

#[test]
fn s7_a_static_secret_counts_its_changes() {
    let secret = StaticSecret::new(Some("hunter2-a"));
    assert_eq!(secret.generation(), 0);
    assert_eq!(secret.read().expect("a read").as_deref().map(String::as_str), Some("hunter2-a"));
    secret.set(Some("hunter2-b"));
    assert_eq!(secret.generation(), 1);
    assert_eq!(secret.read().expect("a read").as_deref().map(String::as_str), Some("hunter2-b"));
    secret.set(None);
    assert_eq!((secret.generation(), secret.read().expect("a read").is_none()), (2, true));
    let shown = format!("{secret:?}");
    assert!(!shown.contains("hunter2"), "Debug shows no value: {shown}");
    assert!(!format!("{:?}", StaticSecret::new(Some("hunter2-c"))).contains("hunter2"));
}
