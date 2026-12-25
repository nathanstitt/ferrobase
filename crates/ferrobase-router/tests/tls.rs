//! The TLS of the web front (plan 9-3, Task 4: T1-T10; rulings 3 to 8; checklist 13, 16, 25, 31, 36).
//!
//! The front runs in the test's process over the `World` of `tests/front.rs` (the `Lifecycle` of `Privileged::Direct`
//! and the fake shards). The TLS service runs on its own `TestClock`: the 5 minutes of the files check move on it. The
//! ACME mode orders from the test ACME server of `ferrobase-tls`, which validates on the loopback ports of the test
//! (TLS-ALPN-01 on the TLS port of the front, HTTP-01 on the port of `httpBind`). A client is a TLS client on loopback
//! that accepts each certificate and reads the leaf; the pairs of the files mode are self-signed leaves of the fixed
//! keys of `ferrobase-tls` (no random input).
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. The handshake limit of T6 runs on
//! a test clock of its own (the listener takes the timer), so no test pauses tokio's clock while a kernel socket is in
//! use. Each refusal has a twin that passes.
use std::{collections::BTreeSet, net::SocketAddr, os::unix::fs::PermissionsExt as _, path::PathBuf, sync::Arc, time::Duration};

use ferrobase_router::{
    admin::{Admin, AdminHooks, AdminOp, HookFuture, OpFuture},
    front::Front,
    hostnames::HostTable,
    settings::RouterSettings,
    store::{OrgChange, OrgRow, OrgStatus, Store},
    tls::{HSTS, OWNER, RouterTls, RouterTlsError, TlsHooks, serve_http01},
    tls_store::RouterCertStore,
};
use ferrobase_sync::test_support::TestClock;
use ferrobase_testlog::Capturing;
use ferrobase_tls::{
    TlsError,
    acme_http::Roots,
    conn_cap::ConnCap,
    store::{CertRow, CertStore, NameRow},
    test_acme::AcmeServer,
};
use rustls::{
    ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject as _};
use serde_json::json;
use tokio::{
    io::AsyncReadExt as _,
    net::{TcpListener, TcpStream},
    sync::watch,
};
use tokio_rustls::{TlsConnector, client::TlsStream};
use zeroize::Zeroizing;

use crate::{
    common::private_dir,
    front::{Answer, World, exchange_on, get, guarded},
};

/// The base domain of `World`.
const BASE: &str = "example.test";

/// The time of the clock of the TLS service at the start of a test.
pub(crate) const NOW_MS: i64 = 1_700_000_000_000;

const DAY_SECONDS: i64 = 86_400;

/// The time between two checks of the files (`ferrobase_tls::service::FILES_CHECK_MS`).
const CHECK: Duration = Duration::from_secs(5 * 60);

/// The handshake limit of ruling 8, written here and not taken from the router, so a change of the router's value fails.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// Fixed keys of the tests of `ferrobase-tls`, made once with `openssl genpkey`; they guard nothing.
pub(crate) const LEAF_KEY_PEM: &str = include_str!("../../ferrobase-tls/tests/fixtures/test-only-leaf.pem");
/// A second fixed key: the key of another certificate.
const OTHER_KEY_PEM: &str = include_str!("../../ferrobase-tls/tests/fixtures/test-only-other.pem");

/// A self-signed chain (PEM) of `key_pem` for `names`, valid from one day before [`NOW_MS`] to 89 days after it. The
/// serial tells two leaves of the same key apart.
pub(crate) fn self_signed(names: &[&str], serial: u64, key_pem: &str) -> String {
    let key = rcgen::KeyPair::from_pem(key_pem).expect("a fixed key");
    let mut params = rcgen::CertificateParams::new(names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>()).expect("params");
    let at = |days: i64| time::OffsetDateTime::from_unix_timestamp(NOW_MS / 1000 + days * DAY_SECONDS).expect("a time");
    params.not_before = at(-1);
    params.not_after = at(89);
    params.serial_number = Some(rcgen::SerialNumber::from(serial));
    params.self_signed(&key).expect("a certificate").pem()
}

/// The DER of the leaf of `chain`.
pub(crate) fn leaf_of(chain: &str) -> Vec<u8> {
    CertificateDer::pem_slice_iter(chain.as_bytes()).next().expect("a leaf").expect("a PEM").as_ref().to_vec()
}

/// The pair of the files mode in a private directory: the chain is 0644, the key 0600 (the rules of ruling 3).
pub(crate) struct Files {
    _dir: tempfile::TempDir,
    cert: PathBuf,
    key: PathBuf,
}

impl Files {
    pub(crate) fn new() -> Files {
        let dir = private_dir();
        let (cert, key) = (dir.path().join("chain.pem"), dir.path().join("key.pem"));
        Files { _dir: dir, cert, key }
    }

    /// Writes the chain `chain` and the key `key`.
    pub(crate) fn write(&self, chain: &str, key: &str) {
        std::fs::write(&self.cert, chain).unwrap();
        std::fs::set_permissions(&self.cert, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&self.key, key).unwrap();
        std::fs::set_permissions(&self.key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// The table `[router.tls]` of the files mode.
    pub(crate) fn lines(&self) -> String {
        format!("[router.tls]\nmode = \"files\"\ncertFile = \"{}\"\nkeyFile = \"{}\"\n", self.cert.display(), self.key.display())
    }
}

/// A chain of the fixed leaf key that covers the apex and the wildcard of the base domain.
pub(crate) fn good_chain(serial: u64) -> String {
    self_signed(&[BASE, "*.example.test"], serial, LEAF_KEY_PEM)
}

/// The test ACME server on the clock of the TLS service, and the roots that trust its directory.
pub(crate) struct Acme {
    pub(crate) server: AcmeServer,
    pub(crate) roots: Roots,
}

impl Acme {
    pub(crate) async fn start(clock: &TestClock) -> Acme {
        let server = AcmeServer::start(Arc::new(clock.clone())).await;
        let roots = Roots::Only(vec![server.directory_root()]);
        Acme { server, roots }
    }

    /// The table `[router.tls]` of the ACME mode of this server, with the more lines `extra`.
    pub(crate) fn lines(&self, extra: &str) -> String {
        format!("[router.tls]\nmode = \"acme\"\ndirectory = \"{}\"\n{extra}", self.server.directory_url())
    }

    /// The validations of each of `names` connect to the TLS port `address`.
    fn route_tls(&self, names: &[&str], address: SocketAddr) {
        for name in names {
            self.server.route(name, Some(address), None);
        }
    }

    /// Waits until `n` leaves are issued.
    async fn issued_at_least(&self, n: usize) {
        let mut count = self.server.issued_count();
        guarded(count.wait_for(|count| *count >= n)).await.unwrap();
    }

    /// The names of each issued leaf, in order of the names.
    fn issued_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.server.issued().into_iter().map(|issued| issued.name).collect();
        names.sort();
        names
    }

    /// The count of requests that the server got.
    fn requests(&self) -> u64 {
        *self.server.requests().borrow()
    }
}

/// A TLS front of the router on a loopback port; the drop stops its accept.
struct TlsFront {
    tls: Arc<RouterTls>,
    settings: Arc<RouterSettings>,
    address: SocketAddr,
    /// The count of handshakes that started on the listener.
    started: watch::Receiver<usize>,
    /// The cap of the listener.
    cap: ConnCap,
    /// The clock of the handshake limit of the listener; only T6 moves it.
    handshake_clock: TestClock,
    front: Front,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TlsFront {
    fn drop(&mut self) {
        self.front.stop();
        self.task.abort();
    }
}

/// A loopback TCP listener on a port that the system picks.
async fn bind() -> (TcpListener, SocketAddr) {
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = tcp.local_addr().unwrap();
    (tcp, address)
}

/// The settings of `world` with the more lines `router` (for example a `[router.tls]` table) and `http` of
/// `[router.http]`.
fn settings(world: &World, router: &str, http: &str) -> RouterSettings {
    world.settings_with(router, http).unwrap()
}

/// Starts the TLS of `settings` over the store of `world` on `clock`, and the front on `tcp` with its listener.
async fn start_front(
    world: &World,
    settings: RouterSettings,
    clock: &TestClock,
    roots: &Roots,
    tcp: TcpListener,
) -> Result<TlsFront, RouterTlsError> {
    let tls = Arc::new(RouterTls::start(&settings, &world.store, Arc::new(clock.clone()), roots).await?.expect("TLS is on"));
    Ok(front_over(world, settings, tls, tcp))
}

/// The front on `tcp` with the listener of `tls`.
fn front_over(world: &World, settings: RouterSettings, tls: Arc<RouterTls>, tcp: TcpListener) -> TlsFront {
    let address = tcp.local_addr().unwrap();
    let handshake_clock = TestClock::at(NOW_MS);
    let listener = tls.listener(tcp, &settings, Arc::new(handshake_clock.clone()));
    let (started, cap) = (listener.started_watch(), listener.cap());
    let settings = Arc::new(settings);
    let front = Front::new(world.lifecycle.clone(), Arc::clone(&settings), Arc::clone(&world.timer));
    let serving = front.clone();
    let task = ferrobase_spawn::spawn(async move { serving.serve_tls(listener).await });
    TlsFront { tls, settings, address, started, cap, handshake_clock, front, task }
}

/// Accepts each certificate: the test reads the leaf and checks it itself.
#[derive(Debug)]
pub(crate) struct AcceptAll;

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

/// A TLS handshake on `tcp` with the server name `sni` (none for `None`) and the ALPN list `alpn`. Gives the stream and
/// the DER of the leaf; `None` when the handshake fails.
async fn handshake(tcp: TcpStream, sni: Option<&str>, alpn: &[&[u8]]) -> Option<(TlsStream<TcpStream>, Vec<u8>)> {
    let mut config = ClientConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAll))
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    let server_name = match sni {
        Some(name) => ServerName::try_from(name.to_owned()).expect("a name"),
        // A client sends no server name for an address.
        None => ServerName::IpAddress(tcp.peer_addr().expect("a peer").ip().into()),
    };
    let stream = guarded(TlsConnector::from(Arc::new(config)).connect(server_name, tcp)).await.ok()?;
    let leaf = stream.get_ref().1.peer_certificates()?.first()?.as_ref().to_vec();
    Some((stream, leaf))
}

/// The leaf that a handshake with `sni` and `alpn` gets from `address`; `None` when the handshake fails.
async fn try_leaf(address: SocketAddr, sni: Option<&str>, alpn: &[&[u8]]) -> Option<Vec<u8>> {
    Some(handshake(TcpStream::connect(address).await.unwrap(), sni, alpn).await?.1)
}

/// The leaf of a handshake with the ALPN `http/1.1`.
async fn leaf(address: SocketAddr, sni: Option<&str>) -> Option<Vec<u8>> {
    try_leaf(address, sni, &[b"http/1.1"]).await
}

/// Sends `request` over TLS with the server name `sni` and gives the answer.
async fn https(address: SocketAddr, sni: &str, request: &[u8]) -> Answer {
    let tcp = TcpStream::connect(address).await.unwrap();
    let (stream, _) = handshake(tcp, Some(sni), &[b"http/1.1"]).await.expect("a handshake");
    Answer::parse(exchange_on(stream, request).await)
}

/// Sends `request` over plain TCP and gives the answer.
async fn plain(address: SocketAddr, request: &[u8]) -> Answer {
    Answer::parse(exchange_on(TcpStream::connect(address).await.unwrap(), request).await)
}

/// The hooks of the admin ops of the tests: a create gives an empty owner, each other hook does nothing. [`TlsHooks`]
/// over them adds the TLS names, as `serve` does over `OrgOps`.
struct TestHooks;

impl AdminHooks for TestHooks {
    fn on_suspend<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_delete<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_purge<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_plan_now<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_create<'a>(&'a self, _org: &'a OrgRow, _owner_email: &'a str) -> OpFuture<'a> {
        Box::pin(std::future::ready(Ok(json!({}))))
    }
}

/// The admin ops over the store of `world`, with the TLS names of `tls`.
async fn admin(world: &World, settings: &RouterSettings, tls: &Arc<RouterTls>) -> Admin {
    let hooks = Arc::new(TlsHooks::new(Arc::new(TestHooks), Arc::clone(tls)));
    Admin::start(world.store.clone(), settings, hooks, Arc::clone(&world.timer)).await.unwrap()
}

/// `org create <slug>` of the plan `shared` and the app `one`.
async fn create(admin: &Admin, slug: &str) {
    let op = AdminOp::OrgCreate { slug: slug.into(), plan: "shared".into(), app: "one".into(), owner_email: "owner@example.test".into() };
    admin.run(op).await.unwrap();
}

/// The names of the rows of `tls_names` of `store`.
fn stored_names(store: &Store) -> BTreeSet<String> {
    RouterCertStore::new(store.clone()).names().unwrap().into_iter().map(|row| row.name).collect()
}

/// The set of `list`.
fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

/// The names of the rows of `certs` of `store`.
fn stored_certs(store: &Store) -> BTreeSet<String> {
    RouterCertStore::new(store.clone()).load().unwrap().0.into_iter().map(|row| row.name).collect()
}

/// Waits until `n` renewal tasks of `tls` sleep (each one decided not to order now).
async fn renewals_sleep(tls: &RouterTls, n: usize) {
    let mut waiting = tls.tls.renewals_waiting();
    guarded(waiting.wait_for(|count| *count >= n)).await.unwrap();
}

// ---------------------------------------------------------------------------------------------------------------------

/// T1 (rulings 3 and 7): files mode. A client with the server name `a.<base>`, `www.<base>`, `<base>` or none gets the
/// leaf of the files; a name of two labels below the base, a foreign name and a validation hello get none. The request
/// reaches org `a` with `X-Forwarded-Proto: https` and `X-Forwarded-For` = the TCP peer, also when the client sends its
/// own.
#[tokio::test]
async fn t1_files_mode_serves_the_pair() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let files = Files::new();
    let chain = good_chain(1);
    files.write(&chain, LEAF_KEY_PEM);
    let clock = TestClock::at(NOW_MS);
    let (tcp, _) = bind().await;
    let front = start_front(&world, settings(&world, &files.lines(), ""), &clock, &Roots::System, tcp).await.unwrap();
    for sni in [Some("a.example.test"), Some("www.example.test"), Some(BASE), Some("A.Example.Test"), None] {
        assert_eq!(leaf(front.address, sni).await, Some(leaf_of(&chain)), "{sni:?}");
    }
    for sni in ["a.b.example.test", "evil.example", "example.test.evil", "xexample.test"] {
        assert_eq!(leaf(front.address, Some(sni)).await, None, "{sni}");
    }
    assert_eq!(try_leaf(front.address, Some("a.example.test"), &[b"acme-tls/1"]).await, None, "no validation in files mode");

    let spoofed = "X-Forwarded-For: 198.51.100.7\r\nX-Forwarded-Proto: http\r\nForwarded: for=198.51.100.7;proto=http\r\n";
    let answer = https(front.address, "a.example.test", &get("a.example.test", "/x", spoofed)).await;
    let echo = answer.echo();
    assert_eq!(echo.values("ferrobase-org"), ["a"]);
    assert_eq!(echo.values("x-forwarded-proto"), ["https"]);
    assert_eq!(echo.values("x-forwarded-for"), ["127.0.0.1"]);
    assert!(echo.values("forwarded").is_empty());
    front.tls.end().await;
}

/// T2 (ruling 3, checklist 31): a pair that does not cover `<base>` or `x.<base>` stops the start; the twin of T1 covers
/// both.
#[tokio::test]
async fn t2_files_pair_that_does_not_cover_the_base_is_a_start_error() {
    let world = World::start().await;
    let files = Files::new();
    let clock = TestClock::at(NOW_MS);
    for (names, missing) in [(&["*.example.test"][..], BASE), (&[BASE][..], "x.example.test"), (&["a.other.test"][..], BASE)] {
        files.write(&self_signed(names, 1, LEAF_KEY_PEM), LEAF_KEY_PEM);
        let settings = settings(&world, &files.lines(), "");
        let error = RouterTls::start(&settings, &world.store, Arc::new(clock.clone()), &Roots::System).await.unwrap_err();
        assert!(matches!(&error, RouterTlsError::Tls(TlsError::NotNamed(name)) if name == missing), "{names:?}: {error:?}");
    }
    // A key that is open to the group is refused by the rule of the core, with the path and no content.
    files.write(&good_chain(1), LEAF_KEY_PEM);
    std::fs::set_permissions(&files.key, std::fs::Permissions::from_mode(0o640)).unwrap();
    let settings = settings(&world, &files.lines(), "");
    let error = RouterTls::start(&settings, &world.store, Arc::new(clock.clone()), &Roots::System).await.unwrap_err();
    let text = error.to_string();
    assert!(text.contains(&files.key.display().to_string()) && !text.contains("PRIVATE KEY"), "{text}");
    // The twin: the same pair with the key 0600 starts.
    std::fs::set_permissions(&files.key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let started = RouterTls::start(&settings, &world.store, Arc::new(clock.clone()), &Roots::System).await.unwrap().unwrap();
    started.end().await;
}

/// T3 (ruling 3): a new pair on disk is served after the check of 5 minutes on the clock; a bad new pair keeps the old
/// one with one line for the fault, also at the next check.
#[tokio::test]
async fn t3_files_reload() {
    let log = Capturing::start();
    let world = World::start().await;
    let files = Files::new();
    let first = good_chain(1);
    files.write(&first, LEAF_KEY_PEM);
    let clock = TestClock::at(NOW_MS);
    let (tcp, _) = bind().await;
    let front = start_front(&world, settings(&world, &files.lines(), ""), &clock, &Roots::System, tcp).await.unwrap();
    let mut checks = front.tls.tls.files_checks();
    assert_eq!(leaf(front.address, Some("a.example.test")).await, Some(leaf_of(&first)));

    let second = good_chain(2);
    files.write(&second, LEAF_KEY_PEM);
    clock.advance(CHECK);
    guarded(checks.wait_for(|count| *count >= 1)).await.unwrap();
    assert_eq!(leaf(front.address, Some("a.example.test")).await, Some(leaf_of(&second)), "the new pair is served");

    // The bad pair: the chain with the key of another certificate.
    files.write(&good_chain(3), OTHER_KEY_PEM);
    for count in [2, 3] {
        clock.advance(CHECK);
        guarded(checks.wait_for(|checks| *checks >= count)).await.unwrap();
        assert_eq!(leaf(front.address, Some("a.example.test")).await, Some(leaf_of(&second)), "the old pair stays");
    }
    let faults: Vec<_> = log.all().into_iter().filter(|line| line.field("event") == Some("tls_files_reload_failed")).collect();
    assert_eq!(faults.len(), 1, "one line for one fault: {faults:?}");
    assert!(faults[0].level <= tracing::Level::WARN, "{faults:?}");
    front.tls.end().await;
}

/// T4 (ruling 4, checklist 13): after `org create a` the ACME server has one order for `a.<base>`, beside the static
/// `<base>` and `www.<base>`. A hello for `b.<base>` or a foreign name starts no order and fails; a hello with no server
/// name starts no order and gets the apex certificate.
#[tokio::test]
async fn t4_acme_orders_only_asked_names() {
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    let (tcp, address) = bind().await;
    acme.route_tls(&[BASE, "www.example.test", "a.example.test", "b.example.test", "evil.example"], address);
    let settings = settings(&world, &acme.lines(""), "");
    let front = start_front(&world, settings, &clock, &acme.roots, tcp).await.unwrap();
    acme.issued_at_least(2).await;
    assert_eq!(acme.issued_names(), [BASE, "www.example.test"]);
    assert_eq!(leaf(front.address, Some("a.example.test")).await, None, "no name before the create");

    let admin = admin(&world, &front.settings, &front.tls).await;
    assert_eq!(stored_names(&world.store), BTreeSet::new(), "the twin: no name before the create");
    create(&admin, "a").await;
    assert_eq!(stored_names(&world.store), names(&["a.example.test"]), "the create asks for the name");
    acme.issued_at_least(3).await;
    assert_eq!(acme.issued_names(), ["a.example.test", BASE, "www.example.test"], "one order for a.<base>");
    // Each order task stored and serves its certificate before it sleeps.
    renewals_sleep(&front.tls, 3).await;
    assert!(leaf(front.address, Some("a.example.test")).await.is_some());

    let requests = acme.requests();
    for sni in ["b.example.test", "evil.example", "a.b.example.test"] {
        assert_eq!(leaf(front.address, Some(sni)).await, None, "{sni}");
        assert_eq!(try_leaf(front.address, Some(sni), &[b"acme-tls/1"]).await, None, "a validation hello of {sni}");
        assert!(!front.tls.tls.resolver().manages(sni), "{sni}");
    }
    assert_eq!(leaf(front.address, None).await, leaf(front.address, Some(BASE)).await, "no server name: the apex certificate");
    assert!(leaf(front.address, None).await.is_some());
    assert_eq!(acme.requests(), requests, "no hello started an order");
    assert_eq!(acme.issued_names().len(), 3);
    front.tls.end().await;
}

/// T5 (ruling 3): with `httpBind`, the challenge path answers from `Challenges` (the HTTP-01 orders pass); each other
/// path of a host of the base gets 308 to `https://<host><path>`; a foreign host gets 421.
#[tokio::test]
async fn t5_acme_http01() {
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    let (http01, http01_address) = bind().await;
    for name in [BASE, "www.example.test"] {
        acme.server.route(name, None, Some(http01_address));
    }
    let settings = Arc::new(settings(&world, &acme.lines("challenge = \"http-01\"\nhttpBind = \"127.0.0.1:0\"\n"), ""));
    let tls = RouterTls::start(&settings, &world.store, Arc::new(clock.clone()), &acme.roots).await.unwrap().unwrap();
    let serving = ferrobase_spawn::spawn(serve_http01(http01, tls.challenges(), Arc::clone(&settings), HostTable::default()));
    acme.issued_at_least(2).await;
    assert_eq!(acme.server.validations("http-01"), (2, 0), "both validations read the answer of the challenge path");

    tls.challenges().put("tok-1", "tok-1.thumb");
    let answer = plain(http01_address, &get(BASE, "/.well-known/acme-challenge/tok-1", "")).await;
    assert_eq!((answer.status, answer.body.as_slice()), (200, &b"tok-1.thumb"[..]));
    let answer = plain(http01_address, &get(BASE, "/.well-known/acme-challenge/tok-2", "")).await;
    assert_eq!(answer.status, 404, "an unknown token");
    for (host, path) in [("a.example.test", "/x?y=1"), (BASE, "/"), ("www.example.test", "/.well-known/other")] {
        let answer = plain(http01_address, &get(host, path, "")).await;
        assert_eq!(answer.status, 308, "{host}{path}");
        assert_eq!(answer.header("location"), [format!("https://{host}:8080{path}").as_str()]);
    }
    let answer = plain(http01_address, &get("evil.example", "/", "")).await;
    assert_eq!((answer.status, answer.code()), (421, "unknown_host".to_owned()));
    serving.abort();
    tls.end().await;
}

/// True when `stream` ends (EOF or an error) with no byte.
async fn ends(stream: &mut TcpStream) -> bool {
    let mut byte = [0_u8; 1];
    matches!(guarded(stream.read(&mut byte)).await, Ok(0) | Err(_))
}

/// T6 (ruling 8, checklist 16): the cap of one address counts a connection at its accept, before any hello: a third
/// connection of an address with two that sent nothing is closed with no byte; the second connection of the address and
/// a connection of another address (`::1` beside `127.0.0.1`) pass. A client that sends no hello is closed at 10 s of
/// the handshake, not before.
#[tokio::test]
async fn t6_limits() {
    let world = World::start().await;
    let files = Files::new();
    files.write(&good_chain(1), LEAF_KEY_PEM);
    let clock = TestClock::at(NOW_MS);
    // One socket of both families (the systems give `::` both by default), so the loopback addresses of IPv4 and IPv6
    // are two peers of one listener on each platform.
    let tcp = TcpListener::bind("[::]:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let (v4, v6) = (SocketAddr::from(([127, 0, 0, 1], port)), SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)));
    let settings = settings(&world, &files.lines(), "maxConnections = 4\nmaxConnectionsPerAddress = 2");
    let mut front = start_front(&world, settings, &clock, &Roots::System, tcp).await.unwrap();
    let mut silent_one = TcpStream::connect(v4).await.unwrap();
    let mut silent_two = TcpStream::connect(v4).await.unwrap();
    guarded(front.started.wait_for(|count| *count >= 2)).await.unwrap();
    assert_eq!(front.cap.refused(), 0, "the twin: the second connection of the address passes");
    let mut third = TcpStream::connect(v4).await.unwrap();
    assert!(ends(&mut third).await, "a third connection of the address is closed with no byte");
    assert_eq!(front.cap.refused(), 1);
    assert_eq!(*front.started.borrow(), 2, "no handshake of the refused connection started");
    // The twin: a connection of another address passes while the first address is full.
    let mut silent_other = TcpStream::connect(v6).await.unwrap();
    guarded(front.started.wait_for(|count| *count >= 3)).await.unwrap();
    assert_eq!(front.cap.refused(), 1, "the other address is not refused");

    // The handshake limit runs on the listener's own test clock, which does not move by itself: each of the three
    // handshakes waits until 10 s after its start. A wait that the clock reached ends inside `advance`, so `waits` is
    // exact after each step, with no wait on a socket.
    let limits = &front.handshake_clock;
    guarded(limits.sleeping(3)).await;
    assert_eq!(limits.waits(), 3);
    limits.advance(HANDSHAKE - Duration::from_millis(1));
    assert_eq!(limits.waits(), 3, "no silent client is closed before 10 s");
    limits.advance(Duration::from_millis(1));
    assert_eq!(limits.waits(), 0, "each silent client is closed at 10 s");
    // The server closes each one with no byte (a real socket, on tokio's own clock).
    for (what, stream) in [("one", &mut silent_one), ("two", &mut silent_two), ("other", &mut silent_other)] {
        assert!(ends(stream).await, "{what}");
    }
    // The twin: a client that sends a hello gets the certificate.
    let client = TcpStream::connect(v6).await.unwrap();
    assert!(handshake(client, Some("a.example.test"), &[b"http/1.1"]).await.is_some());
    front.tls.end().await;
}

/// T7 (checklist 25): a second router on the same control store serves the stored certificates with no new order.
#[tokio::test]
async fn t7_certs_survive_a_restart() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    let (tcp, address) = bind().await;
    acme.route_tls(&[BASE, "www.example.test", "a.example.test"], address);
    let first = start_front(&world, settings(&world, &acme.lines(""), ""), &clock, &acme.roots, tcp).await.unwrap();
    acme.issued_at_least(3).await;
    assert_eq!(acme.issued_names(), ["a.example.test", BASE, "www.example.test"], "the active org gets its name at the start");
    renewals_sleep(&first.tls, 3).await;
    let served = leaf(first.address, Some("a.example.test")).await.expect("a certificate");
    first.tls.end().await;
    drop(first);
    assert_eq!(stored_certs(&world.store), BTreeSet::from([BASE.to_owned(), "a.example.test".into(), "www.example.test".into()]));

    let requests = acme.requests();
    let (tcp, _) = bind().await;
    let second = start_front(&world, settings(&world, &acme.lines(""), ""), &clock, &acme.roots, tcp).await.unwrap();
    renewals_sleep(&second.tls, 3).await;
    assert_eq!(leaf(second.address, Some("a.example.test")).await, Some(served), "the stored certificate");
    assert_eq!(acme.requests(), requests, "no new order");
    assert_eq!(acme.issued_names().len(), 3);
    second.tls.end().await;
}

/// T8 (checklist 36): `Debug` of a certificate row, of an account row and of the stores shows no key and no
/// credentials; the rows go back as they were stored.
#[test]
fn t8_debug_hides_keys() {
    let dir = private_dir();
    let store = Store::open_file(&dir.path().join("router.sqlite")).unwrap();
    let certs = RouterCertStore::new(store);
    let key = vec![0xa7_u8; 40];
    let directory = "https://acme.test/directory";
    let row = CertRow {
        name: "a.example.test".into(),
        directory: directory.into(),
        chain_pem: "-----BEGIN CERTIFICATE-----".into(),
        key_der: Zeroizing::new(key.clone()),
        not_after_ms: 7,
    };
    certs.save(&row).unwrap();
    let credentials = r#"{"id":"acct","key_pkcs8":"c2VjcmV0LWFjY291bnQta2V5"}"#;
    certs.save_account(directory, credentials).unwrap();

    let (rows, unopened) = certs.load().unwrap();
    assert!(unopened.is_empty());
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].name.as_str(), rows[0].directory.as_str(), rows[0].not_after_ms), ("a.example.test", directory, 7));
    assert_eq!(*rows[0].key_der, key);
    let account = certs.account_row(directory).unwrap().expect("an account");
    assert_eq!(account.credentials.as_str(), credentials);
    assert_eq!(certs.account(directory).unwrap().as_deref().map(String::as_str), Some(credentials));

    let key_text = format!("{key:?}");
    for (what, text) in [("cert row", format!("{:?}", rows[0])), ("account row", format!("{account:?}")), ("store", format!("{certs:?}"))] {
        assert!(!text.contains(&key_text) && !text.contains("167"), "{what}: {text}");
        assert!(!text.contains("c2VjcmV0") && !text.contains("key_pkcs8"), "{what}: {text}");
    }
    // The twins: the rows name what they are.
    assert!(format!("{:?}", rows[0]).contains("a.example.test"));
    assert!(format!("{account:?}").contains(directory));
}

/// T9 (ruling 7): each TLS answer gets the HSTS value of the core, an answer that has one keeps it, and a plain answer
/// (`router.tls.mode` none) has none. The constant is the text of the core.
#[tokio::test]
async fn t9_hsts() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let files = Files::new();
    files.write(&good_chain(1), LEAF_KEY_PEM);
    let clock = TestClock::at(NOW_MS);
    let (tcp, _) = bind().await;
    let front = start_front(&world, settings(&world, &files.lines(), ""), &clock, &Roots::System, tcp).await.unwrap();
    for (host, path) in [(BASE, "/"), ("a.example.test", "/"), ("evil.example", "/"), ("www.example.test", "/")] {
        let answer = https(front.address, "a.example.test", &get(host, path, "")).await;
        assert_eq!(answer.header("strict-transport-security"), [HSTS], "{host}{path}: {}", answer.status);
    }
    let kept = https(front.address, "a.example.test", &get("a.example.test", "/hsts", "")).await;
    assert_eq!(kept.header("strict-transport-security"), ["max-age=0"], "the app's own value stays");

    let (tcp, address) = bind().await;
    let plain_front = Front::new(world.lifecycle.clone(), Arc::clone(&world.settings), Arc::clone(&world.timer));
    let serving = plain_front.clone();
    let task = ferrobase_spawn::spawn(async move { serving.serve(tcp).await });
    for host in [BASE, "a.example.test"] {
        let answer = plain(address, &get(host, "/", "")).await;
        assert!(answer.header("strict-transport-security").is_empty(), "{host}: {:?}", answer.status);
    }
    task.abort();

    let core = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../ferrobase/src/tls_http.rs")).unwrap();
    assert!(core.contains(&format!("pub const HSTS: &str = \"{HSTS}\";")), "the core's HSTS value is {HSTS}");
    front.tls.end().await;
}

/// T10 (ruling 4): `org purge` releases the name: no row of `tls_names` and no certificate stays for it.
#[tokio::test]
async fn t10_release_at_purge() {
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    let (tcp, address) = bind().await;
    acme.route_tls(&[BASE, "www.example.test", "a.example.test"], address);
    let front = start_front(&world, settings(&world, &acme.lines(""), ""), &clock, &acme.roots, tcp).await.unwrap();
    let admin = admin(&world, &front.settings, &front.tls).await;
    create(&admin, "a").await;
    assert_eq!(stored_names(&world.store), names(&["a.example.test"]), "the create asks for the name");
    acme.issued_at_least(3).await;
    renewals_sleep(&front.tls, 3).await;
    assert_eq!(stored_names(&world.store), names(&["a.example.test"]), "the twin: the row before the purge");
    assert!(stored_certs(&world.store).contains("a.example.test"));

    admin.run(AdminOp::OrgDelete { slug: "a".into() }).await.unwrap();
    assert_eq!(stored_names(&world.store), BTreeSet::from(["a.example.test".to_owned()]), "a delete keeps the name");
    admin.run(AdminOp::OrgPurge { slug: "a".into(), confirm: "a".into() }).await.unwrap();
    assert_eq!(stored_names(&world.store), BTreeSet::new());
    assert_eq!(stored_certs(&world.store), BTreeSet::from([BASE.to_owned(), "www.example.test".into()]));
    assert!(!front.tls.tls.resolver().manages("a.example.test"));
    assert_eq!(leaf(front.address, Some("a.example.test")).await, None);
    front.tls.end().await;
}

/// T11 (ruling 4): `router.mail.mxHostname` is a name of the router; a restart keeps it, stored and served, with no new
/// order. (The twin, a start that releases a stored name, is the last part of T12.)
#[tokio::test]
async fn t11_mx_name_survives_a_restart() {
    const MX: &str = "mx.example.test";
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    let (tcp, address) = bind().await;
    acme.route_tls(&[BASE, "www.example.test", MX], address);
    let lines = format!("{}[router.mail]\nmxHostname = \"{MX}\"\n", acme.lines(""));
    let first = start_front(&world, settings(&world, &lines, ""), &clock, &acme.roots, tcp).await.unwrap();
    assert_eq!(stored_names(&world.store), names(&[MX]), "the start asks for the MX name and keeps it");
    acme.issued_at_least(3).await;
    renewals_sleep(&first.tls, 3).await;
    let served = leaf(first.address, Some(MX)).await.expect("the certificate of the MX name");
    first.tls.end().await;
    drop(first);

    let requests = acme.requests();
    let (tcp, _) = bind().await;
    let second = start_front(&world, settings(&world, &lines, ""), &clock, &acme.roots, tcp).await.unwrap();
    assert_eq!(stored_names(&world.store), names(&[MX]), "the start keeps the MX name");
    renewals_sleep(&second.tls, 3).await;
    assert_eq!(leaf(second.address, Some(MX)).await, Some(served), "the stored certificate of the MX name");
    assert_eq!(acme.requests(), requests, "no new order");
    second.tls.end().await;
}

/// T12 (ruling 4, checklist 12): `org hide` releases the name of the org (no row, no certificate, a hello gets none and
/// starts no order); `org unhide` asks for it again. A hide that the TLS hooks did not see (a stop cut it) is released
/// at the next start.
#[tokio::test]
async fn t12_hidden_org_has_no_name() {
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    let (tcp, address) = bind().await;
    acme.route_tls(&[BASE, "www.example.test", "a.example.test"], address);
    let front = start_front(&world, settings(&world, &acme.lines(""), ""), &clock, &acme.roots, tcp).await.unwrap();
    let admin = admin(&world, &front.settings, &front.tls).await;
    create(&admin, "a").await;
    acme.issued_at_least(3).await;
    renewals_sleep(&front.tls, 3).await;
    assert_eq!(stored_names(&world.store), names(&["a.example.test"]), "the twin: the name before the hide");

    admin.run(AdminOp::OrgHide { slug: "a".into() }).await.unwrap();
    assert_eq!(stored_names(&world.store), BTreeSet::new(), "a hide releases the name");
    assert!(!stored_certs(&world.store).contains("a.example.test"));
    assert!(!front.tls.tls.resolver().manages("a.example.test"));
    let requests = acme.requests();
    assert_eq!(leaf(front.address, Some("a.example.test")).await, None);
    assert_eq!(acme.requests(), requests, "the hello of a hidden org starts no order");

    admin.run(AdminOp::OrgUnhide { slug: "a".into() }).await.unwrap();
    assert_eq!(stored_names(&world.store), names(&["a.example.test"]), "an unhide asks for the name");
    acme.issued_at_least(4).await;
    renewals_sleep(&front.tls, 4).await;
    assert!(leaf(front.address, Some("a.example.test")).await.is_some());
    front.tls.end().await;
    drop(admin);
    drop(front);

    // A hide with hooks that do not change the names, as a stop between the flag and the release leaves it.
    let settings_now = settings(&world, &acme.lines(""), "");
    let plain_admin = Admin::start(world.store.clone(), &settings_now, Arc::new(TestHooks), Arc::clone(&world.timer)).await.unwrap();
    plain_admin.run(AdminOp::OrgHide { slug: "a".into() }).await.unwrap();
    assert_eq!(stored_names(&world.store), names(&["a.example.test"]));
    let (tcp, _) = bind().await;
    let second = start_front(&world, settings_now, &clock, &acme.roots, tcp).await.unwrap();
    assert_eq!(stored_names(&world.store), BTreeSet::new(), "the start releases the name of a hidden org");
    assert!(!second.tls.tls.resolver().manages("a.example.test"));
    assert_eq!(leaf(second.address, Some("a.example.test")).await, None);
    second.tls.end().await;
}

/// T13 (Task 4 ruling R-T4a): hidden always means no name. An archived org keeps its name over a restart until its
/// purge, but a hidden archived org (also after a hide that a stop cut) loses its name and its custom names at the
/// start.
#[tokio::test]
async fn t13_hidden_archived_org_has_no_name_at_start() {
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    let settings = settings(&world, &acme.lines(""), "");
    let tls = Arc::new(RouterTls::start(&settings, &world.store, Arc::new(clock.clone()), &acme.roots).await.unwrap().unwrap());
    let admin = admin(&world, &settings, &tls).await;
    for slug in ["a", "b"] {
        create(&admin, slug).await;
        admin.run(AdminOp::OrgDelete { slug: slug.into() }).await.unwrap();
    }
    // The custom names stored for the two orgs, as a stop before their release leaves them.
    for name in ["shop-a.example", "shop-b.example"] {
        tls.request(name).await.unwrap();
    }
    // A cut hide of a: the flag is written, and the names are still stored.
    world.store.change_org("a", OrgChange::Hidden(true), "hidden", NOW_MS, None).await.unwrap();
    let before = names(&["a.example.test", "b.example.test", "shop-a.example", "shop-b.example"]);
    assert_eq!(stored_names(&world.store), before);
    tls.end().await;

    let again = RouterTls::start(&settings, &world.store, Arc::new(clock.clone()), &acme.roots).await.unwrap().unwrap();
    assert_eq!(stored_names(&world.store), names(&["b.example.test"]), "the twin: b (archived, shown) keeps its name");
    again.end().await;
}

/// T14 (Task 4 ruling R-T4b): when `router.mail.mxHostname` changes to another name outside the base, the start
/// releases the old MX name and stores the new one.
#[tokio::test]
async fn t14_old_mx_name_is_released() {
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    let start = |mx: &str| {
        let lines = format!("{}[router.mail]\nmxHostname = \"{mx}\"\n", acme.lines(""));
        settings(&world, &lines, "")
    };
    let first = RouterTls::start(&start("mx.mail-a.test"), &world.store, Arc::new(clock.clone()), &acme.roots).await.unwrap().unwrap();
    assert_eq!(stored_names(&world.store), names(&["mx.mail-a.test"]));
    first.end().await;
    let second = RouterTls::start(&start("mx.mail-b.test"), &world.store, Arc::new(clock.clone()), &acme.roots).await.unwrap().unwrap();
    assert_eq!(stored_names(&world.store), names(&["mx.mail-b.test"]), "the old MX name is released, the new one stored");
    second.end().await;
}

/// Gives the org `slug` the verified custom host name `name`, by the store only (as a check of its DNS proof does).
async fn verified_row(store: &Store, slug: &str, name: &str) {
    let org = store.org_by_slug(slug).await.unwrap().unwrap();
    store.add_hostname(&org.id, name, NOW_MS, 5).await.unwrap();
    store.record_hostname_check(name, &org.id, true, NOW_MS, 3).await.unwrap();
}

/// Starts the TLS service of `world` with the MX name `mx`, makes the orgs `a` and `b`, gives each `(slug, name)` of
/// `rows` a verified custom name, and ends the service.
async fn mx_setup(world: &World, acme: &Acme, clock: &TestClock, mx: &str, rows: &[(&str, &str)]) {
    let settings = mx_settings(world, acme, mx);
    let tls = Arc::new(RouterTls::start(&settings, &world.store, Arc::new(clock.clone()), &acme.roots).await.unwrap().unwrap());
    let admin = admin(world, &settings, &tls).await;
    for slug in ["a", "b"] {
        create(&admin, slug).await;
    }
    for (slug, name) in rows {
        verified_row(&world.store, slug, name).await;
    }
    tls.end().await;
}

/// The settings of the ACME mode of `acme` with the MX name `mx`.
fn mx_settings(world: &World, acme: &Acme, mx: &str) -> RouterSettings {
    settings(world, &format!("{}[router.mail]\nmxHostname = \"{mx}\"\n", acme.lines("")), "")
}

/// T15 (fix round 2 F3a; R-T4b with no mark): an old MX name that is also a verified custom host name of the org `a`
/// stays at a restart with a new MX name. The twin: an old MX name that no org holds is released at the next one.
#[tokio::test]
async fn t15_old_mx_name_of_an_org_stays() {
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    mx_setup(&world, &acme, &clock, "mx-a.example", &[("a", "mx-a.example")]).await;
    let second = RouterTls::start(&mx_settings(&world, &acme, "mx-b.example"), &world.store, Arc::new(clock.clone()), &acme.roots).await;
    let want = names(&["a.example.test", "b.example.test", "mx-a.example", "mx-b.example"]);
    assert_eq!(stored_names(&world.store), want, "the name of a stays");
    second.unwrap().unwrap().end().await;
    let third = RouterTls::start(&mx_settings(&world, &acme, "mx-c.example"), &world.store, Arc::new(clock.clone()), &acme.roots).await;
    let want = names(&["a.example.test", "b.example.test", "mx-a.example", "mx-c.example"]);
    assert_eq!(stored_names(&world.store), want, "the twin: the old mx-b.example, which no org holds, goes");
    third.unwrap().unwrap().end().await;
}

/// T15b (fix round 2 F3b): an old MX name that is a verified custom host name of ANOTHER org (`b`, while `a` holds a
/// name of its own) stays at a restart with a new MX name: it is not released from `b`.
#[tokio::test]
async fn t15b_old_mx_name_of_another_org_stays() {
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    mx_setup(&world, &acme, &clock, "mx-a.example", &[("b", "mx-a.example"), ("a", "shop-a.example")]).await;
    let second = RouterTls::start(&mx_settings(&world, &acme, "mx-b.example"), &world.store, Arc::new(clock.clone()), &acme.roots).await;
    let want = names(&["a.example.test", "b.example.test", "mx-a.example", "mx-b.example", "shop-a.example"]);
    assert_eq!(stored_names(&world.store), want, "the name of b stays");
    second.unwrap().unwrap().end().await;
}

/// T16 (fix round 2 F3c): a start that a stop cut after it asked for the new MX name and before it released the old
/// one: the next start releases the old name once and logs no error; one more start changes nothing.
#[tokio::test]
async fn t16_cut_start_releases_the_old_mx_name_once() {
    let log = Capturing::start();
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    let with_mx = |mx: &str| settings(&world, &format!("{}[router.mail]\nmxHostname = \"{mx}\"\n", acme.lines("")), "");
    let first = RouterTls::start(&with_mx("mx-a.example"), &world.store, Arc::new(clock.clone()), &acme.roots).await.unwrap().unwrap();
    // The cut start: the new name is stored, the old one is still there.
    first.request("mx-b.example").await.unwrap();
    first.end().await;
    assert_eq!(stored_names(&world.store), names(&["mx-a.example", "mx-b.example"]));
    for run in ["the resumed start", "one more start"] {
        let again = RouterTls::start(&with_mx("mx-b.example"), &world.store, Arc::new(clock.clone()), &acme.roots).await.unwrap().unwrap();
        assert_eq!(stored_names(&world.store), names(&["mx-b.example"]), "{run}");
        again.end().await;
    }
    let errors: Vec<_> = log.all().into_iter().filter(|event| event.level == tracing::Level::ERROR).collect();
    assert_eq!(errors.len(), 0, "no error line: {errors:?}");
}

/// T17 (final review F32): the router orders no certificate before the work of its start ended. The org `a` has a
/// stored name with no certificate and a purge that a stop cut, so the start releases the name: the ACME server never
/// gets an order for it. Twin: the other names are ordered after the end of the start.
#[tokio::test]
async fn t17_no_order_before_the_start_ends() {
    let world = World::start().await;
    let clock = TestClock::at(NOW_MS);
    let acme = Acme::start(&clock).await;
    world.ready("a", 1).await;
    world.ready("b", 2).await;
    world.store.change_org("a", OrgChange::Status(OrgStatus::Purging), "purging", NOW_MS, None).await.unwrap();
    let row = NameRow { name: "a.example.test".into(), package: OWNER.into(), added_at_ms: NOW_MS };
    RouterCertStore::new(world.store.clone()).add_name(&row).unwrap();
    let (tcp, address) = bind().await;
    acme.route_tls(&[BASE, "www.example.test", "a.example.test", "b.example.test"], address);
    let settings = settings(&world, &acme.lines(""), "");
    let tls = RouterTls::start_held(&settings, &world.store, Arc::new(clock.clone()), &acme.roots).await.unwrap().unwrap();
    let front = front_over(&world, settings, Arc::new(tls), tcp);

    // Each of the four order tasks sleeps: it waits for the end of the start, or for its renewal.
    renewals_sleep(&front.tls, 4).await;
    assert_eq!(acme.issued_names(), [] as [&str; 0], "no order before the end of the start");
    assert_eq!(acme.requests(), 0, "the server got no request");

    front.tls.end_start(&["a".to_owned()]).await;
    acme.issued_at_least(3).await;
    assert_eq!(acme.issued_names(), ["b.example.test", BASE, "www.example.test"], "the twin: and never a.<base>");
    front.tls.end().await;
}
