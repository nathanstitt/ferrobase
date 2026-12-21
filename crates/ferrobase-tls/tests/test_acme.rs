//! Tests of the test ACME server (part 1e-8, Task 4), with `instant-acme` as the client: the JWS checks, TLS-ALPN-01 and
//! HTTP-01 by real connections, the issue on the test clock, and the knobs.
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::http;
use axum::routing::get;
use bytes::Bytes;
use data_encoding::BASE64URL_NOPAD;
use ferrobase_client_tls::{Alpn, Roots, ring_tls};
use ferrobase_data::{Clock, TestClock};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_tls::certified::{covers, parse_chain_and_key, validity};
use ferrobase_tls::listener::{ListenerLimits, TlsListener, server_config};
use ferrobase_tls::resolver::{ACME_TLS_ALPN, CertResolver};
use ferrobase_tls::test_acme::{AcmeServer, Step};
use http_body_util::BodyExt;
use instant_acme::{
    Account, BodyWrapper, BytesResponse, ChallengeType, Error, HttpClient, Identifier, KeyAuthorization, NewAccount, NewOrder, Order,
    OrderStatus,
};
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::DecodePrivateKey;
use rcgen::{CertificateParams, CustomExtension, KeyPair};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// Fixed keys of the tests, made once with `openssl genpkey`; they guard nothing.
const LEAF_KEY_PEM: &str = include_str!("fixtures/test-only-leaf.pem");
const OTHER_KEY_PEM: &str = include_str!("fixtures/test-only-other.pem");

/// The hour of the twins: a limit that no test reaches.
const HOUR: Duration = Duration::from_secs(3_600);
const DAY_MS: i64 = 86_400_000;
/// The time of the test clock (a whole second).
const NOW_MS: i64 = 1_700_000_000_000;

/// Runs `future` and fails the test when it does not end within `HANG_GUARD` (a failure path only).
async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the step ended within HANG_GUARD")
}

/// The bodies of the POST requests that the client sent.
type Captured = Arc<Mutex<Vec<Vec<u8>>>>;

/// The `HttpClient` of the tests: `reqwest` over the root of the directory. (Task 5 has the client of the product.)
struct TestHttp {
    client: reqwest::Client,
    captured: Captured,
}

impl HttpClient for TestHttp {
    fn request(&self, req: http::Request<BodyWrapper<Bytes>>) -> Pin<Box<dyn Future<Output = Result<BytesResponse, Error>> + Send>> {
        let client = self.client.clone();
        let captured = self.captured.clone();
        Box::pin(async move {
            let (parts, body) = req.into_parts();
            // The body of `instant-acme` is in memory: its error type is `Infallible`.
            let Ok(collected) = body.collect().await;
            let bytes = collected.to_bytes();
            if parts.method == http::Method::POST {
                captured.lock().unwrap_or_else(PoisonError::into_inner).push(bytes.to_vec());
            }
            let response = client
                .request(parts.method, parts.uri.to_string())
                .headers(parts.headers)
                .body(bytes)
                .send()
                .await
                .map_err(|error| Error::Other(Box::new(error)))?;
            let mut head = http::Response::new(());
            *head.status_mut() = response.status();
            *head.headers_mut() = response.headers().clone();
            let body = response.bytes().await.map_err(|error| Error::Other(Box::new(error)))?;
            Ok(BytesResponse { parts: head.into_parts().0, body: Box::new(body) })
        })
    }
}

fn reqwest_client(root: CertificateDer<'static>) -> reqwest::Client {
    let builder = reqwest::Client::builder().http1_only().no_proxy().redirect(reqwest::redirect::Policy::none());
    ring_tls(builder, &Roots::Only(vec![root]), Alpn::Http1).expect("tls").build().expect("client")
}

async fn start() -> (Arc<TestClock>, AcmeServer) {
    let clock = Arc::new(TestClock::at(NOW_MS));
    let server = AcmeServer::start(clock.clone()).await;
    (clock, server)
}

async fn new_account(server: &AcmeServer) -> (Account, Captured) {
    let captured = Captured::default();
    let http = TestHttp { client: reqwest_client(server.directory_root()), captured: captured.clone() };
    let (account, _) = Account::builder_with_http(Box::new(http))
        .create(
            &NewAccount { contact: &["mailto:test@example.com"], terms_of_service_agreed: true, only_return_existing: false },
            server.directory_url(),
            None,
        )
        .await
        .expect("an account");
    (account, captured)
}

async fn new_order(account: &Account, name: &str) -> Order {
    account.new_order(&NewOrder::new(&[Identifier::Dns(name.to_owned())])).await.expect("an order")
}

/// The key authorization of the challenge of `kind` (the order has one authorization).
async fn key_authorization(order: &mut Order, kind: ChallengeType) -> KeyAuthorization {
    let mut authorizations = order.authorizations();
    let mut authorization = authorizations.next().await.expect("one authorization").expect("the authorization");
    authorization.challenge(kind).expect("the challenge").key_authorization()
}

/// Tells the server that the challenge of `kind` is ready (the server validates before it answers).
async fn set_ready(order: &mut Order, kind: ChallengeType) -> Result<(), Error> {
    let mut authorizations = order.authorizations();
    let mut authorization = authorizations.next().await.expect("one authorization").expect("the authorization");
    authorization.challenge(kind).expect("the challenge").set_ready().await
}

async fn status(order: &mut Order) -> OrderStatus {
    order.refresh().await.expect("refresh").status
}

fn csr_der(name: &str) -> Vec<u8> {
    let key = KeyPair::from_pem(LEAF_KEY_PEM).expect("key");
    let params = CertificateParams::new(vec![name.to_owned()]).expect("params");
    params.serialize_request(&key).expect("csr").der().to_vec()
}

/// A self-signed validation certificate for `name` with the digest `digest` in the acmeIdentifier extension. `rustls`
/// refuses it in `from_der` (a critical extension that it does not know), so it is built with `CertifiedKey::new`.
fn challenge_key(name: &str, digest: &[u8]) -> Arc<CertifiedKey> {
    let key = KeyPair::from_pem(OTHER_KEY_PEM).expect("key");
    let mut params = CertificateParams::new(vec![name.to_owned()]).expect("params");
    params.custom_extensions.push(CustomExtension::new_acme_identifier(digest));
    let cert = params.self_signed(&key).expect("cert");
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let signing = rustls::crypto::ring::sign::any_supported_type(&key_der).expect("a signing key");
    Arc::new(CertifiedKey::new(vec![cert.der().clone()], signing))
}

/// A TLS listener on a loopback port with `config`. It accepts the handshakes at once (no server is needed).
async fn listen(config: Arc<rustls::ServerConfig>) -> (SocketAddr, TlsListener) {
    let tcp = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = tcp.local_addr().expect("the address");
    (address, TlsListener::new(vec![tcp], config, ListenerLimits { handshake: HOUR, head: HOUR, pending: 16, ..ListenerLimits::serve() }))
}

/// A listener that answers `acme-tls/1` for `name` with the validation certificate of `digest`.
async fn serve_challenge(name: &str, digest: &[u8]) -> (SocketAddr, TlsListener) {
    let resolver = CertResolver::new(vec![name.to_owned()]);
    resolver.put_challenge(name, challenge_key(name, digest));
    listen(server_config(resolver).expect("config")).await
}

/// The certificates that a resolver gives to each handshake.
#[derive(Debug)]
struct Always(Arc<CertifiedKey>);

impl ResolvesServerCert for Always {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// A listener that answers `acme-tls/1` with the normal certificate of `name` (no acmeIdentifier extension).
async fn serve_normal_certificate(name: &str) -> (SocketAddr, TlsListener) {
    let key = KeyPair::from_pem(OTHER_KEY_PEM).expect("key");
    let cert = CertificateParams::new(vec![name.to_owned()]).expect("params").self_signed(&key).expect("cert");
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let certified = parse_chain_and_key(cert.pem().as_bytes(), key_der).expect("certified");
    let mut config = rustls::ServerConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Always(certified.key)));
    config.alpn_protocols = vec![ACME_TLS_ALPN.to_vec()];
    listen(Arc::new(config)).await
}

/// The leaf and the CA of a chain in PEM.
fn split_chain(pem: &str) -> (CertificateDer<'static>, CertificateDer<'static>) {
    let mut chain = CertificateDer::pem_slice_iter(pem.as_bytes()).collect::<Result<Vec<_>, _>>().expect("a chain");
    assert_eq!(chain.len(), 2, "the leaf then the issuing CA");
    let ca = chain.pop().expect("the CA");
    (chain.pop().expect("the leaf"), ca)
}

/// The chain verifies to the issuing root of the server for `name` at `at_ms`.
fn verifies(server: &AcmeServer, leaf: &CertificateDer<'_>, ca: &CertificateDer<'_>, name: &str, at_ms: i64) {
    assert_eq!(*ca, server.issuing_root(), "the chain ends at the issuing root");
    let root = server.issuing_root();
    let anchor = webpki::anchor_from_trusted_cert(&root).expect("an anchor");
    let end_entity = webpki::EndEntityCert::try_from(leaf).expect("a leaf");
    let seconds = u64::try_from(at_ms / 1000).expect("a time after 1970");
    end_entity
        .verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            &[anchor],
            &[],
            UnixTime::since_unix_epoch(Duration::from_secs(seconds)),
            webpki::KeyUsage::server_auth(),
            None,
            None,
        )
        .expect("the chain verifies");
    end_entity.verify_is_valid_for_subject_name(&ServerName::try_from(name).expect("a name")).expect("the leaf names the order");
}

/// A JWS of the `ES256` key of a test (the same form as `instant-acme`).
struct Signer256 {
    key: SigningKey,
}

impl Signer256 {
    fn new() -> Signer256 {
        let der = KeyPair::from_pem(LEAF_KEY_PEM).expect("key").serialize_der();
        Signer256 { key: SigningKey::from_pkcs8_der(&der).expect("an ES256 key") }
    }

    fn jwk(&self) -> Value {
        let point = self.key.verifying_key().to_sec1_point(false);
        json!({
            "kty": "EC",
            "crv": "P-256",
            "x": BASE64URL_NOPAD.encode(point.x().expect("x")),
            "y": BASE64URL_NOPAD.encode(point.y().expect("y")),
        })
    }

    /// The text of a JWS. `identity` is `("jwk", …)` or `("kid", …)`.
    fn jws(&self, nonce: &str, url: &str, identity: (&str, Value), payload: &Value) -> String {
        self.jws_with(nonce, url, &[identity], payload)
    }

    /// The text of a JWS with each member of `identities` in the protected header.
    fn jws_with(&self, nonce: &str, url: &str, identities: &[(&str, Value)], payload: &Value) -> String {
        let mut header = json!({ "alg": "ES256", "nonce": nonce, "url": url });
        for (name, value) in identities {
            header[name] = value.clone();
        }
        let protected = BASE64URL_NOPAD.encode(header.to_string().as_bytes());
        let payload = if payload.is_null() { String::new() } else { BASE64URL_NOPAD.encode(payload.to_string().as_bytes()) };
        let signature: Signature = self.key.sign(format!("{protected}.{payload}").as_bytes());
        json!({ "protected": protected, "payload": payload, "signature": BASE64URL_NOPAD.encode(&signature.to_bytes()) }).to_string()
    }
}

/// A raw client of the server: a nonce, a POST and the nonce of the answer.
struct Raw {
    client: reqwest::Client,
    base: String,
    nonce: String,
}

struct Answer {
    status: u16,
    body: Value,
    location: Option<String>,
}

impl Raw {
    async fn new(server: &AcmeServer) -> Raw {
        let client = reqwest_client(server.directory_root());
        let base = server.directory_url().trim_end_matches("/directory").to_owned();
        let response = client.head(format!("{base}/new-nonce")).send().await.expect("a nonce");
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let nonce = response.headers()["replay-nonce"].to_str().expect("text").to_owned();
        Raw { client, base, nonce }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Posts `body` and keeps the nonce of the answer for the next request.
    async fn post(&mut self, path: &str, body: String) -> Answer {
        let response =
            self.client.post(self.url(path)).header("content-type", "application/jose+json").body(body).send().await.expect("an answer");
        self.nonce = response.headers()["replay-nonce"].to_str().expect("text").to_owned();
        let status = response.status().as_u16();
        let location = response.headers().get("location").and_then(|value| value.to_str().ok()).map(str::to_owned);
        let body = response.json().await.unwrap_or(Value::Null);
        Answer { status, body, location }
    }
}

// ---- B8 ----

#[tokio::test]
async fn b8_es256_jws_verifies() {
    guard(async {
        let (_, server) = start().await;
        let (account, captured) = new_account(&server).await;
        let _order = new_order(&account, "a.example").await;
        assert_eq!(server.accounts(), 1);
        assert_eq!(server.refused(), 0, "the server verified each JWS of the client");

        let bodies = captured.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(bodies.len(), 2, "newAccount and newOrder");
        let first: Value = serde_json::from_slice(&bodies[0]).expect("json");
        let header: Value =
            serde_json::from_slice(&BASE64URL_NOPAD.decode(first["protected"].as_str().expect("protected").as_bytes()).expect("b64"))
                .expect("json");
        let mut point = vec![4];
        for part in ["x", "y"] {
            point.extend(BASE64URL_NOPAD.decode(header["jwk"][part].as_str().expect("coordinate").as_bytes()).expect("b64"));
        }
        let key = VerifyingKey::from_sec1_bytes(&point).expect("a P-256 point");
        for body in &bodies {
            let jws: Value = serde_json::from_slice(body).expect("json");
            let text = |name: &str| jws[name].as_str().expect("a field").to_owned();
            let signature = Signature::from_slice(&BASE64URL_NOPAD.decode(text("signature").as_bytes()).expect("b64")).expect("r and s");
            let message = format!("{}.{}", text("protected"), text("payload"));
            assert!(key.verify(message.as_bytes(), &signature).is_ok(), "the JWS of instant-acme verifies");
            let mut changed = message.into_bytes();
            changed[0] ^= 1;
            assert!(key.verify(&changed, &signature).is_err(), "a byte changed does not verify");
        }
    })
    .await;
}

// ---- A1 to A5 ----

#[tokio::test]
async fn an_order_with_tls_alpn_01() {
    guard(async {
        let (_, server) = start().await;
        let (account, _) = new_account(&server).await;
        let mut order = new_order(&account, "a.example").await;
        let answer = key_authorization(&mut order, ChallengeType::TlsAlpn01).await;
        let (address, _listener) = serve_challenge("a.example", answer.digest().as_ref()).await;
        server.route("a.example", Some(address), None);
        set_ready(&mut order, ChallengeType::TlsAlpn01).await.expect("the validation passes");
        assert_eq!(status(&mut order).await, OrderStatus::Ready);
        order.finalize_csr(&csr_der("a.example")).await.expect("finalize");
        let pem = order.certificate().await.expect("certificate").expect("a chain");

        let (leaf, ca) = split_chain(&pem);
        verifies(&server, &leaf, &ca, "a.example", NOW_MS);
        assert!(covers(&leaf, "a.example").expect("names"));
        let (not_before, not_after) = validity(&leaf).expect("validity");
        assert_eq!(not_before, NOW_MS);
        assert_eq!(not_after, NOW_MS + 90 * DAY_MS);
        assert_eq!(server.validations("tls-alpn-01"), (1, 0));
        let issued = server.issued();
        assert_eq!(issued.len(), 1);
        assert_eq!(issued[0].name, "a.example");
        assert_eq!(issued[0].not_after_ms, NOW_MS + 90 * DAY_MS);
        assert_eq!(issued[0].serial.len(), 16);
        assert_eq!(*server.issued_count().borrow(), 1);
        assert_eq!(server.refused(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_wrong_answer_is_refused() {
    guard(async {
        let (_, server) = start().await;
        let (account, _) = new_account(&server).await;

        // The validation key of another token (a digest of other bytes).
        let mut order = new_order(&account, "a.example").await;
        let (address, _wrong) = serve_challenge("a.example", &[0x5a; 32]).await;
        server.route("a.example", Some(address), None);
        assert!(set_ready(&mut order, ChallengeType::TlsAlpn01).await.is_err(), "the validation fails");
        assert_eq!(status(&mut order).await, OrderStatus::Invalid);
        assert_eq!(server.validations("tls-alpn-01"), (0, 1));
        assert!(server.issued().is_empty(), "nothing is issued");
        assert!(order.finalize_csr(&csr_der("a.example")).await.is_err(), "an invalid order is not finalized");

        // The normal certificate of the name, served for `acme-tls/1`: it has no acmeIdentifier extension.
        let mut order = new_order(&account, "b.example").await;
        let (address, _normal) = serve_normal_certificate("b.example").await;
        server.route("b.example", Some(address), None);
        assert!(set_ready(&mut order, ChallengeType::TlsAlpn01).await.is_err());
        assert_eq!(status(&mut order).await, OrderStatus::Invalid);

        // The resolver of the listener gives no certificate for `acme-tls/1` while no challenge is put.
        let mut order = new_order(&account, "c.example").await;
        let resolver = CertResolver::new(vec!["c.example".to_owned()]);
        let (address, _none) = listen(server_config(resolver).expect("config")).await;
        server.route("c.example", Some(address), None);
        assert!(set_ready(&mut order, ChallengeType::TlsAlpn01).await.is_err());
        assert_eq!(status(&mut order).await, OrderStatus::Invalid);
        assert_eq!(server.validations("tls-alpn-01"), (0, 3));
        assert!(server.issued().is_empty());
    })
    .await;
}

/// A plain HTTP server on a loopback port that answers each path with `text`.
async fn serve_text(text: String) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let tcp = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = tcp.local_addr().expect("the address");
    let router = Router::new().fallback(get(move || async move { text }));
    (address, ferrobase_spawn::spawn(async move { drop(axum::serve(tcp, router).await) }))
}

#[tokio::test]
async fn http_01() {
    guard(async {
        let (_, server) = start().await;
        let (account, _) = new_account(&server).await;

        let mut order = new_order(&account, "a.example").await;
        let answer = key_authorization(&mut order, ChallengeType::Http01).await;
        let (address, good) = serve_text(answer.as_str().to_owned()).await;
        server.route("a.example", None, Some(address));
        set_ready(&mut order, ChallengeType::Http01).await.expect("the validation passes");
        assert_eq!(status(&mut order).await, OrderStatus::Ready);
        assert_eq!(server.validations("http-01"), (1, 0));
        good.abort();

        let mut order = new_order(&account, "b.example").await;
        let (address, bad) = serve_text("another text".to_owned()).await;
        server.route("b.example", None, Some(address));
        assert!(set_ready(&mut order, ChallengeType::Http01).await.is_err());
        assert_eq!(status(&mut order).await, OrderStatus::Invalid);
        assert_eq!(server.validations("http-01"), (1, 1));
        assert_eq!(server.validations("tls-alpn-01"), (0, 0));
        bad.abort();
    })
    .await;
}

#[tokio::test]
async fn jws_rules() {
    guard(async {
        let (_, server) = start().await;
        let signer = Signer256::new();
        let mut raw = Raw::new(&server).await;
        let account_payload = json!({ "termsOfServiceAgreed": true });

        let first_nonce = raw.nonce.clone();
        let body = signer.jws(&first_nonce, &raw.url("/new-acct"), ("jwk", signer.jwk()), &account_payload);
        let created = raw.post("/new-acct", body).await;
        assert_eq!(created.status, 201);
        let kid = created.location.expect("the account url");
        assert_eq!(server.refused(), 0);

        // A nonce used two times.
        let body = signer.jws(&first_nonce, &raw.url("/new-acct"), ("jwk", signer.jwk()), &account_payload);
        let replay = raw.post("/new-acct", body).await;
        assert_eq!(replay.status, 400);
        assert_eq!(replay.body["type"], "urn:ietf:params:acme:error:badNonce");

        // A `url` of another endpoint.
        let body = signer.jws(&raw.nonce, &raw.url("/new-order"), ("jwk", signer.jwk()), &account_payload);
        let wrong_url = raw.post("/new-acct", body).await;
        assert_eq!(wrong_url.status, 400);
        assert_eq!(wrong_url.body["type"], "urn:ietf:params:acme:error:unauthorized");

        // An unknown `kid`.
        let order_payload = json!({ "identifiers": [{ "type": "dns", "value": "a.example" }] });
        let unknown = raw.url("/acct/99");
        let body = signer.jws(&raw.nonce, &raw.url("/new-order"), ("kid", json!(unknown)), &order_payload);
        let no_account = raw.post("/new-order", body).await;
        assert_eq!(no_account.status, 400);
        assert_eq!(no_account.body["type"], "urn:ietf:params:acme:error:accountDoesNotExist");
        assert_eq!(server.refused(), 3);

        // The twin: a normal request after them passes.
        let body = signer.jws(&raw.nonce, &raw.url("/new-order"), ("kid", json!(kid)), &order_payload);
        let order = raw.post("/new-order", body).await;
        assert_eq!(order.status, 201);
        assert_eq!(order.body["status"], "pending");
        assert_eq!(order.body["identifiers"], json!([{ "type": "dns", "value": "a.example" }]));
        assert_eq!(server.refused(), 3);
        assert_eq!(server.accounts(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_bad_signature_is_refused() {
    guard(async {
        let (_, server) = start().await;
        let signer = Signer256::new();
        let mut raw = Raw::new(&server).await;
        let body = signer.jws(&raw.nonce, &raw.url("/new-acct"), ("jwk", signer.jwk()), &json!({}));
        let mut jws: Value = serde_json::from_str(&body).expect("json");
        let mut signature = BASE64URL_NOPAD.decode(jws["signature"].as_str().expect("signature").as_bytes()).expect("b64");
        signature[10] ^= 1;
        jws["signature"] = json!(BASE64URL_NOPAD.encode(&signature));
        let refused = raw.post("/new-acct", jws.to_string()).await;
        assert_eq!(refused.status, 400);
        assert_eq!(refused.body["type"], "urn:ietf:params:acme:error:malformed");
        assert_eq!((server.refused(), server.accounts()), (1, 0));
    })
    .await;
}

#[tokio::test]
async fn a_header_with_jwk_and_kid_is_refused() {
    guard(async {
        let (_, server) = start().await;
        let signer = Signer256::new();
        let mut raw = Raw::new(&server).await;
        let created = raw.post("/new-acct", signer.jws(&raw.nonce, &raw.url("/new-acct"), ("jwk", signer.jwk()), &json!({}))).await;
        assert_eq!(created.status, 201);
        let kid = created.location.expect("the account url");
        let payload = json!({ "identifiers": [{ "type": "dns", "value": "a.example" }] });

        // RFC 8555, section 6.2: the two members are exclusive.
        let both = signer.jws_with(&raw.nonce, &raw.url("/new-order"), &[("kid", json!(kid)), ("jwk", signer.jwk())], &payload);
        let refused = raw.post("/new-order", both).await;
        assert_eq!(refused.status, 400);
        assert_eq!(refused.body["type"], "urn:ietf:params:acme:error:malformed");
        assert_eq!(server.refused(), 1);

        // The twin: the same request with the `kid` only passes.
        let one = signer.jws(&raw.nonce, &raw.url("/new-order"), ("kid", json!(kid)), &payload);
        assert_eq!(raw.post("/new-order", one).await.status, 201);
        assert_eq!(server.refused(), 1);
    })
    .await;
}

/// Runs one TLS-ALPN-01 validation of `name` against a listener that serves `key`. True when the server accepted it.
async fn validates_with(server: &AcmeServer, account: &Account, name: &str, key: impl FnOnce(&[u8]) -> Arc<CertifiedKey>) -> bool {
    let mut order = new_order(account, name).await;
    let answer = key_authorization(&mut order, ChallengeType::TlsAlpn01).await;
    let resolver = CertResolver::new(vec![name.to_owned()]);
    resolver.put_challenge(name, key(answer.digest().as_ref()));
    let (address, _listener) = listen(server_config(resolver).expect("config")).await;
    server.route(name, Some(address), None);
    set_ready(&mut order, ChallengeType::TlsAlpn01).await.is_ok()
}

#[tokio::test]
async fn a_validation_certificate_with_another_key_fails() {
    guard(async {
        let (_, server) = start().await;
        let (account, _) = new_account(&server).await;

        // The certificate is of one key, and the handshake is signed with another: the server does not hold the key.
        let wrong_key = |digest: &[u8]| {
            let own = KeyPair::from_pem(OTHER_KEY_PEM).expect("key");
            let mut params = CertificateParams::new(vec!["a.example".to_owned()]).expect("params");
            params.custom_extensions.push(CustomExtension::new_acme_identifier(digest));
            let cert = params.self_signed(&own).expect("cert");
            let other = KeyPair::from_pem(LEAF_KEY_PEM).expect("key");
            let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(other.serialize_der()));
            let signing = rustls::crypto::ring::sign::any_supported_type(&key_der).expect("a signing key");
            Arc::new(CertifiedKey::new(vec![cert.der().clone()], signing))
        };
        assert!(!validates_with(&server, &account, "a.example", wrong_key).await);
        assert_eq!(server.validations("tls-alpn-01"), (0, 1));

        // The twin: the same certificate with its own key passes.
        assert!(validates_with(&server, &account, "b.example", |digest| challenge_key("b.example", digest)).await);
        assert_eq!(server.validations("tls-alpn-01"), (1, 1));
    })
    .await;
}

#[tokio::test]
async fn a_validation_certificate_that_another_key_signed_fails() {
    guard(async {
        let (_, server) = start().await;
        let (account, _) = new_account(&server).await;

        // The issuer and the subject have the same name, but the signature is of another key: not self-signed.
        let forged = |digest: &[u8]| {
            let mut ca = CertificateParams::default();
            ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            ca.distinguished_name.push(rcgen::DnType::CommonName, "same name");
            let issuer = rcgen::CertifiedIssuer::self_signed(ca, KeyPair::from_pem(OTHER_KEY_PEM).expect("key")).expect("a CA");
            let leaf_key = KeyPair::from_pem(LEAF_KEY_PEM).expect("key");
            let mut params = CertificateParams::new(vec!["a.example".to_owned()]).expect("params");
            params.distinguished_name.push(rcgen::DnType::CommonName, "same name");
            params.custom_extensions.push(CustomExtension::new_acme_identifier(digest));
            let cert = params.signed_by(&leaf_key, &issuer).expect("cert");
            let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
            let signing = rustls::crypto::ring::sign::any_supported_type(&key_der).expect("a signing key");
            Arc::new(CertifiedKey::new(vec![cert.der().clone()], signing))
        };
        assert!(!validates_with(&server, &account, "a.example", forged).await);
        assert_eq!(server.validations("tls-alpn-01"), (0, 1));
    })
    .await;
}

#[tokio::test]
async fn faults_and_life() {
    guard(async {
        let (clock, server) = start().await;
        let (account, _) = new_account(&server).await;

        let mut order = new_order(&account, "a.example").await;
        let answer = key_authorization(&mut order, ChallengeType::TlsAlpn01).await;
        let (address, _listener) = serve_challenge("a.example", answer.digest().as_ref()).await;
        server.route("a.example", Some(address), None);
        set_ready(&mut order, ChallengeType::TlsAlpn01).await.expect("ready");

        server.fail_next(Step::Finalize, 1);
        let fault = order.finalize_csr(&csr_der("a.example")).await.expect_err("the first finalize fails");
        let Error::Api(problem) = fault else { panic!("an ACME problem") };
        assert_eq!(problem.r#type.as_deref(), Some("urn:ietf:params:acme:error:serverInternal"));
        assert_eq!(problem.status, Some(500));
        assert!(server.issued().is_empty());
        order.finalize_csr(&csr_der("a.example")).await.expect("the second finalize passes");
        assert_eq!(server.issued().len(), 1);

        // The life of the next leaf, and its start on the clock of the test.
        server.set_life(Duration::from_secs(10 * 86_400));
        clock.advance(Duration::from_secs(3_600));
        let later = clock.now_ms();
        let mut order = new_order(&account, "b.example").await;
        let answer = key_authorization(&mut order, ChallengeType::TlsAlpn01).await;
        let (address, _listener) = serve_challenge("b.example", answer.digest().as_ref()).await;
        server.route("b.example", Some(address), None);
        set_ready(&mut order, ChallengeType::TlsAlpn01).await.expect("ready");
        order.finalize_csr(&csr_der("b.example")).await.expect("finalize");
        let pem = order.certificate().await.expect("certificate").expect("a chain");
        let (leaf, ca) = split_chain(&pem);
        verifies(&server, &leaf, &ca, "b.example", later);
        assert_eq!(validity(&leaf).expect("validity"), (later, later + 10 * DAY_MS));
        assert_eq!(server.issued()[1].not_after_ms, later + 10 * DAY_MS);
    })
    .await;
}

#[tokio::test]
async fn failed_steps_and_knobs() {
    guard(async {
        let (_, server) = start().await;

        // A failed account, then a held order step.
        server.fail_next(Step::NewAccount, 1);
        let http = TestHttp { client: reqwest_client(server.directory_root()), captured: Captured::default() };
        let failed = Account::builder_with_http(Box::new(http))
            .create(&NewAccount { contact: &[], terms_of_service_agreed: true, only_return_existing: false }, server.directory_url(), None)
            .await;
        assert!(matches!(failed, Err(Error::Api(_))));
        assert_eq!(server.accounts(), 0);
        let (account, _) = new_account(&server).await;

        let hold = server.hold(Step::NewOrder);
        let pending = ferrobase_spawn::spawn({
            let account = account.clone();
            async move { account.new_order(&NewOrder::new(&[Identifier::Dns("a.example".to_owned())])).await.map(|_| ()) }
        });
        hold.reached().await;
        assert!(!pending.is_finished(), "the held request waits");
        hold.release();
        pending.await.expect("the task").expect("the order after the release");

        // A failed validation makes the challenge and the order invalid.
        let mut order = new_order(&account, "b.example").await;
        let answer = key_authorization(&mut order, ChallengeType::TlsAlpn01).await;
        let (address, _listener) = serve_challenge("b.example", answer.digest().as_ref()).await;
        server.route("b.example", Some(address), None);
        server.fail_next(Step::Validation, 1);
        assert!(set_ready(&mut order, ChallengeType::TlsAlpn01).await.is_err());
        assert_eq!(status(&mut order).await, OrderStatus::Invalid);

        // `stay_processing` and `misissue_next`.
        let mut order = new_order(&account, "c.example").await;
        let answer = key_authorization(&mut order, ChallengeType::TlsAlpn01).await;
        let (address, _listener) = serve_challenge("c.example", answer.digest().as_ref()).await;
        server.route("c.example", Some(address), None);
        set_ready(&mut order, ChallengeType::TlsAlpn01).await.expect("ready");
        server.misissue_next();
        server.stay_processing(1);
        let requests = *server.requests().borrow();
        order.finalize_csr(&csr_der("c.example")).await.expect("finalize");
        assert!(*server.requests().borrow() > requests, "the requests are counted");
        assert_eq!(status(&mut order).await, OrderStatus::Processing);
        assert_eq!(status(&mut order).await, OrderStatus::Valid);
        let pem = order.certificate().await.expect("certificate").expect("a chain");
        let (leaf, _) = split_chain(&pem);
        assert!(!covers(&leaf, "c.example").expect("names"), "the leaf is for another name");
        assert!(covers(&leaf, "other.invalid").expect("names"));
        assert_eq!(server.issued()[0].name, "other.invalid");
        server.issued_count().wait_for(|count| *count == 1).await.expect("the count");
    })
    .await;
}
