//! Tests of the owned ACME client and of one order (part 1e-8, Task 5), against the test ACME server: both challenge
//! kinds, the withdrawal of a challenge at each end, the poll on the clock, the rules of the client and the check of the
//! chain.
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use ferrobase_data::{Clock, TestClock};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_tls::TlsError;
use ferrobase_tls::acme::{AcmeConfig, ChallengeKind, Challenges, issue};
use ferrobase_tls::acme_http::{OwnedClient, Roots};
use ferrobase_tls::certified::{covers, parse_chain_and_key};
use ferrobase_tls::listener::{ListenerLimits, TlsListener, server_config};
use ferrobase_tls::resolver::{ACME_TLS_ALPN, CertResolver};
use ferrobase_tls::store::{CertRow, CertStore, MemoryStore};
use ferrobase_tls::test_acme::{AcmeServer, Step};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, KeyUsagePurpose, SanType};
use rustls::ClientConfig;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{DigitallySignedStruct, SignatureScheme};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;

/// Fixed keys of the tests, made once with `openssl genpkey`; they guard nothing.
const LEAF_KEY_PEM: &str = include_str!("fixtures/test-only-leaf.pem");
const OTHER_KEY_PEM: &str = include_str!("fixtures/test-only-other.pem");

const HOUR: Duration = Duration::from_secs(3_600);
const NOW_MS: i64 = 1_700_000_000_000;
/// The deadline of one order: 10 minutes.
const ORDER_MS: i64 = 600_000;

/// Runs `future` and fails the test when it does not end within `HANG_GUARD` (a failure path only).
async fn guard<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the step ended within HANG_GUARD")
}

/// The clock that `issue` gets: the test clock, with a count of the sleeps that the poll enters. A test moves the clock
/// only after the poll sleeps, so the poll never reads `now` after the move and sleeps again (no hang).
struct Counting {
    inner: Arc<TestClock>,
    sleeps: watch::Sender<usize>,
    targets: Mutex<Vec<i64>>,
}

impl Clock for Counting {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn sleep_until(&self, at_ms: i64) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> {
        let sleep = self.inner.sleep_until(at_ms);
        self.targets.lock().unwrap_or_else(PoisonError::into_inner).push(at_ms);
        self.sleeps.send_modify(|count| *count += 1);
        sleep
    }
}

/// Everything that one order needs, with the clock of the test.
struct Fixture {
    clock: Arc<TestClock>,
    server: AcmeServer,
    client: Arc<OwnedClient>,
    store: Arc<MemoryStore>,
    resolver: CertResolver,
    challenges: Challenges,
    counting: Arc<dyn Clock>,
    counted: Arc<Counting>,
    sleeps: watch::Receiver<usize>,
}

impl Fixture {
    async fn new(names: &[&str]) -> Fixture {
        Fixture::skewed(names, 0).await
    }

    /// A fixture whose test ACME server has a clock `skew_ms` ahead of the clock of the order.
    async fn skewed(names: &[&str], skew_ms: i64) -> Fixture {
        let clock = Arc::new(TestClock::at(NOW_MS));
        let server = AcmeServer::start(Arc::new(TestClock::at(NOW_MS + skew_ms))).await;
        // The client has a clock of its own that no test moves, so only the deadline of the order can end an order that a
        // test moves the clock of.
        let client_clock = Arc::new(TestClock::at(NOW_MS));
        let client = Arc::new(OwnedClient::new(&Roots::Only(vec![server.directory_root()]), client_clock).expect("a client"));
        let (sender, sleeps) = watch::channel(0);
        let counted = Arc::new(Counting { inner: clock.clone(), sleeps: sender, targets: Mutex::default() });
        let counting: Arc<dyn Clock> = counted.clone();
        Fixture {
            clock,
            server,
            client,
            store: Arc::new(MemoryStore::default()),
            resolver: CertResolver::new(names.iter().map(|name| (*name).to_owned()).collect()),
            challenges: Challenges::default(),
            counting,
            counted,
            sleeps,
        }
    }

    /// The times that the poll waited for, in order. The first sleep of an order is its deadline of 10 minutes.
    fn targets(&self) -> Vec<i64> {
        let targets = self.counted.targets.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(targets.first(), Some(&(NOW_MS + ORDER_MS)), "the first sleep is the deadline of the order");
        targets.into_iter().skip(1).collect()
    }

    fn config(&self, challenge: ChallengeKind) -> AcmeConfig {
        AcmeConfig { directory: self.server.directory_url(), email: Some("test@example.com".to_owned()), challenge }
    }

    /// Runs one order in its own task, so a test can move the clock while it waits.
    fn spawn(&self, name: &str, challenge: ChallengeKind) -> JoinHandle<Result<CertRow, TlsError>> {
        let name = name.to_owned();
        let config = self.config(challenge);
        let client = self.client.clone();
        let store: Arc<dyn CertStore> = self.store.clone();
        let resolver = self.resolver.clone();
        let challenges = self.challenges.clone();
        let clock = self.counting.clone();
        ferrobase_spawn::spawn(async move { issue(&name, &config, &client, &store, &resolver, &challenges, &clock).await })
    }

    async fn issue(&self, name: &str, challenge: ChallengeKind) -> Result<CertRow, TlsError> {
        guard(self.spawn(name, challenge)).await.expect("the task")
    }

    /// Waits until the poll has entered `count` waits (not counting the deadline of the order).
    async fn sleeping(&self, count: usize) {
        let mut sleeps = self.sleeps.clone();
        guard(sleeps.wait_for(|entered| *entered > count)).await.expect("the count");
    }
}

/// A TLS listener on a loopback port that serves `resolver`. It accepts the handshakes at once (no server is needed).
async fn listen(resolver: &CertResolver) -> (SocketAddr, TlsListener) {
    let tcp = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = tcp.local_addr().expect("the address");
    let config = server_config(resolver.clone()).expect("config");
    (address, TlsListener::new(vec![tcp], config, ListenerLimits { handshake: HOUR, head: HOUR, pending: 16, ..ListenerLimits::serve() }))
}

/// Accepts each certificate: a validation certificate is self-signed and has a critical extension.
#[derive(Debug)]
struct AcceptAll;

impl ServerCertVerifier for AcceptAll {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        ferrobase_tls::provider().signature_verification_algorithms.supported_schemes()
    }
}

/// True when a handshake with SNI `name` and ALPN `acme-tls/1` gets a validation certificate.
async fn validation_answered(address: SocketAddr, name: &str) -> bool {
    let mut config = ClientConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAll))
        .with_no_client_auth();
    config.alpn_protocols = vec![ACME_TLS_ALPN.to_vec()];
    let tcp = TcpStream::connect(address).await.expect("a connection");
    let server_name = ServerName::try_from(name.to_owned()).expect("a name");
    guard(TlsConnector::from(Arc::new(config)).connect(server_name, tcp)).await.is_ok()
}

/// The tokens that the router of HTTP-01 served.
type Served = Arc<Mutex<Vec<String>>>;

#[derive(Clone)]
struct Http01 {
    challenges: Challenges,
    served: Served,
}

async fn answer(State(state): State<Http01>, Path(token): Path<String>) -> impl IntoResponse {
    state.served.lock().unwrap_or_else(PoisonError::into_inner).push(token.clone());
    match state.challenges.answer(&token) {
        Some(answer) => (StatusCode::OK, [(header::CONTENT_TYPE, "text/plain")], answer).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A router of HTTP-01 on a loopback port, as the binary has one.
async fn http01(challenges: &Challenges) -> (SocketAddr, Served, JoinHandle<()>) {
    let served = Served::default();
    let router = Router::new()
        .route("/.well-known/acme-challenge/{token}", get(answer))
        .with_state(Http01 { challenges: challenges.clone(), served: served.clone() });
    let tcp = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = tcp.local_addr().expect("the address");
    let task = ferrobase_spawn::spawn(async move {
        let _ = axum::serve(tcp, router).await;
    });
    (address, served, task)
}

fn the_chain_names(row: &CertRow, name: &str) {
    assert_eq!(row.name, name);
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(row.key_der.to_vec()));
    // The parse checks that the key matches the leaf.
    parse_chain_and_key(row.chain_pem.as_bytes(), key).expect("a chain with its key");
    let leaf = CertificateDer::pem_slice_iter(row.chain_pem.as_bytes()).next().expect("a leaf").expect("a PEM");
    assert!(covers(&leaf, name).expect("names"), "the leaf names the order");
}

// ---- O1 ----

#[tokio::test]
async fn o1_issue_with_tls_alpn_01() {
    let fixture = Fixture::new(&["a.example", "b.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);
    fixture.server.route("b.example", Some(address), None);

    let row = fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("a row");
    the_chain_names(&row, "a.example");
    assert_eq!(row.not_after_ms, fixture.server.issued()[0].not_after_ms);
    assert_eq!(fixture.server.validations("tls-alpn-01"), (1, 0), "the challenge was live while the server checked it");
    assert_eq!(fixture.store.saves(), 0, "the row is given, not stored");
    assert_eq!((fixture.server.accounts(), fixture.store.accounts()), (1, 1), "the account is made and stored");
    assert!(!validation_answered(address, "a.example").await, "the challenge is withdrawn");

    let row = fixture.issue("b.example", ChallengeKind::TlsAlpn01).await.expect("a second row");
    the_chain_names(&row, "b.example");
    assert_eq!(fixture.server.accounts(), 1, "the second order reuses the stored account");
    assert_eq!(fixture.server.validations("tls-alpn-01"), (2, 0));
    assert!(!validation_answered(address, "b.example").await, "the challenge is withdrawn");
    assert_eq!(fixture.server.refused(), 0);
}

/// A stored account that the service no longer knows (a staging reset, a deactivated account) is replaced once, in the
/// same order: the order passes, the stored credentials are new, and the server made a second account. With the account
/// still known, no second account is made (O1).
#[tokio::test]
async fn o1_an_account_that_the_service_forgot_is_made_again() {
    let fixture = Fixture::new(&["a.example", "b.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);
    fixture.server.route("b.example", Some(address), None);
    let directory = fixture.server.directory_url();

    fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("a row");
    let old = fixture.store.account(&directory).expect("a read").expect("an account");
    fixture.server.forget_accounts();

    fixture.issue("b.example", ChallengeKind::TlsAlpn01).await.expect("the order passes with a new account");
    assert_eq!(fixture.server.accounts(), 2, "one new account");
    assert_eq!(fixture.store.accounts(), 1, "the stored account is replaced, not added");
    let new = fixture.store.account(&directory).expect("a read").expect("an account");
    assert_ne!(*old, *new, "the credentials are new");
    assert_eq!(fixture.server.refused(), 1, "one request named the forgotten account");

    fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("the next order reuses the new account");
    assert_eq!(fixture.server.accounts(), 2);
}

/// A generic `unauthorized` on a new order is not a lost account: the order fails as before, with no new account and the
/// stored account unchanged. The twin (`accountDoesNotExist`, above) makes a new one.
#[tokio::test]
async fn o1_an_unauthorized_order_does_not_make_a_new_account() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);
    let directory = fixture.server.directory_url();
    fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("a row");
    let old = fixture.store.account(&directory).expect("a read").expect("an account");

    fixture.server.unauthorize_next_orders(1);
    let error = fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect_err("the order fails");
    assert_eq!(error, TlsError::Acme("acme_problem"));
    assert_eq!(fixture.server.accounts(), 1, "no new account");
    assert_eq!(*fixture.store.account(&directory).expect("a read").expect("an account"), *old, "the stored account stays");
}

// ---- O2 ----

#[tokio::test]
async fn o2_issue_with_http_01() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, served, _task) = http01(&fixture.challenges).await;
    fixture.server.route("a.example", None, Some(address));

    let row = fixture.issue("a.example", ChallengeKind::Http01).await.expect("a row");
    the_chain_names(&row, "a.example");
    assert_eq!(fixture.server.validations("http-01"), (1, 0), "the answer was live while the server checked it");
    let served = served.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(!served.is_empty(), "the router was asked for the token");
    for token in &served {
        assert_eq!(fixture.challenges.answer(token), None, "the answer is withdrawn");
    }
}

// ---- O3 ----

#[tokio::test]
async fn o3_a_failed_validation_is_invalid() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);

    fixture.server.fail_next(Step::Validation, 1);
    assert_eq!(fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.unwrap_err(), TlsError::AcmeInvalid);
    assert!(!validation_answered(address, "a.example").await, "the challenge is withdrawn at the error");

    // The twin: the same order passes without the fault.
    let row = fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("a row");
    the_chain_names(&row, "a.example");
}

#[tokio::test]
async fn o3_an_error_after_an_http_validation_withdraws_the_answer() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, served, _task) = http01(&fixture.challenges).await;
    fixture.server.route("a.example", None, Some(address));

    // A failed finalize is an error after the validation, so the answer was live and the error ends the order.
    fixture.server.fail_next(Step::Finalize, 1);
    assert_eq!(fixture.issue("a.example", ChallengeKind::Http01).await.unwrap_err(), TlsError::Acme("acme_problem"));
    let tokens = served.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(!tokens.is_empty(), "the server validated, so the answer was live");
    for token in &tokens {
        assert_eq!(fixture.challenges.answer(token), None, "the answer is withdrawn at the error");
    }

    // The twin: the same order passes without the fault.
    let row = fixture.issue("a.example", ChallengeKind::Http01).await.expect("a row");
    the_chain_names(&row, "a.example");
}

// ---- O4 ----

#[tokio::test]
async fn o4_the_poll_waits_on_the_clock() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);
    fixture.server.stay_processing(1);

    let order = fixture.spawn("a.example", ChallengeKind::TlsAlpn01);
    fixture.sleeping(1).await;
    assert!(!order.is_finished(), "the order waits for the clock, not for the wall");
    assert_eq!(fixture.server.issued_count().borrow().to_owned(), 1, "the server had finalized");
    fixture.clock.advance(Duration::from_secs(1));
    let row = guard(order).await.expect("the task").expect("a row");
    the_chain_names(&row, "a.example");
    assert_eq!(fixture.targets(), [NOW_MS + 1_000], "one wait");
}

#[tokio::test]
async fn o4_the_wait_doubles_and_the_order_ends_after_ten_minutes() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);
    fixture.server.stay_processing(u32::MAX);

    let order = fixture.spawn("a.example", ChallengeKind::TlsAlpn01);
    fixture.sleeping(1).await;
    fixture.clock.advance(Duration::from_secs(1));
    fixture.sleeping(2).await;
    fixture.clock.advance(Duration::from_secs(2));
    fixture.sleeping(3).await;
    assert!(!order.is_finished(), "an order that stays processing waits");
    assert_eq!(fixture.targets(), [NOW_MS + 1_000, NOW_MS + 3_000, NOW_MS + 7_000], "1 s, then 2 s, then 4 s");
    fixture.clock.advance(Duration::from_secs(10 * 60));
    assert_eq!(guard(order).await.expect("the task").unwrap_err(), TlsError::AcmeTimeout);
    assert!(!validation_answered(address, "a.example").await, "the challenge is withdrawn");
}

// ---- O5 ----

/// A server of ours over TLS, with a certificate of our own CA: it answers what a test needs and counts the requests of
/// `/target`.
struct Fake {
    address: SocketAddr,
    root: CertificateDer<'static>,
    target: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fake {
    async fn start() -> Fake {
        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        ca.distinguished_name.push(DnType::CommonName, "fake ACME root");
        ca.not_before = rcgen::date_time_ymd(1970, 1, 1);
        let issuer = CertifiedIssuer::self_signed(ca, KeyPair::from_pem(OTHER_KEY_PEM).expect("key")).expect("a CA");
        let key = KeyPair::from_pem(LEAF_KEY_PEM).expect("key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
        params.subject_alt_names = vec![SanType::IpAddress(std::net::Ipv4Addr::LOCALHOST.into())];
        let leaf = params.signed_by(&key, &issuer).expect("a leaf");
        let chain = format!("{}{}", leaf.pem(), issuer.pem());
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let certified = parse_chain_and_key(chain.as_bytes(), key_der).expect("certified");
        let resolver = CertResolver::single(vec!["127.0.0.1".to_owned()], certified);

        let target = Arc::new(AtomicUsize::new(0));
        let counted = target.clone();
        let router = Router::new()
            .route("/big", get(|| async { vec![b' '; 2 << 20] }))
            .route("/redirect", get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/target")]) }))
            .route(
                "/target",
                get(move || {
                    let counted = counted.clone();
                    async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        StatusCode::OK
                    }
                }),
            );
        let (address, listener) = listen(&resolver).await;
        let task = ferrobase_spawn::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Fake { address, root: issuer.der().clone(), target, task }
    }

    fn client(&self) -> Arc<OwnedClient> {
        Arc::new(OwnedClient::new(&Roots::Only(vec![self.root.clone()]), Arc::new(TestClock::at(NOW_MS))).expect("a client"))
    }

    fn url(&self, path: &str) -> String {
        format!("https://127.0.0.1:{}{path}", self.address.port())
    }
}

/// One order against `directory` with `client`, which must fail before any order exists.
async fn failing_order(fixture: &Fixture, client: &Arc<OwnedClient>, directory: String) -> TlsError {
    let config = AcmeConfig { directory, email: None, challenge: ChallengeKind::TlsAlpn01 };
    let store: Arc<dyn CertStore> = fixture.store.clone();
    guard(issue("a.example", &config, client, &store, &fixture.resolver, &fixture.challenges, &fixture.counting))
        .await
        .expect_err("the order fails")
}

/// No text of an error holds a URL, an address, a port or a token.
fn assert_plain(error: &TlsError, markers: &[&str]) {
    let text = format!("{error} {error:?} {}", error.code());
    for marker in markers {
        assert!(!text.contains(marker), "the error shows {marker}");
    }
}

#[tokio::test]
async fn o5_a_directory_url_that_is_not_https_is_refused_with_no_request() {
    let fixture = Fixture::new(&["a.example"]).await;
    let plain = fixture.server.directory_url().replacen("https://", "http://", 1);
    let before = *fixture.server.requests().borrow();
    let error = failing_order(&fixture, &fixture.client, plain).await;
    assert_eq!(error, TlsError::AcmeUrl);
    assert_eq!(*fixture.server.requests().borrow(), before, "no request was sent");
    assert_plain(&error, &["127.0.0.1", "directory"]);
    // The twin: the https URL of the same server passes.
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);
    fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("a row");
}

#[tokio::test]
async fn o5_a_long_answer_is_refused() {
    let fixture = Fixture::new(&["a.example"]).await;
    let fake = Fake::start().await;
    let error = failing_order(&fixture, &fake.client(), fake.url("/big")).await;
    assert_eq!(error, TlsError::AcmeAnswer);
    assert_plain(&error, &["127.0.0.1", &fake.address.port().to_string(), "big"]);
}

#[tokio::test]
async fn o5_a_redirect_is_not_followed() {
    let fixture = Fixture::new(&["a.example"]).await;
    let fake = Fake::start().await;
    let error = failing_order(&fixture, &fake.client(), fake.url("/redirect")).await;
    assert_eq!(error, TlsError::AcmeStatus(302));
    assert_eq!(fake.target.load(Ordering::SeqCst), 0, "the target got no request");
    assert_plain(&error, &["127.0.0.1", &fake.address.port().to_string(), "target"]);
}

#[tokio::test]
async fn o5_a_root_of_another_ca_fails_the_connection() {
    let fixture = Fixture::new(&["a.example"]).await;
    // The server is the test ACME server, and the client trusts only its issuing root (not the root of the directory).
    let other = Arc::new(OwnedClient::new(&Roots::Only(vec![fixture.server.issuing_root()]), fixture.clock.clone()).expect("a client"));
    let error = failing_order(&fixture, &other, fixture.server.directory_url()).await;
    assert!(matches!(error, TlsError::AcmeNetwork | TlsError::AcmeConnect), "{}", error.code());
    assert_eq!(*fixture.server.requests().borrow(), 0, "no request reached the handler");
    let port = fixture.server.directory_url().split(':').nth(2).and_then(|rest| rest.split('/').next()).map(str::to_owned);
    assert_plain(&error, &["127.0.0.1", &port.expect("a port")]);
}

// ---- O6 ----

#[tokio::test]
async fn o6_a_bad_chain_is_refused() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);

    fixture.server.misissue_next();
    assert_eq!(fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.unwrap_err(), TlsError::BadChain);
    assert_eq!(fixture.store.saves(), 0, "nothing is stored");

    // The twin: the same order with a chain for its name passes.
    let row = fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("a row");
    the_chain_names(&row, "a.example");
}

#[tokio::test]
async fn o6_a_chain_that_has_ended_is_refused() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);

    // A life of one second is past at the clock of the order only when the clock moves; the leaf starts at the clock.
    fixture.server.set_life(Duration::ZERO);
    assert_eq!(fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.unwrap_err(), TlsError::BadChain);
}

// ---- the deadline of the whole order ----

#[tokio::test]
async fn o7_a_held_finalize_ends_at_the_deadline_of_the_order() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);

    let hold = fixture.server.hold(Step::Finalize);
    let order = fixture.spawn("a.example", ChallengeKind::TlsAlpn01);
    guard(hold.reached()).await;
    assert!(!order.is_finished(), "the order waits for the service");
    fixture.clock.advance(Duration::from_millis(ORDER_MS.unsigned_abs()));
    assert_eq!(guard(order).await.expect("the task").unwrap_err(), TlsError::AcmeTimeout);
    hold.release();
}

#[tokio::test]
async fn o7_a_held_authorization_ends_at_the_deadline_of_the_order() {
    let fixture = Fixture::new(&["a.example"]).await;
    let hold = fixture.server.hold(Step::Authorization);
    let order = fixture.spawn("a.example", ChallengeKind::TlsAlpn01);
    guard(hold.reached()).await;
    assert!(!order.is_finished(), "the order waits for the service");
    fixture.clock.advance(Duration::from_millis(ORDER_MS.unsigned_abs()));
    assert_eq!(guard(order).await.expect("the task").unwrap_err(), TlsError::AcmeTimeout);
    hold.release();
}

#[tokio::test]
async fn o7_a_held_validation_ends_at_the_deadline_and_withdraws_the_challenge() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);

    let hold = fixture.server.hold(Step::Validation);
    let order = fixture.spawn("a.example", ChallengeKind::TlsAlpn01);
    guard(hold.reached()).await;
    assert!(validation_answered(address, "a.example").await, "the challenge is live while the service waits");
    fixture.clock.advance(Duration::from_millis(ORDER_MS.unsigned_abs()));
    assert_eq!(guard(order).await.expect("the task").unwrap_err(), TlsError::AcmeTimeout);
    assert!(!validation_answered(address, "a.example").await, "the challenge is withdrawn at the timeout");
    hold.release();
}

#[tokio::test]
async fn o7_an_order_with_two_authorizations_is_refused() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);

    fixture.server.two_authorizations_next();
    assert_eq!(fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.unwrap_err(), TlsError::Acme("acme_authorizations"));
    assert!(!validation_answered(address, "a.example").await, "no challenge was put");
    assert_eq!(fixture.server.validations("tls-alpn-01"), (0, 0));

    // The twin: an order with one authorization passes.
    fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("a row");
}

// ---- the origin of each URL ----

/// The base (`https://127.0.0.1:<port>`) of a test server.
fn base_of(server: &AcmeServer) -> String {
    server.directory_url().trim_end_matches("/directory").to_owned()
}

#[tokio::test]
async fn o8_a_url_of_another_origin_is_refused_with_no_request() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);
    let other = AcmeServer::start(fixture.clock.clone()).await;

    // Another port of the same host, another host name of the same port, and a URL that is not https.
    let own = base_of(&fixture.server);
    let port = own.rsplit(':').next().expect("a port").to_owned();
    let foreign = [base_of(&other), format!("https://localhost:{port}"), own.replacen("https://", "http://", 1)];
    for base in &foreign {
        fixture.server.name_urls_on(Some(base));
        let error = fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.unwrap_err();
        assert_eq!(error, TlsError::AcmeUrl);
        assert_plain(&error, &["127.0.0.1", "localhost", &port]);
    }
    assert_eq!(*other.requests().borrow(), 0, "the other server got no request");
    assert!(!validation_answered(address, "a.example").await, "no challenge was put");

    // The twin: the URLs of the origin of the directory pass.
    fixture.server.name_urls_on(None);
    fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("a row");
}

// ---- the start of the validity ----

#[tokio::test]
async fn o9_a_leaf_that_is_not_yet_valid_is_refused() {
    // The service is an hour ahead of the clock of the order.
    let fixture = Fixture::skewed(&["a.example"], 3_600_000).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);
    assert_eq!(fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.unwrap_err(), TlsError::BadChain);

    // The twin: a small difference of the clocks passes.
    let fixture = Fixture::skewed(&["a.example"], 30_000).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);
    fixture.issue("a.example", ChallengeKind::TlsAlpn01).await.expect("a row");
}

// ---- a drop of the future ----

#[tokio::test]
async fn o10_a_dropped_order_withdraws_its_challenge() {
    let fixture = Fixture::new(&["a.example"]).await;
    let (address, _listener) = listen(&fixture.resolver).await;
    fixture.server.route("a.example", Some(address), None);

    let hold = fixture.server.hold(Step::Validation);
    let order = fixture.spawn("a.example", ChallengeKind::TlsAlpn01);
    guard(hold.reached()).await;
    assert!(validation_answered(address, "a.example").await, "the challenge is live while the service waits");
    order.abort();
    assert!(order.await.expect_err("the task was aborted").is_cancelled());
    assert!(!validation_answered(address, "a.example").await, "the challenge is withdrawn at the drop");
    hold.release();
}
