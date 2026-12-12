//! A test OIDC provider in the process (feature `test-support`; plan Task 32): an HTTP server on 127.0.0.1 with a
//! discovery document and a key set, and Ed25519 signing keys that the test holds. Some paths break a rule of spec
//! 20.3 on purpose: a redirect, a body of more than 1 MiB, an answer that never comes. Task 34 adds GitHub-like
//! endpoints, and Task 33 the authorization and token endpoints of a flow. Each helper panics when a part does not
//! work: it is a test helper.
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError},
};

use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use ferrobase_sync::time::Timer;
use jsonwebtoken::{
    Algorithm, EncodingKey, Header,
    jwk::{Jwk, JwkSet},
};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::oidc::client::{BODY_LIMIT, ProviderHttp};

/// The PKCS #8 v1 header of an Ed25519 private key (RFC 8410), before the 32 bytes of the seed.
const ED25519_PKCS8_HEADER: [u8; 16] = [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];

/// An Ed25519 key of a test, with its `kid`.
#[derive(Clone)]
pub struct TestKey {
    kid: String,
    der: Zeroizing<Vec<u8>>,
    public: [u8; 32],
}

impl std::fmt::Debug for TestKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestKey").field("kid", &self.kid).finish_non_exhaustive()
    }
}

impl TestKey {
    /// A new random key with the id `kid`.
    #[must_use]
    pub fn new(kid: &str) -> TestKey {
        let seed = Zeroizing::new(crate::random::bytes::<32>().expect("random bytes"));
        let public = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key().to_bytes();
        let mut der = Zeroizing::new(ED25519_PKCS8_HEADER.to_vec());
        der.extend_from_slice(seed.as_slice());
        TestKey { kid: kid.to_string(), der, public }
    }

    /// The key id.
    #[must_use]
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// The 32 bytes of the public key.
    #[must_use]
    pub fn public(&self) -> [u8; 32] {
        self.public
    }

    /// A JWT of `claims`, signed with EdDSA, with this key's `kid` in the header.
    #[must_use]
    pub fn sign(&self, claims: &Value) -> String {
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.kid.clone());
        jsonwebtoken::encode(&header, claims, &EncodingKey::from_ed_der(&self.der)).expect("a signed token")
    }

    /// The public JWK of this key, with its `kid` and `alg`.
    #[must_use]
    pub fn jwk(&self) -> Jwk {
        let mut jwk = Jwk::from_encoding_key(&EncodingKey::from_ed_der(&self.der), Algorithm::EdDSA).expect("a JWK");
        jwk.common.key_id = Some(self.kid.clone());
        jwk
    }

    /// The key set of `keys`.
    #[must_use]
    pub fn set(keys: &[&TestKey]) -> JwkSet {
        JwkSet { keys: keys.iter().map(|key| key.jwk()).collect() }
    }
}

/// What the test changes, and the requests that came.
struct ProviderState {
    issuer: String,
    issuer_claim: Mutex<String>,
    algs: Mutex<Vec<String>>,
    keys: Mutex<Vec<TestKey>>,
    requests: Mutex<HashMap<String, usize>>,
    hang: tokio::sync::Notify,
    /// True when `/jwks` answers 500.
    jwks_fails: std::sync::atomic::AtomicBool,
}

/// A test OIDC provider on a free port of 127.0.0.1. Dropping it stops the server.
pub struct TestProvider {
    address: SocketAddr,
    state: Arc<ProviderState>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl std::fmt::Debug for TestProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestProvider").field("address", &self.address).finish_non_exhaustive()
    }
}

impl TestProvider {
    /// Starts the provider with one key, `k1`, and the algorithm list `["EdDSA"]`.
    pub async fn start() -> TestProvider {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("a port");
        let address = listener.local_addr().expect("the address");
        let issuer = format!("http://{address}");
        let state = Arc::new(ProviderState {
            issuer: issuer.clone(),
            issuer_claim: Mutex::new(issuer),
            algs: Mutex::new(vec!["EdDSA".to_string()]),
            keys: Mutex::new(vec![TestKey::new("k1")]),
            requests: Mutex::default(),
            hang: tokio::sync::Notify::new(),
            jwks_fails: std::sync::atomic::AtomicBool::new(false),
        });
        let app = Router::new().fallback(answer).with_state(state.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        TestProvider { address, state, task }
    }

    /// The issuer: `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn issuer(&self) -> String {
        self.state.issuer.clone()
    }

    /// A client of the provider requests that also reaches this provider's plain HTTP origin.
    #[must_use]
    pub fn http(&self, timer: Arc<dyn Timer>) -> ProviderHttp {
        ProviderHttp::new(timer, Some(&self.state.issuer)).expect("a client")
    }

    /// The `issuer` that the discovery document names from now on.
    pub fn set_issuer_claim(&self, issuer: &str) {
        issuer.clone_into(&mut self.state.issuer_claim.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// The `id_token_signing_alg_values_supported` of the document from now on.
    pub fn set_algs(&self, algs: &[&str]) {
        *self.state.algs.lock().unwrap_or_else(PoisonError::into_inner) = algs.iter().map(ToString::to_string).collect();
    }

    /// The count of the requests of `path` so far.
    #[must_use]
    pub fn requests(&self, path: &str) -> usize {
        self.state.requests.lock().unwrap_or_else(PoisonError::into_inner).get(path).copied().unwrap_or(0)
    }

    /// The key that signs from now on.
    #[must_use]
    pub fn key(&self) -> TestKey {
        self.state.keys.lock().unwrap_or_else(PoisonError::into_inner).last().cloned().expect("a key")
    }

    /// The `kid` of the key that signs.
    #[must_use]
    pub fn kid(&self) -> String {
        self.key().kid
    }

    /// A new key `kid` in the key set, which signs from now on; the older keys stay in the set.
    pub fn add_key(&self, kid: &str) -> TestKey {
        let key = TestKey::new(kid);
        self.state.keys.lock().unwrap_or_else(PoisonError::into_inner).push(key.clone());
        key
    }

    /// A JWT of `claims` signed with the key that signs.
    #[must_use]
    pub fn sign(&self, claims: &Value) -> String {
        self.key().sign(claims)
    }

    /// Ends when a request of `/hang` came (it never gets an answer).
    pub async fn hang_reached(&self) {
        self.state.hang.notified().await;
    }

    /// From now on `/jwks` answers 500 when `fails`.
    pub fn set_jwks_fails(&self, fails: bool) {
        self.state.jwks_fails.store(fails, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Each path of the provider.
async fn answer(State(state): State<Arc<ProviderState>>, uri: Uri) -> Response {
    let path = uri.path().to_string();
    *state.requests.lock().unwrap_or_else(PoisonError::into_inner).entry(path.clone()).or_default() += 1;
    let issuer = &state.issuer;
    match path.as_str() {
        "/.well-known/openid-configuration" => {
            let claim = state.issuer_claim.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let algs = state.algs.lock().unwrap_or_else(PoisonError::into_inner).clone();
            Json(json!({
                "issuer": claim,
                "authorization_endpoint": format!("{issuer}/authorize"),
                "token_endpoint": format!("{issuer}/token"),
                "jwks_uri": format!("{issuer}/jwks"),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": algs,
                "authorization_response_iss_parameter_supported": true,
                "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
            }))
            .into_response()
        }
        "/jwks" if state.jwks_fails.load(std::sync::atomic::Ordering::SeqCst) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        // A JSON string of more than 1 MiB in chunks, with no Content-Length.
        "/big-stream" => {
            let last = BODY_LIMIT / 4096;
            let chunks = (0..=last).map(move |n| {
                let mut chunk = vec![b'a'; 4096];
                if n == 0 {
                    chunk[0] = b'"';
                }
                if n == last {
                    chunk[4095] = b'"';
                }
                Ok::<_, std::io::Error>(axum::body::Bytes::from(chunk))
            });
            ([(header::CONTENT_TYPE, "application/json")], axum::body::Body::from_stream(futures_util::stream::iter(chunks)))
                .into_response()
        }
        "/jwks" => {
            let keys: Vec<TestKey> = state.keys.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let refs: Vec<&TestKey> = keys.iter().collect();
            Json(serde_json::to_value(TestKey::set(&refs)).expect("a key set")).into_response()
        }
        "/redirect" => (StatusCode::FOUND, [(header::LOCATION, format!("{issuer}/jwks"))]).into_response(),
        // A JSON text of exactly 1 MiB, and one byte more.
        "/one-mib" => json_text(BODY_LIMIT),
        "/big" => json_text(BODY_LIMIT + 1),
        "/hang" => {
            state.hang.notify_one();
            std::future::pending::<Response>().await
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A JSON string of `bytes` bytes with its quotes.
fn json_text(bytes: usize) -> Response {
    let body = format!("\"{}\"", "a".repeat(bytes - 2));
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}
