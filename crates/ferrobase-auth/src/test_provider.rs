//! A test OIDC provider in the process (feature `test-support`; plan Task 32): an HTTP server on 127.0.0.1 with a
//! discovery document and a key set, and Ed25519 signing keys that the test holds. Some paths break a rule of spec
//! 20.3 on purpose: a redirect, a body of more than 1 MiB, an answer that never comes. It has the authorization and
//! token endpoints of an OIDC flow, and GitHub-like endpoints (`/login/oauth/authorize`, `/login/oauth/access_token`,
//! `/user`). [`TestEcKey`] is a key as Apple gives a team. Each helper panics when a part does not work: it is a test
//! helper.
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use ferrobase_data::Clock;
use ferrobase_sync::time::Timer;
use jsonwebtoken::{
    Algorithm, EncodingKey, Header,
    jwk::{Jwk, JwkSet},
};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::oidc::{
    client::{BODY_LIMIT, ProviderHttp},
    github::GithubEndpoints,
};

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

/// The PKCS #8 v1 header of an EC P-256 private key (RFC 5915, RFC 5208) with no public key, before the 32 bytes of
/// the private scalar: the form of Apple's `.p8` key.
const P256_PKCS8_HEADER: [u8; 35] = [
    0x30, 0x41, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce,
    0x3d, 0x03, 0x01, 0x07, 0x04, 0x27, 0x30, 0x25, 0x02, 0x01, 0x01, 0x04, 0x20,
];

/// An EC P-256 key of a test, as Apple gives a team's key (a `.p8` file).
pub struct TestEcKey {
    der: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for TestEcKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestEcKey").finish_non_exhaustive()
    }
}

impl Default for TestEcKey {
    fn default() -> TestEcKey {
        TestEcKey::new()
    }
}

impl TestEcKey {
    /// A new random key. 32 random bytes are a valid scalar of P-256 but with a chance of about 2^-32.
    #[must_use]
    pub fn new() -> TestEcKey {
        let scalar = Zeroizing::new(crate::random::bytes::<32>().expect("random bytes"));
        let mut der = Zeroizing::new(P256_PKCS8_HEADER.to_vec());
        der.extend_from_slice(scalar.as_slice());
        TestEcKey { der }
    }

    /// The PEM text of the key, in lines of 64 characters, as in a `.p8` file.
    #[must_use]
    pub fn pem(&self) -> Zeroizing<String> {
        let body = Zeroizing::new(data_encoding::BASE64.encode(&self.der));
        let mut pem = Zeroizing::new(String::from("-----BEGIN PRIVATE KEY-----\n"));
        for line in body.as_bytes().chunks(64) {
            pem.push_str(&String::from_utf8_lossy(line));
            pem.push('\n');
        }
        pem.push_str("-----END PRIVATE KEY-----\n");
        pem
    }

    /// The public JWK of the key, for a check of a signature.
    #[must_use]
    pub fn jwk(&self) -> Jwk {
        Jwk::from_encoding_key(&EncodingKey::from_ec_der(&self.der), Algorithm::ES256).expect("a JWK")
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
    /// The person who signs in at the next `/authorize`: the subject and more claims of the ID token.
    person: Mutex<(String, Value)>,
    /// The `iss` of the redirect back to the server; `None` sends none.
    callback_iss: Mutex<Option<String>>,
    /// The query of each request of `/authorize`, in order.
    authorize_queries: Mutex<Vec<HashMap<String, String>>>,
    /// The codes that `/authorize` gave and `/token` did not take yet.
    grants: Mutex<HashMap<String, Grant>>,
    /// The clock of the times of an ID token: the server's clock, after [`TestProvider::use_clock`].
    clock: Mutex<Option<Arc<dyn Clock>>>,
    /// The client secret of each request of `/token`, in order.
    token_secrets: Mutex<Vec<String>>,
    /// The ID token of each answer of the OIDC `/token`, in order.
    id_tokens: Mutex<Vec<String>>,
    /// The answer of the GitHub-like `/user`.
    github_user: Mutex<Value>,
    /// The access tokens that the GitHub-like `/login/oauth/access_token` gave, in order.
    github_tokens: Mutex<Vec<String>>,
}

/// What `/authorize` gave a code for.
struct Grant {
    client_id: String,
    redirect_uri: String,
    nonce: String,
    challenge: String,
    subject: String,
    claims: Value,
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
            issuer_claim: Mutex::new(issuer.clone()),
            algs: Mutex::new(vec!["EdDSA".to_string()]),
            keys: Mutex::new(vec![TestKey::new("k1")]),
            requests: Mutex::default(),
            hang: tokio::sync::Notify::new(),
            jwks_fails: std::sync::atomic::AtomicBool::new(false),
            person: Mutex::new(("subject-1".to_string(), json!({}))),
            callback_iss: Mutex::new(Some(issuer)),
            authorize_queries: Mutex::default(),
            grants: Mutex::default(),
            clock: Mutex::default(),
            token_secrets: Mutex::default(),
            id_tokens: Mutex::default(),
            github_user: Mutex::new(json!({"id": 1, "login": "octocat"})),
            github_tokens: Mutex::default(),
        });
        let app = Router::new().fallback(answer).with_state(state.clone());
        let task = ferrobase_spawn::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        TestProvider { address, state, task }
    }

    /// The issuer: `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn issuer(&self) -> String {
        self.state.issuer.clone()
    }

    /// A client of the provider requests that also reaches this provider's plain HTTP origin, and that sends the
    /// requests of a `github` provider to this provider's GitHub-like endpoints.
    #[must_use]
    pub fn http(&self, timer: Arc<dyn Timer>) -> ProviderHttp {
        let issuer = &self.state.issuer;
        let github = GithubEndpoints {
            authorize: format!("{issuer}/login/oauth/authorize"),
            token: format!("{issuer}/login/oauth/access_token"),
            user: format!("{issuer}/user"),
        };
        ProviderHttp::new(timer, Some(issuer)).expect("a client").with_github(github)
    }

    /// The answer of the GitHub-like `/user` from now on (any JSON, so a test can send a wrong `id`).
    pub fn set_github_user(&self, user: Value) {
        *self.state.github_user.lock().unwrap_or_else(PoisonError::into_inner) = user;
    }

    /// The access tokens that the GitHub-like token endpoint gave so far.
    #[must_use]
    pub fn github_tokens(&self) -> Vec<String> {
        self.state.github_tokens.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The client secret of each request of the OIDC `/token` so far.
    #[must_use]
    pub fn token_secrets(&self) -> Vec<String> {
        self.state.token_secrets.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The ID token of each answer of the OIDC `/token` so far.
    #[must_use]
    pub fn id_tokens(&self) -> Vec<String> {
        self.state.id_tokens.lock().unwrap_or_else(PoisonError::into_inner).clone()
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

    /// The person who signs in at the next `/authorize`: the `sub` of the ID token, and more claims (such as `email`).
    pub fn set_person(&self, subject: &str, claims: Value) {
        *self.state.person.lock().unwrap_or_else(PoisonError::into_inner) = (subject.to_string(), claims);
    }

    /// The `iss` parameter of the redirect back to the server from now on; `None` sends none.
    pub fn set_callback_iss(&self, iss: Option<&str>) {
        *self.state.callback_iss.lock().unwrap_or_else(PoisonError::into_inner) = iss.map(ToString::to_string);
    }

    /// The query of each request of `/authorize` so far, in order.
    #[must_use]
    pub fn authorize_queries(&self) -> Vec<HashMap<String, String>> {
        self.state.authorize_queries.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The clock of the times of each ID token from now on (the server's clock).
    pub fn use_clock(&self, clock: Arc<dyn Clock>) {
        *self.state.clock.lock().unwrap_or_else(PoisonError::into_inner) = Some(clock);
    }
}

/// The pairs of a query or a form body.
fn pairs(text: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(text.as_bytes()).into_owned().collect()
}

/// The answer of an error of the OAuth form (RFC 6749, section 5.2).
fn oauth_error(error: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response()
}

/// `/authorize`: the person of [`TestProvider::set_person`] signs in at once; a redirect to `redirect_uri` with a code,
/// the `state` and the `iss`. A `login_hint` in the query names the subject of this one grant, with no more claims: a
/// test out of the process (the client tests of plan Task 35) picks its person so.
fn authorize(state: &ProviderState, query: &str) -> Response {
    let query = pairs(query);
    state.authorize_queries.lock().unwrap_or_else(PoisonError::into_inner).push(query.clone());
    let field = |name: &str| query.get(name).cloned();
    let (Some(client_id), Some(redirect_uri), Some(nonce), Some(challenge), Some(flow_state)) =
        (field("client_id"), field("redirect_uri"), field("nonce"), field("code_challenge"), field("state"))
    else {
        return oauth_error("invalid_request");
    };
    let code = data_encoding::BASE64URL_NOPAD.encode(&crate::random::bytes::<16>().expect("random bytes"));
    let (subject, claims) = match query.get("login_hint") {
        Some(hint) => (hint.clone(), json!({})),
        None => state.person.lock().unwrap_or_else(PoisonError::into_inner).clone(),
    };
    let mut back = url::Url::parse(&redirect_uri).expect("the redirect URI is a URL");
    {
        let mut query = back.query_pairs_mut();
        query.append_pair("code", &code).append_pair("state", &flow_state);
        if let Some(iss) = state.callback_iss.lock().unwrap_or_else(PoisonError::into_inner).as_deref() {
            query.append_pair("iss", iss);
        }
    }
    let grant = Grant { client_id, redirect_uri, nonce, challenge, subject, claims };
    state.grants.lock().unwrap_or_else(PoisonError::into_inner).insert(code, grant);
    (StatusCode::FOUND, [(header::LOCATION, back.to_string())]).into_response()
}

/// `/token`: a code of `/authorize`, one time, with its `redirect_uri`, the PKCE verifier of its challenge and a
/// client id (in Basic or in the form) gives an ID token, signed with the key that signs.
fn token(state: &ProviderState, headers: &HeaderMap, body: &[u8]) -> Response {
    let form = pairs(&String::from_utf8_lossy(body));
    let Some(grant) = form.get("code").and_then(|code| state.grants.lock().unwrap_or_else(PoisonError::into_inner).remove(code)) else {
        return oauth_error("invalid_grant");
    };
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    let challenge = data_encoding::BASE64URL_NOPAD.encode(&crate::random::sha256(&verifier));
    let basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Basic "))
        .and_then(|value| data_encoding::BASE64.decode(value.as_bytes()).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| {
            text.split_once(':').map(|(id, secret)| {
                let decode = |text: &str| pairs(&format!("v={text}")).remove("v").unwrap_or_default();
                (decode(id), decode(secret))
            })
        });
    let secret = basic.as_ref().map(|(_, secret)| secret.clone()).or_else(|| form.get("client_secret").cloned()).unwrap_or_default();
    state.token_secrets.lock().unwrap_or_else(PoisonError::into_inner).push(secret);
    let client = basic.map(|(id, _)| id).or_else(|| form.get("client_id").cloned());
    if form.get("grant_type").map(String::as_str) != Some("authorization_code")
        || form.get("redirect_uri") != Some(&grant.redirect_uri)
        || challenge != grant.challenge
        || client.as_deref() != Some(grant.client_id.as_str())
    {
        return oauth_error("invalid_grant");
    }
    let now = state.clock.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or_else(
        || {
            let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            i64::try_from(since.as_secs()).unwrap_or(0)
        },
        |clock| clock.now_ms() / 1000,
    );
    let mut claims = json!({
        "iss": state.issuer, "aud": grant.client_id, "sub": grant.subject, "nonce": grant.nonce, "iat": now, "exp": now + 300,
    });
    if let (Some(all), Some(more)) = (claims.as_object_mut(), grant.claims.as_object()) {
        all.extend(more.clone());
    }
    let key = state.keys.lock().unwrap_or_else(PoisonError::into_inner).last().cloned().expect("a key");
    let id_token = key.sign(&claims);
    state.id_tokens.lock().unwrap_or_else(PoisonError::into_inner).push(id_token.clone());
    Json(json!({"access_token": "test-access-token", "token_type": "Bearer", "expires_in": 300, "id_token": id_token})).into_response()
}

/// The GitHub-like `/login/oauth/authorize`: a redirect to `redirect_uri` with a code and the `state`, and no `iss`
/// (GitHub sends none).
fn github_authorize(state: &ProviderState, query: &str) -> Response {
    let query = pairs(query);
    state.authorize_queries.lock().unwrap_or_else(PoisonError::into_inner).push(query.clone());
    let field = |name: &str| query.get(name).cloned();
    let (Some(client_id), Some(redirect_uri), Some(challenge), Some(flow_state)) =
        (field("client_id"), field("redirect_uri"), field("code_challenge"), field("state"))
    else {
        return oauth_error("invalid_request");
    };
    let code = data_encoding::BASE64URL_NOPAD.encode(&crate::random::bytes::<16>().expect("random bytes"));
    let mut back = url::Url::parse(&redirect_uri).expect("the redirect URI is a URL");
    back.query_pairs_mut().append_pair("code", &code).append_pair("state", &flow_state);
    let grant = Grant { client_id, redirect_uri, nonce: String::new(), challenge, subject: String::new(), claims: Value::Null };
    state.grants.lock().unwrap_or_else(PoisonError::into_inner).insert(code, grant);
    (StatusCode::FOUND, [(header::LOCATION, back.to_string())]).into_response()
}

/// The GitHub-like `/login/oauth/access_token`: a code of `/login/oauth/authorize`, one time, with its `redirect_uri`,
/// its PKCE verifier, the client id and a client secret in the form, gives an access token. As GitHub, a refusal is a
/// 200 answer with `error`.
fn github_token(state: &ProviderState, body: &[u8]) -> Response {
    let form = pairs(&String::from_utf8_lossy(body));
    let refused = || Json(json!({"error": "bad_verification_code"})).into_response();
    let Some(grant) = form.get("code").and_then(|code| state.grants.lock().unwrap_or_else(PoisonError::into_inner).remove(code)) else {
        return refused();
    };
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    let challenge = data_encoding::BASE64URL_NOPAD.encode(&crate::random::sha256(&verifier));
    if form.get("redirect_uri") != Some(&grant.redirect_uri)
        || challenge != grant.challenge
        || form.get("client_id") != Some(&grant.client_id)
        || form.get("client_secret").is_none_or(String::is_empty)
    {
        return refused();
    }
    let token = format!("MARKgho_{}", data_encoding::HEXLOWER.encode(&crate::random::bytes::<16>().expect("random bytes")));
    state.github_tokens.lock().unwrap_or_else(PoisonError::into_inner).push(token.clone());
    Json(json!({"access_token": token, "token_type": "bearer", "scope": ""})).into_response()
}

/// The GitHub-like `/user`: with a `User-Agent` (GitHub refuses a request with none) and the bearer of an access token
/// that the token endpoint gave, the answer of [`TestProvider::set_github_user`].
fn github_user(state: &ProviderState, headers: &HeaderMap) -> Response {
    let bearer = headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()).and_then(|value| value.strip_prefix("Bearer "));
    let known = bearer.is_some_and(|token| state.github_tokens.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|t| t == token));
    if !known || !headers.contains_key(header::USER_AGENT) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.github_user.lock().unwrap_or_else(PoisonError::into_inner).clone()).into_response()
}

/// Each path of the provider.
async fn answer(State(state): State<Arc<ProviderState>>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let path = uri.path().to_string();
    *state.requests.lock().unwrap_or_else(PoisonError::into_inner).entry(path.clone()).or_default() += 1;
    let issuer = &state.issuer;
    match path.as_str() {
        "/authorize" => authorize(&state, uri.query().unwrap_or_default()),
        "/token" => token(&state, &headers, &body),
        "/login/oauth/authorize" => github_authorize(&state, uri.query().unwrap_or_default()),
        "/login/oauth/access_token" => github_token(&state, &body),
        "/user" => github_user(&state, &headers),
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

/// The return template of a web provider flow in the tests: the public URL of a test server, with the code after `#`.
pub const TEST_OAUTH_RETURN: &str = "https://app.example.test/oauth#code={token}";

/// A PKCE pair of a client (RFC 7636, S256): the verifier (43 characters) and its challenge.
#[must_use]
pub fn pkce() -> (String, String) {
    let verifier = data_encoding::BASE64URL_NOPAD.encode(&crate::random::bytes::<32>().expect("random bytes"));
    let challenge = data_encoding::BASE64URL_NOPAD.encode(&crate::random::sha256(&verifier));
    (verifier, challenge)
}

/// The pairs of the fragment of `url` (after `#`); empty when it has none.
#[must_use]
pub fn fragment(url: &str) -> HashMap<String, String> {
    url.split_once('#').map(|(_, fragment)| pairs(fragment)).unwrap_or_default()
}

/// The path and the query of `url`: an absolute URL of the public URL of a test server, or a path as it is.
fn path_of(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(url) => url.query().map_or_else(|| url.path().to_string(), |query| format!("{}?{query}", url.path())),
        Err(_) => url.to_string(),
    }
}

/// A browser of a test: it keeps the cookies of the test server, and follows each redirect by hand, one step at a time.
#[derive(Debug)]
pub struct Browser {
    cookies: Vec<(String, String)>,
    client: reqwest::Client,
}

impl Default for Browser {
    fn default() -> Browser {
        Browser::new()
    }
}

impl Browser {
    /// A browser with no cookie.
    #[must_use]
    pub fn new() -> Browser {
        let builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        let client = ferrobase_client_tls::ring_tls(builder, &ferrobase_client_tls::Roots::System, ferrobase_client_tls::Alpn::Any)
            .expect("the TLS of an HTTP client")
            .build()
            .expect("an HTTP client");
        Browser { cookies: Vec::new(), client }
    }

    /// The `Cookie` header of this browser, if it has a cookie.
    #[must_use]
    pub fn cookie_header(&self) -> Option<String> {
        (!self.cookies.is_empty())
            .then(|| self.cookies.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; "))
    }

    /// A GET of `url` on the test server (a URL of its public URL, or a path), with the cookies of this browser. Each
    /// `Set-Cookie` of the answer is kept (`Max-Age=0` deletes).
    pub async fn server(&mut self, auth: &crate::test_support::TestAuth, url: &str) -> crate::test_support::Reply {
        let mut client = auth.http();
        if let Some(cookie) = self.cookie_header() {
            client = client.with_cookie(&cookie);
        }
        let reply = client.get(&path_of(url)).await;
        for (name, value) in &reply.headers {
            if name != "set-cookie" {
                continue;
            }
            let Some((cookie, _)) = value.split_once(';').or(Some((value.as_str(), ""))) else { continue };
            let Some((key, text)) = cookie.split_once('=') else { continue };
            self.cookies.retain(|(name, _)| name != key);
            if !value.contains("Max-Age=0") {
                self.cookies.push((key.to_string(), text.to_string()));
            }
        }
        reply
    }

    /// A GET of `url` at the provider: the status and the `Location`.
    pub async fn provider(&self, url: &str) -> (u16, Option<String>) {
        let answer = self.client.get(url).send().await.expect("an answer of the provider");
        let location = answer.headers().get(reqwest::header::LOCATION).and_then(|value| value.to_str().ok()).map(ToString::to_string);
        (answer.status().as_u16(), location)
    }

    /// The flow of the URL `go` of R34, step by step: R35 (the cookie; a redirect to the provider), the provider (a
    /// redirect to R36), and R36. The fragment of the last redirect: `code` or `error`.
    ///
    /// # Panics
    ///
    /// When a step does not redirect.
    pub async fn follow(&mut self, auth: &crate::test_support::TestAuth, go: &str) -> HashMap<String, String> {
        let at_go = self.server(auth, go).await;
        assert_eq!(at_go.status, 302, "R35: {at_go:?} {}", String::from_utf8_lossy(&at_go.body));
        let to_provider = at_go.header("location").expect("R35 redirects").to_string();
        let (status, back) = self.provider(&to_provider).await;
        assert_eq!(status, 302, "the provider redirects back");
        let back = back.expect("the provider redirects back");
        let at_callback = self.server(auth, &back).await;
        assert_eq!(at_callback.status, 302, "R36: {at_callback:?}");
        fragment(at_callback.header("location").expect("R36 redirects"))
    }
}
