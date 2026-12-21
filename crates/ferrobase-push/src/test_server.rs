//! The test APNs server and the test FCM server (feature `test-support`; part 1e-7, Task 2).
//!
//! Each server binds `127.0.0.1:0` and keeps its listener for its life. A test waits on an event (`requests_reach`,
//! `held_reach`, `sends_reach`), never on a time. The servers are test code: they take no care of a hostile client.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use bytes::Bytes;
use data_encoding::BASE64;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use rsa::pkcs1::EncodeRsaPublicKey;
use rsa::pkcs8::DecodePrivateKey;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use url::Url;

/// The grant type of ruling 9.
const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// The scope that the grant of the test FCM server asks.
const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
/// The audience of the grant: the token endpoint of Google.
const TOKEN_AUDIENCE: &str = "https://oauth2.googleapis.com/token";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The DER bytes of the PEM text of one key.
///
/// # Panics
/// When the text has no base64 body (a helper of tests).
#[must_use]
pub fn der_of_pem(pem: &str) -> Vec<u8> {
    let body: String = pem.lines().filter(|line| !line.starts_with("-----")).collect();
    BASE64.decode(body.as_bytes()).expect("a PEM key has base64 text")
}

/// The SEC1 point (`04 || X || Y`) of the public key of a PKCS #8 EC P-256 PEM key, for `ApnsServer`.
///
/// # Panics
/// When the text is not such a key (a helper of tests).
#[must_use]
pub fn sec1_of_pkcs8_pem(pem: &str) -> Vec<u8> {
    let key = p256::SecretKey::from_pkcs8_der(&der_of_pem(pem)).expect("a PKCS #8 EC P-256 key");
    key.public_key().to_sec1_bytes().to_vec()
}

/// The PKCS #1 DER of the public key of a PKCS #8 RSA PEM key, for `FcmServer`.
///
/// # Panics
/// When the text is not such a key (a helper of tests).
#[must_use]
pub fn pkcs1_public_of_pkcs8_pem(pem: &str) -> Vec<u8> {
    let key = rsa::PrivateKey::from_pkcs8_der(&der_of_pem(pem)).expect("a PKCS #8 RSA key");
    key.to_public_key().to_pkcs1_der().expect("a PKCS #1 public key").as_bytes().to_vec()
}

/// A list that grows, and that a test can wait on.
struct Recorded<T> {
    items: Mutex<Vec<T>>,
    count: watch::Sender<usize>,
}

impl<T: Clone> Recorded<T> {
    fn new() -> Recorded<T> {
        Recorded { items: Mutex::new(Vec::new()), count: watch::Sender::new(0) }
    }

    fn push(&self, item: T) {
        let mut items = lock(&self.items);
        items.push(item);
        self.count.send_replace(items.len());
    }

    fn all(&self) -> Vec<T> {
        lock(&self.items).clone()
    }

    async fn reach(&self, count: usize) {
        let mut seen = self.count.subscribe();
        // The sender lives as long as the list.
        let _ = seen.wait_for(|seen| *seen >= count).await;
    }
}

/// The hold of a server: while it is on, each request waits before its answer.
struct Gate {
    held: watch::Sender<bool>,
    reached: watch::Sender<usize>,
}

impl Gate {
    fn new() -> Gate {
        Gate { held: watch::Sender::new(false), reached: watch::Sender::new(0) }
    }

    async fn pass(&self) {
        let mut held = self.held.subscribe();
        if !*held.borrow() {
            return;
        }
        self.reached.send_modify(|reached| *reached += 1);
        let _ = held.wait_for(|held| !*held).await;
    }

    fn hold(&self) {
        self.held.send_replace(true);
    }

    fn release(&self) {
        self.held.send_replace(false);
    }

    async fn reach(&self, count: usize) {
        let mut reached = self.reached.subscribe();
        let _ = reached.wait_for(|reached| *reached >= count).await;
    }
}

// ---- APNs ----

/// What the test APNs server answers for a device token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApnsAnswer {
    /// `200`.
    Ok,
    /// The status with the JSON body `{"reason": …}`.
    Status {
        /// The HTTP status.
        status: u16,
        /// The reason of Apple.
        reason: &'static str,
    },
}

/// One request that the test APNs server got.
#[derive(Debug, Clone)]
pub struct ApnsRequest {
    /// The HTTP version of the request.
    pub version: hyper::Version,
    /// The path of the request.
    pub path: String,
    /// The device token of the path.
    pub token: String,
    /// The headers, with lower-case names.
    pub headers: BTreeMap<String, String>,
    /// The JSON body (`null` when it is not JSON).
    pub body: Value,
    /// The bearer token (empty when there is none).
    pub provider_token: String,
    /// The `kid` of the provider token (empty when it has none).
    pub kid: String,
    /// The `iss` of the provider token (empty for a token that does not verify).
    pub iss: String,
    /// The `iat` of the provider token (0 for a token that does not verify).
    pub iat: i64,
}

struct ApnsState {
    team_id: String,
    key_id: String,
    public_sec1: Vec<u8>,
    answers: HashMap<String, ApnsAnswer>,
}

struct ApnsShared {
    state: Mutex<ApnsState>,
    expire_once: AtomicBool,
    expire_before: AtomicI64,
    requests: Recorded<ApnsRequest>,
    gate: Gate,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
}

/// An APNs server over HTTP/2 and TLS (ALPN `h2` only). It checks each provider token with the public key it was given
/// (ES256, the `kid` and the `iss` it was given) and answers `403 InvalidProviderToken` for a bad one.
pub struct ApnsServer {
    shared: Arc<ApnsShared>,
    url: Url,
    task: JoinHandle<()>,
}

impl ApnsServer {
    /// Starts the server on `127.0.0.1:0`. `tls` is the config of the test (its chain); the server sets the ALPN to `h2`.
    ///
    /// # Errors
    /// When the listener cannot be bound.
    pub async fn start(tls: Arc<rustls::ServerConfig>, team_id: &str, key_id: &str, public_sec1: Vec<u8>) -> io::Result<ApnsServer> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let url = Url::parse(&format!("https://localhost:{port}")).map_err(io::Error::other)?;
        let mut config = (*tls).clone();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let shared = Arc::new(ApnsShared {
            state: Mutex::new(ApnsState { team_id: team_id.to_owned(), key_id: key_id.to_owned(), public_sec1, answers: HashMap::new() }),
            expire_once: AtomicBool::new(false),
            expire_before: AtomicI64::new(0),
            requests: Recorded::new(),
            gate: Gate::new(),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
        });
        let task = ferrobase_spawn::spawn(apns_accept(listener, acceptor, Arc::clone(&shared)));
        Ok(ApnsServer { shared, url, task })
    }

    /// `https://localhost:<port>`.
    #[must_use]
    pub fn url(&self) -> Url {
        self.url.clone()
    }

    /// A new key (ruling 17): the next provider tokens must have this `kid` and this public key.
    pub fn set_key(&self, key_id: &str, public_sec1: Vec<u8>) {
        let mut state = lock(&self.shared.state);
        state.key_id = key_id.to_owned();
        state.public_sec1 = public_sec1;
    }

    /// The answer for a device token (the default is `Ok`).
    pub fn answer(&self, token: &str, answer: ApnsAnswer) {
        lock(&self.shared.state).answers.insert(token.to_owned(), answer);
    }

    /// The next request that has a good provider token gets `403 ExpiredProviderToken`.
    pub fn expire_provider_token_once(&self) {
        self.shared.expire_once.store(true, Ordering::SeqCst);
    }

    /// Each request whose provider token has an `iat` (seconds) below `iat` gets `403 ExpiredProviderToken`, for as long as
    /// the server runs: a token that was made later is good.
    pub fn expire_provider_tokens_before(&self, iat: i64) {
        self.shared.expire_before.store(iat, Ordering::SeqCst);
    }

    /// Each request that the server got, oldest first.
    #[must_use]
    pub fn requests(&self) -> Vec<ApnsRequest> {
        self.shared.requests.all()
    }

    /// Resolves when the server has got `count` requests.
    pub async fn requests_reach(&self, count: usize) {
        self.shared.requests.reach(count).await;
    }

    /// From now on each request waits before its answer, until `release`.
    pub fn hold(&self) {
        self.shared.gate.hold();
    }

    /// Lets the held requests (and each later one) answer.
    pub fn release(&self) {
        self.shared.gate.release();
    }

    /// Resolves when `count` requests have waited at the hold.
    pub async fn held_reach(&self, count: usize) {
        self.shared.gate.reach(count).await;
    }

    /// The most requests that were between their start and their answer at one time.
    #[must_use]
    pub fn max_in_flight(&self) -> usize {
        self.shared.max_in_flight.load(Ordering::SeqCst)
    }
}

impl Drop for ApnsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn apns_accept(listener: TcpListener, acceptor: tokio_rustls::TlsAcceptor, shared: Arc<ApnsShared>) {
    // The set drops with this task, and ends each connection that is still open.
    let mut connections = JoinSet::new();
    loop {
        let Ok((stream, _)) = listener.accept().await else { return };
        while connections.try_join_next().is_some() {}
        let acceptor = acceptor.clone();
        let shared = Arc::clone(&shared);
        ferrobase_spawn::spawn_in(&mut connections, async move {
            // A client with no `h2` in its ALPN fails here.
            let Ok(tls) = acceptor.accept(stream).await else { return };
            let service = service_fn(move |request| apns_handle(Arc::clone(&shared), request));
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new()).serve_connection(TokioIo::new(tls), service).await;
        });
    }
}

/// Counts a request between its start and its answer.
struct Flight<'a>(&'a ApnsShared);

impl<'a> Flight<'a> {
    fn enter(shared: &'a ApnsShared) -> Flight<'a> {
        let now = shared.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        shared.max_in_flight.fetch_max(now, Ordering::SeqCst);
        Flight(shared)
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

fn apns_response(status: u16, body: Option<Value>) -> Response<Full<Bytes>> {
    let bytes = body.map(|value| value.to_string()).unwrap_or_default();
    let mut response = Response::new(Full::new(Bytes::from(bytes)));
    *response.status_mut() = hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::INTERNAL_SERVER_ERROR);
    response
}

/// What a provider token says, when it verifies.
struct Provider {
    iss: String,
    iat: i64,
}

fn verify_provider_token(token: &str, state: &ApnsState) -> Option<Provider> {
    let data =
        jsonwebtoken::decode::<Value>(token, &DecodingKey::from_ec_der(&state.public_sec1), &jwt_validation(Algorithm::ES256)).ok()?;
    let iss = data.claims["iss"].as_str()?.to_owned();
    let iat = data.claims["iat"].as_i64()?;
    Some(Provider { iss, iat })
}

async fn apns_handle(shared: Arc<ApnsShared>, request: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let _flight = Flight::enter(&shared);
    let (parts, body) = request.into_parts();
    let bytes = body.collect().await.map(http_body_util::Collected::to_bytes).unwrap_or_default();
    let headers: BTreeMap<String, String> = parts
        .headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();
    let path = parts.uri.path().to_owned();
    let Some(device) = path.strip_prefix("/3/device/").map(str::to_owned) else {
        return Ok(apns_response(404, Some(json!({"reason": "BadPath"}))));
    };
    let provider_token = headers
        .get("authorization")
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.to_owned())
        .unwrap_or_default();
    let kid = jsonwebtoken::decode_header(&provider_token).ok().and_then(|header| header.kid).unwrap_or_default();
    let (verdict, answer) = {
        let state = lock(&shared.state);
        let provider = verify_provider_token(&provider_token, &state);
        let valid = provider.as_ref().is_some_and(|provider| provider.iss == state.team_id) && kid == state.key_id;
        (provider.filter(|_| valid), state.answers.get(&device).cloned().unwrap_or(ApnsAnswer::Ok))
    };
    shared.requests.push(ApnsRequest {
        version: parts.version,
        path,
        token: device,
        headers,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        provider_token,
        kid,
        iss: verdict.as_ref().map(|provider| provider.iss.clone()).unwrap_or_default(),
        iat: verdict.as_ref().map_or(0, |provider| provider.iat),
    });
    if verdict.is_none() {
        return Ok(apns_response(403, Some(json!({"reason": "InvalidProviderToken"}))));
    }
    let old = verdict.as_ref().is_some_and(|provider| provider.iat < shared.expire_before.load(Ordering::SeqCst));
    if old || shared.expire_once.swap(false, Ordering::SeqCst) {
        return Ok(apns_response(403, Some(json!({"reason": "ExpiredProviderToken"}))));
    }
    shared.gate.pass().await;
    Ok(match answer {
        ApnsAnswer::Ok => apns_response(200, None),
        ApnsAnswer::Status { status, reason } => apns_response(status, Some(json!({"reason": reason}))),
    })
}

// ---- FCM ----

/// What the test FCM server answers for a device token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FcmAnswer {
    /// `200`.
    Ok,
    /// The status with the error body of FCM.
    Error {
        /// The HTTP status.
        status: u16,
        /// The `errorCode` of the `FcmError` detail, when there is one.
        error_code: Option<&'static str>,
    },
}

/// One send that the test FCM server got.
#[derive(Debug, Clone)]
pub struct FcmRequest {
    /// The project of the path.
    pub project: String,
    /// The bearer token (empty when there is none), also when it is not live.
    pub access_token: String,
    /// The JSON body (`null` when it is not JSON).
    pub body: Value,
}

struct FcmState {
    client_email: String,
    public_pkcs1: Vec<u8>,
    expires_in: u64,
    answers: HashMap<String, FcmAnswer>,
    live: HashSet<String>,
    grants: usize,
    grant_attempts: usize,
    grant_status: Option<u16>,
}

struct FcmShared {
    state: Mutex<FcmState>,
    sends: Recorded<FcmRequest>,
    gate: Gate,
    grant_gate: Gate,
}

/// An FCM server over HTTP/1.1 on a loopback address: `POST /token` (the grant; it checks the RS256 JWT with the public
/// key it was given, its `iss`, `scope` and `aud`) and `POST /v1/projects/{project}/messages:send`.
pub struct FcmServer {
    shared: Arc<FcmShared>,
    port: u16,
    task: JoinHandle<()>,
}

impl FcmServer {
    /// Starts the server on `127.0.0.1:0`.
    ///
    /// # Errors
    /// When the listener cannot be bound.
    pub async fn start(client_email: &str, public_pkcs1: Vec<u8>) -> io::Result<FcmServer> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(FcmShared {
            state: Mutex::new(FcmState {
                client_email: client_email.to_owned(),
                public_pkcs1,
                expires_in: 3_600,
                answers: HashMap::new(),
                live: HashSet::new(),
                grants: 0,
                grant_attempts: 0,
                grant_status: None,
            }),
            sends: Recorded::new(),
            gate: Gate::new(),
            grant_gate: Gate::new(),
        });
        let router = Router::new()
            .route("/token", post(fcm_token))
            .route("/v1/projects/{project}/messages:send", post(fcm_send))
            .with_state(Arc::clone(&shared));
        let task = ferrobase_spawn::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(FcmServer { shared, port, task })
    }

    /// `http://127.0.0.1:<port>/token`.
    ///
    /// # Panics
    /// Never: the text is a valid URL.
    #[must_use]
    pub fn token_url(&self) -> Url {
        Url::parse(&format!("http://127.0.0.1:{}/token", self.port)).expect("a loopback URL")
    }

    /// `http://127.0.0.1:<port>`.
    ///
    /// # Panics
    /// Never: the text is a valid URL.
    #[must_use]
    pub fn send_url(&self) -> Url {
        Url::parse(&format!("http://127.0.0.1:{}", self.port)).expect("a loopback URL")
    }

    /// A new key: the next grants must be signed for this account with this public key.
    pub fn set_key(&self, client_email: &str, public_pkcs1: Vec<u8>) {
        let mut state = lock(&self.shared.state);
        state.client_email = client_email.to_owned();
        state.public_pkcs1 = public_pkcs1;
    }

    /// The `expires_in` of the next grants (the default is 3 600).
    pub fn set_expires_in(&self, seconds: u64) {
        lock(&self.shared.state).expires_in = seconds;
    }

    /// The answer for a device token (the default is `Ok`).
    pub fn answer(&self, token: &str, answer: FcmAnswer) {
        lock(&self.shared.state).answers.insert(token.to_owned(), answer);
    }

    /// Each access token that was given so far gets `401` from now on.
    pub fn expire_access_tokens(&self) {
        lock(&self.shared.state).live.clear();
    }

    /// From now on each grant POST gets `status` with an error body (`None`: the normal answers again).
    pub fn fail_grants(&self, status: Option<u16>) {
        lock(&self.shared.state).grant_status = status;
    }

    /// The number of grant POSTs that the server got, whatever its answer.
    #[must_use]
    pub fn grant_attempts(&self) -> usize {
        lock(&self.shared.state).grant_attempts
    }

    /// The number of grants that were given.
    #[must_use]
    pub fn grants(&self) -> usize {
        lock(&self.shared.state).grants
    }

    /// Each send that the server got (also one that got `401`), oldest first.
    #[must_use]
    pub fn sends(&self) -> Vec<FcmRequest> {
        self.shared.sends.all()
    }

    /// Resolves when the server has got `count` sends.
    pub async fn sends_reach(&self, count: usize) {
        self.shared.sends.reach(count).await;
    }

    /// From now on each send with a live token waits before its answer, until `release`.
    pub fn hold(&self) {
        self.shared.gate.hold();
    }

    /// Lets the held sends (and each later one) answer.
    pub fn release(&self) {
        self.shared.gate.release();
    }

    /// Resolves when `count` sends have waited at the hold.
    pub async fn held_reach(&self, count: usize) {
        self.shared.gate.reach(count).await;
    }

    /// From now on each grant POST waits (after it is counted) before its answer, until `release_grants`.
    pub fn hold_grants(&self) {
        self.shared.grant_gate.hold();
    }

    /// Lets the held grant POSTs (and each later one) answer.
    pub fn release_grants(&self) {
        self.shared.grant_gate.release();
    }

    /// Resolves when `count` grant POSTs have waited at the hold.
    pub async fn held_grants_reach(&self, count: usize) {
        self.shared.grant_gate.reach(count).await;
    }
}

impl Drop for FcmServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn fcm_json(status: u16, body: &Value) -> Response {
    (StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), axum::Json(body.clone())).into_response()
}

fn grant_is_valid(state: &FcmState, assertion: &str) -> bool {
    let key = DecodingKey::from_rsa_der(&state.public_pkcs1);
    let Ok(data) = jsonwebtoken::decode::<Value>(assertion, &key, &jwt_validation(Algorithm::RS256)) else {
        return false;
    };
    let claims = &data.claims;
    let lifetime = claims["exp"].as_i64().zip(claims["iat"].as_i64()).map(|(exp, iat)| exp - iat);
    claims["iss"] == state.client_email.as_str()
        && claims["scope"] == FCM_SCOPE
        && claims["aud"] == TOKEN_AUDIENCE
        && lifetime == Some(3_600)
}

async fn fcm_token(State(shared): State<Arc<FcmShared>>, body: Bytes) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    lock(&shared.state).grant_attempts += 1;
    shared.grant_gate.pass().await;
    let mut state = lock(&shared.state);
    if let Some(status) = state.grant_status {
        return fcm_json(status, &json!({"error": "refused"}));
    }
    let grant = form.get("grant_type").is_some_and(|grant| grant == GRANT_TYPE);
    let valid = grant && form.get("assertion").is_some_and(|assertion| grant_is_valid(&state, assertion));
    if !valid {
        return fcm_json(400, &json!({"error": "invalid_grant"}));
    }
    state.grants += 1;
    let token = format!("fcm-access-{}", state.grants);
    state.live.insert(token.clone());
    fcm_json(200, &json!({"access_token": token, "expires_in": state.expires_in, "token_type": "Bearer"}))
}

async fn fcm_send(State(shared): State<Arc<FcmShared>>, Path(project): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let access_token = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.to_owned())
        .unwrap_or_default();
    let message: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let device = message["message"]["token"].as_str().unwrap_or_default().to_owned();
    let (live, answer) = {
        let state = lock(&shared.state);
        (state.live.contains(&access_token), state.answers.get(&device).cloned().unwrap_or(FcmAnswer::Ok))
    };
    shared.sends.push(FcmRequest { project, access_token, body: message });
    if !live {
        return fcm_json(401, &json!({"error": {"code": 401, "status": "UNAUTHENTICATED"}}));
    }
    shared.gate.pass().await;
    match answer {
        FcmAnswer::Ok => fcm_json(200, &json!({"name": "projects/test/messages/1"})),
        FcmAnswer::Error { status, error_code } => {
            let mut error = json!({"code": status, "status": fcm_status_word(status)});
            if let Some(code) = error_code {
                error["details"] = json!([{"@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError", "errorCode": code}]);
            }
            fcm_json(status, &json!({"error": error}))
        }
    }
}

fn fcm_status_word(status: u16) -> &'static str {
    match status {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        429 => "RESOURCE_EXHAUSTED",
        500 => "INTERNAL",
        503 => "UNAVAILABLE",
        _ => "UNKNOWN",
    }
}

/// The unverified parts that the checks of a JWT share.
fn jwt_validation(algorithm: Algorithm) -> Validation {
    let mut validation = Validation::new(algorithm);
    validation.set_required_spec_claims::<&str>(&[]);
    validation.validate_exp = false;
    validation.validate_aud = false;
    validation
}
