//! The test ACME server (part 1e-8, ruling 23): an RFC 8555 subset over HTTPS on a loopback port.
//!
//! It checks the JWS of each request (nonce, `url`, `kid` or `jwk`, ES256), checks a TLS-ALPN-01 or an HTTP-01 challenge by
//! a real connection to the address that a test gave with [`AcmeServer::route`], and signs the leaf of a CSR with its own
//! CA on the time of the test clock. Knobs make a step fail, hold a step, keep an order in `processing` and issue a
//! leaf for another name. The keys are fixed fixtures (no random key); only a serial, a nonce, a token and a signature
//! are random.
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State as Extract};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::Clock;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, CertifiedIssuer, DnType, IsCa, KeyPair, KeyUsagePurpose, SanType,
    SerialNumber,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use rustls_pki_types::{CertificateDer, CertificateSigningRequestDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};
use tokio_rustls::TlsConnector;

use crate::certified::parse_chain_and_key;
use crate::listener::{ListenerLimits, TlsListener, server_config};
use crate::resolver::{ACME_TLS_ALPN, CertResolver};

/// The key of the CA that signs the certificate of the directory (a fixture; it guards nothing).
const DIRECTORY_CA_KEY_PEM: &str = include_str!("../tests/fixtures/test-only-ca.pem");
/// The key of the certificate of the directory (`127.0.0.1`).
const DIRECTORY_KEY_PEM: &str = include_str!("../tests/fixtures/test-only-leaf.pem");
/// The key of the CA that issues the certificates of the orders.
const ISSUING_CA_KEY_PEM: &str = include_str!("../tests/fixtures/test-only-other.pem");

/// The extension of the validation certificate of TLS-ALPN-01 (RFC 8737, `id-pe-acmeIdentifier`).
const ACME_IDENTIFIER_OID: &str = "1.3.6.1.5.5.7.1.31";
/// The most that the server reads of a request body or of an answer of a validation.
const READ_LIMIT: usize = 1 << 20;
/// A limit that no test reaches (the listener needs one).
const NEVER: Duration = Duration::from_secs(86_400);
/// The life of a leaf, if a test sets none: 90 days.
const DEFAULT_LIFE: Duration = Duration::from_secs(90 * 86_400);
const PROBLEM_PREFIX: &str = "urn:ietf:params:acme:error:";

/// A step that `fail_next` can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Step {
    /// The POST of `newAccount`.
    NewAccount,
    /// The POST of `newOrder`.
    NewOrder,
    /// The POST-as-GET of an authorization.
    Authorization,
    /// The POST of a challenge (the validation).
    Validation,
    /// The POST of `finalize`.
    Finalize,
    /// The POST-as-GET of the certificate.
    Certificate,
}

/// One issued leaf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    /// The name of the leaf.
    pub name: String,
    /// The serial number.
    pub serial: Vec<u8>,
    /// The end of the validity, in milliseconds.
    pub not_after_ms: i64,
}

/// The kind of a challenge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    TlsAlpn,
    Http,
}

impl Kind {
    const ALL: [Kind; 2] = [Kind::TlsAlpn, Kind::Http];

    fn text(self) -> &'static str {
        match self {
            Kind::TlsAlpn => "tls-alpn-01",
            Kind::Http => "http-01",
        }
    }

    fn index(self) -> usize {
        match self {
            Kind::TlsAlpn => 0,
            Kind::Http => 1,
        }
    }

    fn parse(text: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.text() == text)
    }
}

/// Where the validation of a name connects.
#[derive(Clone, Copy, Default)]
struct Route {
    tls: Option<SocketAddr>,
    http: Option<SocketAddr>,
}

impl Route {
    fn address(&self, kind: Kind) -> Option<SocketAddr> {
        match kind {
            Kind::TlsAlpn => self.tls,
            Kind::Http => self.http,
        }
    }
}

struct Account {
    /// True after `forget_accounts`: the server answers `accountDoesNotExist` for this account.
    forgotten: bool,
    key: VerifyingKey,
    /// The JWK thumbprint (RFC 7638), base64url.
    thumbprint: String,
}

struct ChallengeState {
    token: String,
    status: &'static str,
    error: Option<Value>,
}

struct Order {
    account: usize,
    name: String,
    status: &'static str,
    authorization: &'static str,
    error: Option<Value>,
    challenges: [ChallengeState; 2],
    chain_pem: Option<String>,
    /// The order names its authorization twice (a service that gives more than the one that was asked).
    two_authorizations: bool,
}

struct HoldShared {
    step: Step,
    reached: Notify,
    release: Notify,
    released: AtomicBool,
    taken: AtomicBool,
}

/// A held step of the test ACME server (the model of the test S3 server's `Hold`).
pub struct Hold {
    shared: Arc<HoldShared>,
}

impl Hold {
    /// Resolves when the held request waits.
    pub async fn reached(&self) {
        self.shared.reached.notified().await;
    }

    /// Lets the held request go on.
    pub fn release(self) {
        drop(self);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.shared.released.store(true, Ordering::SeqCst);
        self.shared.release.notify_one();
    }
}

struct State {
    counter: u64,
    nonces: HashSet<String>,
    accounts: Vec<Account>,
    orders: Vec<Order>,
    life: Duration,
    failures: HashMap<Step, u32>,
    /// The next `newOrder` requests that get `403 unauthorized` (a problem of the account, not of the service).
    unauthorized_orders: u32,
    holds: Vec<Arc<HoldShared>>,
    stay_processing: u32,
    misissue: bool,
    two_authorizations: bool,
    issued: Vec<Issued>,
    validations: HashMap<&'static str, (u32, u32)>,
    refused: u32,
}

/// The CA that issues the leaves, and the certificate of the directory.
struct Authority {
    issuer: CertifiedIssuer<'static, KeyPair>,
    issuing_root: CertificateDer<'static>,
    directory_root: CertificateDer<'static>,
    directory_root_pem: String,
    directory: crate::certified::Certified,
}

struct Shared {
    base: String,
    clock: Arc<dyn Clock>,
    authority: Authority,
    state: Mutex<State>,
    /// The base of the URLs that an order names (the authorization and the finalize), when a test sets another one.
    foreign: Mutex<Option<String>>,
    routes: watch::Sender<HashMap<String, Route>>,
    issued_count: watch::Sender<usize>,
    requests: watch::Sender<u64>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// A URL that an order names: on the base of this server, or on the foreign base of a test.
    fn order_url(&self, path: &str) -> String {
        match self.foreign.lock().unwrap_or_else(PoisonError::into_inner).as_deref() {
            Some(base) => format!("{base}{path}"),
            None => self.url(path),
        }
    }

    /// A nonce that was never given before and is now valid once.
    fn fresh_nonce(&self) -> String {
        let mut state = self.state();
        state.counter += 1;
        let nonce = state.counter.to_string();
        state.nonces.insert(nonce.clone());
        nonce
    }

    /// Counts a JWS fault and answers it.
    fn refuse(&self, status: StatusCode, kind: &str, detail: &str) -> Response {
        self.state().refused += 1;
        problem(status, kind, detail)
    }

    /// The step waits here when a test holds it.
    async fn pause(&self, step: Step) {
        let hold = {
            let state = self.state();
            state.holds.iter().find(|hold| hold.step == step && !hold.taken.swap(true, Ordering::SeqCst)).cloned()
        };
        if let Some(hold) = hold {
            hold.reached.notify_one();
            if !hold.released.load(Ordering::SeqCst) {
                hold.release.notified().await;
            }
        }
    }

    fn take_failure(&self, step: Step) -> bool {
        let mut state = self.state();
        match state.failures.get_mut(&step) {
            Some(times) if *times > 0 => {
                *times -= 1;
                true
            }
            _ => false,
        }
    }

    /// Waits until a test gave the address of `kind` for `name`.
    async fn wait_route(&self, name: &str, kind: Kind) -> SocketAddr {
        let key = name.to_ascii_lowercase();
        let mut routes = self.routes.subscribe();
        let address = {
            // The guard of the watch is not `Send`: it ends before the next await.
            let found = routes.wait_for(|routes| routes.get(&key).and_then(|route| route.address(kind)).is_some()).await;
            found.ok().and_then(|routes| routes.get(&key).and_then(|route| route.address(kind)))
        };
        match address {
            Some(address) => address,
            // The sender lives in `Shared`, which this call borrows: the watch cannot close.
            None => std::future::pending().await,
        }
    }
}

/// The test ACME server (ruling 23).
pub struct AcmeServer {
    shared: Arc<Shared>,
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for AcmeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Makes the CAs and the certificate of the directory from the fixed keys.
fn authority() -> Result<Authority, rcgen::Error> {
    let directory_ca_key = KeyPair::from_pem(DIRECTORY_CA_KEY_PEM)?;
    let directory_ca = CertifiedIssuer::self_signed(ca_params("test ACME directory root"), directory_ca_key)?;
    let directory_key = KeyPair::from_pem(DIRECTORY_KEY_PEM)?;
    let mut params = CertificateParams::new(Vec::<String>::new())?;
    params.subject_alt_names = vec![SanType::IpAddress(Ipv4Addr::LOCALHOST.into())];
    params.distinguished_name.push(DnType::CommonName, "127.0.0.1");
    let leaf = params.signed_by(&directory_key, &directory_ca)?;
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(directory_key.serialize_der()));
    let chain = format!("{}{}", leaf.pem(), directory_ca.pem());
    let directory = parse_chain_and_key(chain.as_bytes(), key_der).map_err(|_| rcgen::Error::CouldNotParseKeyPair)?;
    let issuing_key = KeyPair::from_pem(ISSUING_CA_KEY_PEM)?;
    let issuer = CertifiedIssuer::self_signed(ca_params("test ACME issuing root"), issuing_key)?;
    Ok(Authority {
        issuing_root: issuer.der().clone(),
        directory_root: directory_ca.der().clone(),
        directory_root_pem: directory_ca.pem(),
        directory,
        issuer,
    })
}

/// A CA from 1970 on, so a test clock near zero is inside its validity.
fn ca_params(name: &str) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.distinguished_name.push(DnType::CommonName, name);
    params.not_before = rcgen::date_time_ymd(1970, 1, 1);
    params
}

impl AcmeServer {
    /// Starts on 127.0.0.1:0 with `clock` (the times of the issued certificates) and a life of 90 days.
    ///
    /// # Panics
    /// When the loopback address cannot be bound or the fixed keys do not make the CAs (a fault of the test machine or
    /// of the fixtures).
    pub async fn start(clock: Arc<dyn Clock>) -> AcmeServer {
        let tcp = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
        let port = tcp.local_addr().expect("the address of the listener").port();
        let authority = authority().expect("the fixed keys make the CAs");
        let resolver = CertResolver::single(vec!["127.0.0.1".to_owned()], authority.directory.clone());
        let config = server_config(resolver).expect("the TLS settings");
        let listener =
            TlsListener::new(vec![tcp], config, ListenerLimits { handshake: NEVER, head: NEVER, pending: 256, ..ListenerLimits::serve() });
        let shared = Arc::new(Shared {
            base: format!("https://127.0.0.1:{port}"),
            clock,
            authority,
            state: Mutex::new(State {
                counter: 0,
                nonces: HashSet::new(),
                accounts: Vec::new(),
                orders: Vec::new(),
                life: DEFAULT_LIFE,
                failures: HashMap::new(),
                unauthorized_orders: 0,
                holds: Vec::new(),
                stay_processing: 0,
                misissue: false,
                two_authorizations: false,
                issued: Vec::new(),
                validations: HashMap::new(),
                refused: 0,
            }),
            foreign: Mutex::new(None),
            routes: watch::channel(HashMap::new()).0,
            issued_count: watch::channel(0).0,
            requests: watch::channel(0).0,
        });
        let router = Router::new().fallback(handle).with_state(Arc::clone(&shared));
        let task = ferrobase_spawn::spawn(async move {
            // The server ends only when the task is aborted; an accept error of a test machine is not an event of a test.
            let _ = axum::serve(listener, router).await;
        });
        AcmeServer { shared, port, task }
    }

    /// The directory URL (`https://127.0.0.1:<port>/directory`).
    #[must_use]
    pub fn directory_url(&self) -> String {
        format!("https://127.0.0.1:{}/directory", self.port)
    }

    /// The root of the server certificate of the directory (for the client), DER and PEM.
    #[must_use]
    pub fn directory_root(&self) -> CertificateDer<'static> {
        self.shared.authority.directory_root.clone()
    }

    /// The root of the server certificate of the directory, PEM.
    #[must_use]
    pub fn directory_root_pem(&self) -> String {
        self.shared.authority.directory_root_pem.clone()
    }

    /// The root of the issued chains (for the checks of a test).
    #[must_use]
    pub fn issuing_root(&self) -> CertificateDer<'static> {
        self.shared.authority.issuing_root.clone()
    }

    /// Where the validation of `name` connects (TLS-ALPN-01 to `tls`, HTTP-01 to `http`). A validation of a name with no
    /// route waits for it.
    pub fn route(&self, name: &str, tls: Option<SocketAddr>, http: Option<SocketAddr>) {
        let key = name.to_ascii_lowercase();
        self.shared.routes.send_modify(|routes| {
            routes.insert(key, Route { tls, http });
        });
    }

    /// The life of each next certificate.
    pub fn set_life(&self, life: Duration) {
        self.shared.state().life = life;
    }

    /// The next `times` requests of `step` fail (`500` with an ACME problem; a failed `Validation` makes the challenge
    /// and the order `invalid`).
    pub fn fail_next(&self, step: Step, times: u32) {
        *self.shared.state().failures.entry(step).or_default() += times;
    }

    /// The next `times` requests of `newOrder` get `403` with the problem `unauthorized`.
    pub fn unauthorize_next_orders(&self, times: u32) {
        self.shared.state().unauthorized_orders += times;
    }

    /// Each issued leaf, in order.
    #[must_use]
    pub fn issued(&self) -> Vec<Issued> {
        self.shared.state().issued.clone()
    }

    /// A watch of the count of issued leaves (a test waits on it).
    #[must_use]
    pub fn issued_count(&self) -> watch::Receiver<usize> {
        self.shared.issued_count.subscribe()
    }

    /// The validations that passed and failed, by kind (`tls-alpn-01`, `http-01`).
    #[must_use]
    pub fn validations(&self, kind: &str) -> (u32, u32) {
        self.shared.state().validations.get(kind).copied().unwrap_or((0, 0))
    }

    /// The server forgets each account that it has now (a staging reset, or a deactivated account): a request that names
    /// one gets `accountDoesNotExist`. An account that is made later is known. `accounts` still counts the forgotten ones.
    pub fn forget_accounts(&self) {
        for account in &mut self.shared.state().accounts {
            account.forgotten = true;
        }
    }

    /// The accounts made.
    #[must_use]
    pub fn accounts(&self) -> usize {
        self.shared.state().accounts.len()
    }

    /// The requests refused for a bad JWS (a nonce used twice or unknown, a wrong url, an unknown kid, a bad signature).
    #[must_use]
    pub fn refused(&self) -> u32 {
        self.shared.state().refused
    }

    /// The next request of `step` waits until the returned hold is released (`Hold::reached` resolves when it waits).
    pub fn hold(&self, step: Step) -> Hold {
        let shared = Arc::new(HoldShared {
            step,
            reached: Notify::new(),
            release: Notify::new(),
            released: AtomicBool::new(false),
            taken: AtomicBool::new(false),
        });
        self.shared.state().holds.push(Arc::clone(&shared));
        Hold { shared }
    }

    /// The next `times` POST-as-GET reads of an order that is `valid` answer `processing` with no certificate URL.
    pub fn stay_processing(&self, times: u32) {
        self.shared.state().stay_processing += times;
    }

    /// The next finalize signs a leaf for `other.invalid` in place of the name of the order (a bad chain).
    pub fn misissue_next(&self) {
        self.shared.state().misissue = true;
    }

    /// The next order names its authorization twice.
    pub fn two_authorizations_next(&self) {
        self.shared.state().two_authorizations = true;
    }

    /// Each order that is read or made from now on names its authorization and its finalize URL on `base` (for example
    /// another origin) in place of the base of this server. `None` puts it back.
    pub fn name_urls_on(&self, base: Option<&str>) {
        *self.shared.foreign.lock().unwrap_or_else(PoisonError::into_inner) = base.map(str::to_owned);
    }

    /// A watch of the count of requests that reached the server (each request, when its body has arrived; a test waits
    /// on it).
    #[must_use]
    pub fn requests(&self) -> watch::Receiver<u64> {
        self.shared.requests.subscribe()
    }
}

// ---- answers ----

fn json_response(status: StatusCode, content_type: &'static str, body: &Value) -> Response {
    (status, [(header::CONTENT_TYPE, content_type)], body.to_string()).into_response()
}

fn json_ok(status: StatusCode, body: &Value) -> Response {
    json_response(status, "application/json", body)
}

fn problem(status: StatusCode, kind: &str, detail: &str) -> Response {
    let body = json!({ "type": format!("{PROBLEM_PREFIX}{kind}"), "detail": detail, "status": status.as_u16() });
    json_response(status, "application/problem+json", &body)
}

fn with_header(mut response: Response, name: HeaderName, value: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
    response
}

fn fault() -> Response {
    problem(StatusCode::INTERNAL_SERVER_ERROR, "serverInternal", "a test fault")
}

fn problem_value(kind: &str, detail: &str, status: u16) -> Value {
    json!({ "type": format!("{PROBLEM_PREFIX}{kind}"), "detail": detail, "status": status })
}

// ---- the endpoints ----

#[derive(Debug, Clone, Copy)]
enum Endpoint {
    NewAccount,
    NewOrder,
    Order(usize),
    Authorization(usize),
    Challenge(usize, Kind),
    Finalize(usize),
    Certificate(usize),
}

impl Endpoint {
    fn parse(path: &str) -> Option<Endpoint> {
        let mut parts = path.strip_prefix('/')?.split('/');
        let first = parts.next()?;
        let id = |text: Option<&str>| text?.parse::<usize>().ok().filter(|id| *id > 0);
        let endpoint = match first {
            "new-acct" => Endpoint::NewAccount,
            "new-order" => Endpoint::NewOrder,
            "order" => Endpoint::Order(id(parts.next())?),
            "authz" => Endpoint::Authorization(id(parts.next())?),
            "finalize" => Endpoint::Finalize(id(parts.next())?),
            "cert" => Endpoint::Certificate(id(parts.next())?),
            "chall" => {
                let order = id(parts.next())?;
                Endpoint::Challenge(order, Kind::parse(parts.next()?)?)
            }
            _ => return None,
        };
        parts.next().is_none().then_some(endpoint)
    }

    fn step(self) -> Option<Step> {
        match self {
            Endpoint::NewAccount => Some(Step::NewAccount),
            Endpoint::NewOrder => Some(Step::NewOrder),
            Endpoint::Challenge(..) => Some(Step::Validation),
            Endpoint::Finalize(_) => Some(Step::Finalize),
            Endpoint::Certificate(_) => Some(Step::Certificate),
            Endpoint::Authorization(_) => Some(Step::Authorization),
            Endpoint::Order(_) => None,
        }
    }
}

async fn handle(Extract(shared): Extract<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, READ_LIMIT).await else {
        return with_nonce(&shared, problem(StatusCode::BAD_REQUEST, "malformed", "the body cannot be read"));
    };
    shared.requests.send_modify(|count| *count += 1);
    let path = parts.uri.path();
    let response = match (&parts.method, path) {
        (&Method::GET, "/directory") => directory(&shared),
        (&Method::HEAD, "/new-nonce") => with_header(StatusCode::OK.into_response(), header::CACHE_CONTROL, "no-store"),
        (&Method::GET, "/new-nonce") => with_header(StatusCode::NO_CONTENT.into_response(), header::CACHE_CONTROL, "no-store"),
        (&Method::POST, _) => post(&shared, path, &body).await,
        _ => problem(StatusCode::NOT_FOUND, "malformed", "no such resource"),
    };
    with_nonce(&shared, response)
}

fn with_nonce(shared: &Shared, response: Response) -> Response {
    with_header(response, HeaderName::from_static("replay-nonce"), &shared.fresh_nonce())
}

fn directory(shared: &Shared) -> Response {
    json_ok(
        StatusCode::OK,
        &json!({
            "newNonce": shared.url("/new-nonce"),
            "newAccount": shared.url("/new-acct"),
            "newOrder": shared.url("/new-order"),
            "revokeCert": shared.url("/revoke-cert"),
            "keyChange": shared.url("/key-change"),
            "meta": { "termsOfService": "https://127.0.0.1/terms" },
        }),
    )
}

// ---- the JWS ----

/// What a request that passed the JWS checks says.
struct Verified {
    /// The account of the `kid`; `None` for `newAccount`.
    account: Option<usize>,
    /// The key and the thumbprint of the `jwk` of `newAccount`.
    jwk: Option<(VerifyingKey, String)>,
    payload: Value,
}

fn decode(text: &str) -> Option<Vec<u8>> {
    BASE64URL_NOPAD.decode(text.as_bytes()).ok()
}

/// The key and the thumbprint of a JWK of a P-256 key (RFC 7638).
fn read_jwk(jwk: &Value) -> Option<(VerifyingKey, String)> {
    if jwk.get("kty")?.as_str()? != "EC" || jwk.get("crv")?.as_str()? != "P-256" {
        return None;
    }
    let x = decode(jwk.get("x")?.as_str()?)?;
    let y = decode(jwk.get("y")?.as_str()?)?;
    if x.len() != 32 || y.len() != 32 {
        return None;
    }
    let mut point = vec![4];
    point.extend_from_slice(&x);
    point.extend_from_slice(&y);
    let key = VerifyingKey::from_sec1_bytes(&point).ok()?;
    let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#, BASE64URL_NOPAD.encode(&x), BASE64URL_NOPAD.encode(&y));
    Some((key, BASE64URL_NOPAD.encode(Sha256::digest(canonical.as_bytes()).as_slice())))
}

/// The checks of a JWS: the form, `alg`, the nonce, the `url`, the `kid` or the `jwk`, and the signature. Each fault is
/// counted in `refused`.
#[expect(clippy::result_large_err, reason = "the error is the answer of the request, made once and sent at once")]
fn check_jws(shared: &Shared, path: &str, body: &[u8]) -> Result<Verified, Response> {
    let malformed = |detail: &str| shared.refuse(StatusCode::BAD_REQUEST, "malformed", detail);
    let jws: Value = serde_json::from_slice(body).map_err(|_| malformed("the body is not JSON"))?;
    let field = |name: &str| jws.get(name).and_then(Value::as_str);
    let (Some(protected), Some(payload), Some(signature)) = (field("protected"), field("payload"), field("signature")) else {
        return Err(malformed("the JWS has no protected, payload or signature"));
    };
    let header: Value = decode(protected)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| malformed("the protected header cannot be read"))?;
    if header.get("alg").and_then(Value::as_str) != Some("ES256") {
        return Err(malformed("the algorithm is not ES256"));
    }
    let nonce = header.get("nonce").and_then(Value::as_str).unwrap_or_default();
    if !shared.state().nonces.remove(nonce) {
        return Err(shared.refuse(StatusCode::BAD_REQUEST, "badNonce", "the nonce is unknown or used"));
    }
    if header.get("url").and_then(Value::as_str) != Some(&shared.url(path)) {
        return Err(shared.refuse(StatusCode::BAD_REQUEST, "unauthorized", "the url is not the url of the request"));
    }
    // RFC 8555, section 6.2: `jwk` and `kid` are mutually exclusive.
    if header.get("jwk").is_some() && header.get("kid").is_some() {
        return Err(shared.refuse(StatusCode::BAD_REQUEST, "malformed", "the header has both jwk and kid"));
    }
    let new_account = matches!(Endpoint::parse(path), Some(Endpoint::NewAccount));
    let (account, jwk, key) = if new_account {
        let (key, thumbprint) = header.get("jwk").and_then(read_jwk).ok_or_else(|| malformed("newAccount needs a jwk of a P-256 key"))?;
        (None, Some((key, thumbprint)), key)
    } else {
        let id = header
            .get("kid")
            .and_then(Value::as_str)
            .and_then(|kid| kid.strip_prefix(&shared.url("/acct/")))
            .and_then(|id| id.parse::<usize>().ok())
            .and_then(|id| id.checked_sub(1));
        let known = id.and_then(|id| shared.state().accounts.get(id).filter(|account| !account.forgotten).map(|account| (id, account.key)));
        let Some((id, key)) = known else {
            return Err(shared.refuse(StatusCode::BAD_REQUEST, "accountDoesNotExist", "the kid is not an account"));
        };
        (Some(id), None, key)
    };
    let signature =
        decode(signature).and_then(|bytes| Signature::from_slice(&bytes).ok()).ok_or_else(|| malformed("the signature cannot be read"))?;
    if key.verify(format!("{protected}.{payload}").as_bytes(), &signature).is_err() {
        return Err(malformed("the signature does not verify"));
    }
    let payload = if payload.is_empty() {
        Value::Null
    } else {
        decode(payload)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(|| problem(StatusCode::BAD_REQUEST, "malformed", "the payload is not JSON"))?
    };
    Ok(Verified { account, jwk, payload })
}

// ---- the POST endpoints ----

async fn post(shared: &Shared, path: &str, body: &[u8]) -> Response {
    let Some(endpoint) = Endpoint::parse(path) else {
        return problem(StatusCode::NOT_FOUND, "malformed", "no such resource");
    };
    let request = match check_jws(shared, path, body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    if let Some(step) = endpoint.step() {
        shared.pause(step).await;
        if shared.take_failure(step) {
            if let Endpoint::Challenge(order, kind) = endpoint {
                settle(shared, order, kind, Err("a test fault"));
            }
            return fault();
        }
    }
    if matches!(endpoint, Endpoint::NewOrder) {
        let mut state = shared.state();
        if state.unauthorized_orders > 0 {
            state.unauthorized_orders -= 1;
            return problem(StatusCode::FORBIDDEN, "unauthorized", "a test fault");
        }
    }
    match endpoint {
        Endpoint::NewAccount => new_account(shared, &request),
        Endpoint::NewOrder => new_order(shared, &request),
        Endpoint::Order(id) => read_order(shared, &request, id),
        Endpoint::Authorization(id) => read_authorization(shared, &request, id),
        Endpoint::Challenge(id, kind) => challenge(shared, &request, id, kind).await,
        Endpoint::Finalize(id) => finalize(shared, &request, id),
        Endpoint::Certificate(id) => certificate(shared, &request, id),
    }
}

fn new_account(shared: &Shared, request: &Verified) -> Response {
    let Some((key, thumbprint)) = request.jwk.clone() else {
        return problem(StatusCode::BAD_REQUEST, "malformed", "newAccount needs a jwk");
    };
    let count = {
        let mut state = shared.state();
        state.accounts.push(Account { forgotten: false, key, thumbprint });
        state.accounts.len()
    };
    let contact = request.payload.get("contact").cloned().unwrap_or_else(|| json!([]));
    let response = json_ok(StatusCode::CREATED, &json!({ "status": "valid", "contact": contact }));
    with_header(response, header::LOCATION, &shared.url(&format!("/acct/{count}")))
}

/// 32 random bytes of the system as base64url (a challenge token).
fn token() -> Option<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(BASE64URL_NOPAD.encode(&bytes))
}

fn new_order(shared: &Shared, request: &Verified) -> Response {
    let Some(account) = request.account else {
        return problem(StatusCode::BAD_REQUEST, "malformed", "newOrder needs a kid");
    };
    let identifiers = request.payload.get("identifiers").and_then(Value::as_array);
    let name = match identifiers.map(Vec::as_slice) {
        Some([only]) if only.get("type").and_then(Value::as_str) == Some("dns") => only.get("value").and_then(Value::as_str),
        _ => None,
    };
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return problem(StatusCode::BAD_REQUEST, "rejectedIdentifier", "an order has one dns identifier");
    };
    let (Some(alpn), Some(http)) = (token(), token()) else {
        return fault();
    };
    let pending = |token| ChallengeState { token, status: "pending", error: None };
    let id = {
        let mut state = shared.state();
        let two_authorizations = std::mem::take(&mut state.two_authorizations);
        state.orders.push(Order {
            two_authorizations,
            account,
            name: name.to_owned(),
            status: "pending",
            authorization: "pending",
            error: None,
            challenges: [pending(alpn), pending(http)],
            chain_pem: None,
        });
        state.orders.len()
    };
    let body = order_body(shared, id, &shared.state().orders[id - 1], false);
    with_header(json_ok(StatusCode::CREATED, &body), header::LOCATION, &shared.url(&format!("/order/{id}")))
}

fn order_body(shared: &Shared, id: usize, order: &Order, hide_certificate: bool) -> Value {
    let mut body = json!({
        "status": if hide_certificate { "processing" } else { order.status },
        "identifiers": [{ "type": "dns", "value": order.name }],
        "authorizations": [shared.order_url(&format!("/authz/{id}"))],
        "finalize": shared.order_url(&format!("/finalize/{id}")),
    });
    if let (true, Some(list)) = (order.two_authorizations, body["authorizations"].as_array_mut()) {
        list.push(Value::String(shared.order_url(&format!("/authz/{id}"))));
    }
    if let (Some(_), false, Some(object)) = (&order.chain_pem, hide_certificate, body.as_object_mut()) {
        object.insert("certificate".to_owned(), Value::String(shared.url(&format!("/cert/{id}"))));
    }
    if let (Some(error), Some(object)) = (&order.error, body.as_object_mut()) {
        object.insert("error".to_owned(), error.clone());
    }
    body
}

fn challenge_body(shared: &Shared, id: usize, kind: Kind, challenge: &ChallengeState) -> Value {
    let mut body = json!({
        "type": kind.text(),
        "url": shared.url(&format!("/chall/{id}/{}", kind.text())),
        "token": challenge.token,
        "status": challenge.status,
    });
    if let (Some(error), Some(object)) = (&challenge.error, body.as_object_mut()) {
        object.insert("error".to_owned(), error.clone());
    }
    body
}

/// The order `id` of the account of the request, or the answer of a missing or foreign order.
#[expect(clippy::result_large_err, reason = "the error is the answer of the request, made once and sent at once")]
fn owned_order<T>(shared: &Shared, request: &Verified, id: usize, read: impl FnOnce(&mut State, usize) -> T) -> Result<T, Response> {
    let mut state = shared.state();
    match state.orders.get(id - 1) {
        None => Err(problem(StatusCode::NOT_FOUND, "malformed", "no such order")),
        Some(order) if Some(order.account) != request.account => {
            Err(problem(StatusCode::UNAUTHORIZED, "unauthorized", "the order belongs to another account"))
        }
        Some(_) => Ok(read(&mut state, id - 1)),
    }
}

fn read_order(shared: &Shared, request: &Verified, id: usize) -> Response {
    let body = owned_order(shared, request, id, |state, index| {
        let staying = state.orders[index].status == "valid" && state.stay_processing > 0;
        if staying {
            state.stay_processing -= 1;
        }
        order_body(shared, id, &state.orders[index], staying)
    });
    match body {
        Ok(body) => json_ok(StatusCode::OK, &body),
        Err(response) => response,
    }
}

fn read_authorization(shared: &Shared, request: &Verified, id: usize) -> Response {
    let body = owned_order(shared, request, id, |state, index| {
        let order = &state.orders[index];
        let challenges: Vec<Value> =
            Kind::ALL.iter().map(|kind| challenge_body(shared, id, *kind, &order.challenges[kind.index()])).collect();
        json!({ "status": order.authorization, "identifier": { "type": "dns", "value": order.name }, "challenges": challenges })
    });
    match body {
        Ok(body) => json_ok(StatusCode::OK, &body),
        Err(response) => response,
    }
}

/// Marks the challenge, the authorization and the order after a validation, and counts it.
fn settle(shared: &Shared, id: usize, kind: Kind, outcome: Result<(), &'static str>) {
    let mut state = shared.state();
    let count = state.validations.entry(kind.text()).or_default();
    match outcome {
        Ok(()) => count.0 += 1,
        Err(_) => count.1 += 1,
    }
    let Some(order) = state.orders.get_mut(id - 1) else {
        return;
    };
    let challenge = &mut order.challenges[kind.index()];
    match outcome {
        Ok(()) => {
            challenge.status = "valid";
            order.authorization = "valid";
            order.status = "ready";
        }
        Err(detail) => {
            let error = problem_value("unauthorized", detail, 403);
            challenge.status = "invalid";
            challenge.error = Some(error.clone());
            order.authorization = "invalid";
            order.status = "invalid";
            order.error = Some(error);
        }
    }
}

async fn challenge(shared: &Shared, request: &Verified, id: usize, kind: Kind) -> Response {
    let read = owned_order(shared, request, id, |state, index| {
        let order = &state.orders[index];
        let thumbprint = state.accounts.get(order.account).map(|account| account.thumbprint.clone());
        (order.name.clone(), order.challenges[kind.index()].token.clone(), order.challenges[kind.index()].status, thumbprint)
    });
    let (name, token, status, thumbprint) = match read {
        Ok(read) => read,
        Err(response) => return response,
    };
    let Some(thumbprint) = thumbprint else {
        return fault();
    };
    if status == "pending" {
        let key_authorization = format!("{token}.{thumbprint}");
        let outcome = validate(shared, kind, &name, &token, &key_authorization).await;
        settle(shared, id, kind, outcome);
    }
    let body =
        owned_order(shared, request, id, |state, index| challenge_body(shared, id, kind, &state.orders[index].challenges[kind.index()]));
    match body {
        Ok(body) => json_ok(StatusCode::OK, &body),
        Err(response) => response,
    }
}

// ---- the validation ----

/// Accepts each certificate: the validation certificate is checked by hand, and a chain cannot be checked (the leaf has a
/// critical extension that the verifier refuses, and it is self-signed).
#[derive(Debug)]
struct AcceptAny;

impl ServerCertVerifier for AcceptAny {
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
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_handshake(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_handshake(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        crate::provider().signature_verification_algorithms.supported_schemes()
    }
}

/// The handshake signature proves that the server holds the key of the validation certificate (RFC 8737). The `rustls`
/// helper cannot be used: it refuses a certificate with a critical extension that it does not know, which the validation
/// certificate has, so the signature is checked with the key of the certificate and the algorithms of the provider.
fn verify_handshake(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, rustls::Error> {
    use x509_parser::prelude::{FromDer, X509Certificate};
    let (_, certificate) =
        X509Certificate::from_der(cert).map_err(|_| rustls::Error::General("the certificate cannot be read".to_owned()))?;
    let key = &certificate.tbs_certificate.subject_pki.subject_public_key.data;
    let algorithms = crate::provider().signature_verification_algorithms;
    let verified = algorithms
        .mapping
        .iter()
        .filter(|(scheme, _)| *scheme == dss.scheme)
        .flat_map(|(_, algorithms)| algorithms.iter())
        .any(|algorithm| algorithm.verify_signature(key, message, dss.signature()).is_ok());
    if verified {
        Ok(HandshakeSignatureValid::assertion())
    } else {
        Err(rustls::Error::General("the handshake signature is not of the key of the certificate".to_owned()))
    }
}

async fn validate(shared: &Shared, kind: Kind, name: &str, token: &str, key_authorization: &str) -> Result<(), &'static str> {
    let address = shared.wait_route(name, kind).await;
    match kind {
        Kind::TlsAlpn => validate_tls_alpn(address, name, key_authorization).await,
        Kind::Http => validate_http(address, name, token, key_authorization).await,
    }
}

async fn validate_tls_alpn(address: SocketAddr, name: &str, key_authorization: &str) -> Result<(), &'static str> {
    let mut config = ClientConfig::builder_with_provider(crate::provider())
        .with_safe_default_protocol_versions()
        .map_err(|_| "the validator cannot start TLS")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny))
        .with_no_client_auth();
    config.alpn_protocols = vec![ACME_TLS_ALPN.to_vec()];
    let server_name = ServerName::try_from(name.to_owned()).map_err(|_| "the name is not a DNS name")?;
    let tcp = TcpStream::connect(address).await.map_err(|_| "the validator cannot connect")?;
    let stream = TlsConnector::from(Arc::new(config)).connect(server_name, tcp).await.map_err(|_| "the TLS handshake failed")?;
    let (_, connection) = stream.get_ref();
    if connection.alpn_protocol() != Some(ACME_TLS_ALPN) {
        return Err("the server did not choose acme-tls/1");
    }
    let leaf = connection.peer_certificates().and_then(<[CertificateDer<'_>]>::first).ok_or("the server sent no certificate")?;
    check_validation_certificate(leaf, name, key_authorization)
}

/// RFC 8737, section 3: self-signed, the name as the only SAN, and the critical extension with the digest of the key
/// authorization.
fn check_validation_certificate(leaf: &CertificateDer<'_>, name: &str, key_authorization: &str) -> Result<(), &'static str> {
    use x509_parser::extensions::GeneralName;
    use x509_parser::prelude::{FromDer, X509Certificate};
    let (_, certificate) = X509Certificate::from_der(leaf).map_err(|_| "the certificate cannot be read")?;
    if certificate.issuer().as_raw() != certificate.subject().as_raw() {
        return Err("the certificate is not self-signed");
    }
    // The signature of the certificate is by its own key, not only the same name as issuer.
    let signed_by_itself = crate::provider().signature_verification_algorithms.all.iter().any(|algorithm| {
        algorithm
            .verify_signature(
                &certificate.tbs_certificate.subject_pki.subject_public_key.data,
                certificate.tbs_certificate.as_ref(),
                &certificate.signature_value.data,
            )
            .is_ok()
    });
    if !signed_by_itself {
        return Err("the certificate is not signed by its own key");
    }
    let names = certificate
        .subject_alternative_name()
        .map_err(|_| "the subject alternative name cannot be read")?
        .ok_or("the certificate has no subject alternative name")?;
    match names.value.general_names.as_slice() {
        [GeneralName::DNSName(only)] if only.eq_ignore_ascii_case(name) => {}
        _ => return Err("the only name of the certificate is not the name of the order"),
    }
    let extension = certificate
        .extensions()
        .iter()
        .find(|extension| extension.oid.to_id_string() == ACME_IDENTIFIER_OID)
        .ok_or("the certificate has no acmeIdentifier extension")?;
    if !extension.critical {
        return Err("the acmeIdentifier extension is not critical");
    }
    let mut expected = vec![0x04, 0x20];
    expected.extend_from_slice(Sha256::digest(key_authorization.as_bytes()).as_slice());
    if extension.value != expected.as_slice() {
        return Err("the acmeIdentifier extension has another digest");
    }
    Ok(())
}

async fn validate_http(address: SocketAddr, name: &str, token: &str, key_authorization: &str) -> Result<(), &'static str> {
    let mut stream = TcpStream::connect(address).await.map_err(|_| "the validator cannot connect")?;
    let request = format!("GET /.well-known/acme-challenge/{token} HTTP/1.1\r\nHost: {name}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.map_err(|_| "the validator cannot send its request")?;
    let mut answer = Vec::new();
    stream.take(1 << 16).read_to_end(&mut answer).await.map_err(|_| "the validator cannot read the answer")?;
    let text = String::from_utf8_lossy(&answer);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("the answer has no end of head")?;
    let status = head.lines().next().unwrap_or_default();
    if status.split_whitespace().nth(1) != Some("200") {
        return Err("the answer is not 200");
    }
    if body.trim() != key_authorization {
        return Err("the answer is not the key authorization");
    }
    Ok(())
}

// ---- finalize and the certificate ----

fn at(ms: i64) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).ok()
}

/// What `issue` cannot do.
enum IssueFault {
    BadCsr,
    Internal,
}

/// Signs the CSR on the clock of the test. Returns the chain and the `Issued` row.
fn issue(shared: &Shared, csr: &[u8], name: &str) -> Result<(String, Issued), IssueFault> {
    let mut request =
        CertificateSigningRequestParams::from_der(&CertificateSigningRequestDer::from(csr.to_vec())).map_err(|_| IssueFault::BadCsr)?;
    let names = &request.params.subject_alt_names;
    if !matches!(names.as_slice(), [SanType::DnsName(only)] if only.as_str().eq_ignore_ascii_case(name)) {
        return Err(IssueFault::BadCsr);
    }
    let (life, misissue) = {
        let mut state = shared.state();
        (state.life, std::mem::take(&mut state.misissue))
    };
    let leaf_name = if misissue { "other.invalid" } else { name };
    if misissue {
        request.params.subject_alt_names = vec![SanType::DnsName(leaf_name.try_into().map_err(|_| IssueFault::Internal)?)];
    }
    let now_ms = shared.clock.now_ms();
    let life_ms = i64::try_from(life.as_millis()).map_err(|_| IssueFault::Internal)?;
    let not_after_ms = now_ms.checked_add(life_ms).ok_or(IssueFault::Internal)?;
    request.params.not_before = at(now_ms).ok_or(IssueFault::Internal)?;
    request.params.not_after = at(not_after_ms).ok_or(IssueFault::Internal)?;
    let mut serial = [0_u8; 16];
    getrandom::fill(&mut serial).map_err(|_| IssueFault::Internal)?;
    // A positive INTEGER: the high bit of the first byte stays clear, and the first byte stays set so no byte is cut.
    serial[0] = (serial[0] & 0x7f) | 0x40;
    request.params.serial_number = Some(SerialNumber::from_slice(&serial));
    let leaf = request.signed_by(&shared.authority.issuer).map_err(|_| IssueFault::Internal)?;
    let chain = format!("{}{}", leaf.pem(), shared.authority.issuer.pem());
    Ok((chain, Issued { name: leaf_name.to_owned(), serial: serial.to_vec(), not_after_ms }))
}

fn finalize(shared: &Shared, request: &Verified, id: usize) -> Response {
    let read = owned_order(shared, request, id, |state, index| (state.orders[index].name.clone(), state.orders[index].status));
    let (name, status) = match read {
        Ok(read) => read,
        Err(response) => return response,
    };
    if status != "ready" {
        return problem(StatusCode::FORBIDDEN, "orderNotReady", "the order is not ready");
    }
    let Some(csr) = request.payload.get("csr").and_then(Value::as_str).and_then(decode) else {
        return problem(StatusCode::BAD_REQUEST, "badCSR", "the csr is not base64url");
    };
    let (chain, issued) = match issue(shared, &csr, &name) {
        Ok(done) => done,
        Err(IssueFault::BadCsr) => return problem(StatusCode::BAD_REQUEST, "badCSR", "the csr does not name the identifier of the order"),
        Err(IssueFault::Internal) => return fault(),
    };
    let body = {
        let mut state = shared.state();
        state.issued.push(issued);
        let count = state.issued.len();
        let Some(order) = state.orders.get_mut(id - 1) else {
            return fault();
        };
        order.status = "valid";
        order.chain_pem = Some(chain);
        let body = order_body(shared, id, order, false);
        shared.issued_count.send_replace(count);
        body
    };
    json_ok(StatusCode::OK, &body)
}

fn certificate(shared: &Shared, request: &Verified, id: usize) -> Response {
    let chain = owned_order(shared, request, id, |state, index| state.orders[index].chain_pem.clone());
    match chain {
        Ok(Some(chain)) => (StatusCode::OK, [(header::CONTENT_TYPE, "application/pem-certificate-chain")], chain).into_response(),
        Ok(None) => problem(StatusCode::NOT_FOUND, "malformed", "the order has no certificate"),
        Err(response) => response,
    }
}
