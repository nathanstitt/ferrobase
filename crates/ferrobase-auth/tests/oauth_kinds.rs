//! The kinds of provider (spec 20.1, 20.4; plan Task 34): GitHub as a plain OAuth2 provider with its own user-info
//! call, Apple's client secret (an ES256 JWT of 1 hour) and its scope, and the native return of a flow. The provider is
//! the test provider in the process, with its OIDC endpoints and its GitHub-like endpoints. No test waits on real time:
//! the server's clock is a `TestClock`.
use std::sync::{Arc, Mutex, OnceLock};

use data_encoding::BASE64URL_NOPAD;
use ferrobase_auth::{
    oidc::apple,
    test_provider::{Browser, TEST_OAUTH_RETURN, TestEcKey, TestProvider, fragment, pkce},
    test_support::{Reply, SettingsPatch, TestAuth},
};
use ferrobase_data::Clock as _;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde_json::{Value, json};

/// The GitHub provider id of the tests.
const GITHUB: &str = "gh";

/// The OIDC provider id of the tests.
const OIDC: &str = "test";

/// The native return template of the tests: a private-use scheme with a period (RFC 8252).
const NATIVE_RETURN: &str = "com.example.app:/oauth#code={token}";

/// The Apple fields of the tests.
const TEAM: &str = "TEAM123456";
const KEY_ID: &str = "KEY7654321";

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The log lines of this test binary, at each level.
fn log_lines() -> &'static Lines {
    static LINES: OnceLock<Lines> = OnceLock::new();
    LINES.get_or_init(|| {
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber =
            tracing_subscriber::fmt().with_writer(move || writer.clone()).with_ansi(false).with_max_level(tracing::Level::TRACE).finish();
        tracing::subscriber::set_global_default(subscriber).expect("one subscriber for the process");
        lines
    })
}

fn code(reply: &Reply) -> String {
    serde_json::from_slice::<Value>(&reply.body).unwrap_or(Value::Null)["error"]["code"].as_str().unwrap_or_default().to_string()
}

fn answer(reply: &Reply) -> (u16, String) {
    (reply.status, code(reply))
}

fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

/// The bytes of each file of the database directory.
fn database_bytes(auth: &TestAuth) -> Vec<u8> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(auth.data_dir().join("db")).expect("the database directory") {
        let path = entry.expect("an entry").path();
        if path.is_file() {
            all.extend(std::fs::read(&path).expect("the file"));
        }
    }
    assert!(!all.is_empty());
    all
}

/// A test server with `patch`, a test provider that it reaches, and no provider row.
async fn start_with(patch: SettingsPatch) -> (TestAuth, TestProvider) {
    let auth = TestAuth::start(patch).await;
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    (auth, provider)
}

/// R34 with `body` and `bearer`.
async fn oauth_start(auth: &TestAuth, bearer: Option<&str>, body: &Value) -> Reply {
    let client = match bearer {
        Some(bearer) => auth.http().with_bearer(bearer),
        None => auth.http(),
    };
    client.post("/api/auth/oauth/start", body).await
}

/// The fragment of R36 of a new flow of `provider` and `purpose` that a new browser follows.
async fn flow_fragment(auth: &TestAuth, provider: &str, purpose: &str, bearer: Option<&str>) -> std::collections::HashMap<String, String> {
    let (_, challenge) = pkce();
    let started = oauth_start(auth, bearer, &json!({"provider": provider, "purpose": purpose, "clientChallenge": challenge})).await;
    assert_eq!(started.status, 200, "R34: {started:?}");
    let go = started.json()["url"].as_str().expect("the URL").to_string();
    Browser::new().follow(auth, &go).await
}

fn link_count(auth: &TestAuth) -> i64 {
    auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM _oauth_identities", [], |row| row.get(0))).expect("the links")
}

/// Spec 20.1 `github_flow`: a GitHub identity is linked, then signs in. The subject is the numeric `id` as decimal
/// text; a changed `login` signs in the same user; an email of the user-info answer that equals another user's email
/// links nothing; the access token is in no table and no log; no ID token is asked for; a user-info answer with no
/// `id`, or with an `id` that is text, is `provider_error`.
#[tokio::test]
async fn github_flow() {
    let lines = log_lines();
    let (auth, provider) = start_with(SettingsPatch::default().set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)).await;
    auth.github_provider(GITHUB).await;
    let (alice, bob) = (auth.make_user("member").await, auth.make_user("member").await);
    let signed = auth.sign_in(&alice).await;

    provider.set_github_user(json!({"id": 583_231, "login": "alice-gh", "email": null}));
    let linked = auth.oauth_run(GITHUB, "link", Some(&signed.access_token), json!({}), json!({})).await;
    assert_eq!(linked.status, 200, "link: {linked:?}");
    assert_eq!(linked.json()["identity"]["provider"], GITHUB, "{linked:?}");
    let stored: (String, String, String) = auth
        .database()
        .auth_read(|conn| {
            conn.query_row("SELECT issuer, subject, user FROM _oauth_identities", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        })
        .expect("the link");
    assert_eq!(stored, ("https://github.com".to_string(), "583231".to_string(), alice.id.clone()), "the numeric id as text");

    // No ID token is asked for: no nonce, no openid scope.
    let queries = provider.authorize_queries();
    assert!(!queries.is_empty(), "the provider saw the authorize request");
    for query in &queries {
        assert!(!query.contains_key("nonce"), "a GitHub request has no nonce: {query:?}");
        assert!(!query.get("scope").is_some_and(|scope| scope.split(' ').any(|s| s == "openid")), "no openid scope: {query:?}");
        assert_eq!(query.get("code_challenge_method").map(String::as_str), Some("S256"), "{query:?}");
        assert_eq!(query.get("redirect_uri").map(String::as_str), Some("https://app.example.test/api/auth/oauth/callback"));
    }

    // A changed login signs in the same user.
    provider.set_github_user(json!({"id": 583_231, "login": "alice-renamed"}));
    let session = auth.oauth_run(GITHUB, "sign_in", None, json!({}), json!({})).await;
    assert_eq!(session.status, 200, "sign in: {session:?}");
    assert_eq!(session.json()["user"]["id"], alice.id.as_str(), "the same user after a change of login");

    // The email of another user links nothing.
    provider.set_github_user(json!({"id": 77, "login": "bob-gh", "email": bob.email}));
    let before = link_count(&auth);
    let refused = auth.oauth_run(GITHUB, "sign_in", None, json!({}), json!({})).await;
    assert_eq!(answer(&refused), (403, "identity_not_linked".to_string()), "{refused:?}");
    assert_eq!(link_count(&auth), before, "no link is made");

    // The access tokens are in no table and no log.
    let tokens = provider.github_tokens();
    assert_eq!(tokens.len(), 3, "one access token for each flow");
    let db = database_bytes(&auth);
    let log = lines.0.lock().expect("lock").clone();
    for token in &tokens {
        assert!(!holds(&db, token), "an access token in the database");
        assert!(!holds(&log, token), "an access token in a log line");
    }
    assert!(!holds(&db, "MARKgho_") && !holds(&log, "MARKgho_"));

    // A user-info answer with no id, or with an id that is text, is provider_error.
    for user in [json!({"login": "no-id"}), json!({"id": "583231", "login": "text-id"}), json!({"id": -4, "login": "negative"})] {
        provider.set_github_user(user.clone());
        let back = flow_fragment(&auth, GITHUB, "sign_in", None).await;
        assert_eq!(back.get("error").map(String::as_str), Some("provider_error"), "{user}: {back:?}");
        assert!(!back.contains_key("code"), "{user}: {back:?}");
    }
    // The positive control: the same flow with a right id gives a code.
    provider.set_github_user(json!({"id": 583_231, "login": "alice"}));
    let back = flow_fragment(&auth, GITHUB, "sign_in", None).await;
    assert!(back.contains_key("code"), "{back:?}");
}

/// Decodes one part of a JWT as JSON.
fn part(token: &str, index: usize) -> Value {
    let text = token.split('.').nth(index).unwrap_or_default();
    BASE64URL_NOPAD.decode(text.as_bytes()).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or(Value::Null)
}

/// Spec 20.1 `apple_client_secret`: the header has `alg: ES256` and the key id; the claims have the team id as
/// `iss`, the client id as `sub`, `aud` `https://appleid.apple.com`, and `exp - iat` of 3600 on the clock; the signature
/// verifies with the public key of the test's key pair, and not with another key. A key that is not a PEM of an EC key
/// is refused.
#[test]
fn apple_client_secret() {
    let key = TestEcKey::new();
    let now_ms = 1_700_000_123_456;
    let secret = apple::client_secret(TEAM, KEY_ID, "com.example.app.web", &key.pem(), now_ms).expect("a client secret");
    assert_eq!(secret.split('.').count(), 3, "a JWT: {}", secret.as_str());
    let header = part(&secret, 0);
    assert_eq!(header["alg"], "ES256", "{header}");
    assert_eq!(header["kid"], KEY_ID, "{header}");
    let claims = part(&secret, 1);
    assert_eq!(claims["iss"], TEAM, "{claims}");
    assert_eq!(claims["sub"], "com.example.app.web", "{claims}");
    assert_eq!(claims["aud"], "https://appleid.apple.com", "{claims}");
    assert_eq!(claims["iat"], now_ms / 1000, "iat is the clock: {claims}");
    assert_eq!(claims["exp"].as_i64().unwrap_or_default() - claims["iat"].as_i64().unwrap_or_default(), 3600, "{claims}");

    let mut validation = Validation::new(Algorithm::ES256);
    validation.validate_exp = false;
    validation.required_spec_claims.clear();
    validation.set_audience(&["https://appleid.apple.com"]);
    validation.set_issuer(&[TEAM]);
    let public = DecodingKey::from_jwk(&key.jwk()).expect("the public key");
    jsonwebtoken::decode::<Value>(&secret, &public, &validation).expect("the signature verifies with the key pair");
    let other = DecodingKey::from_jwk(&TestEcKey::new().jwk()).expect("another public key");
    assert!(jsonwebtoken::decode::<Value>(&secret, &other, &validation).is_err(), "another key does not verify it");

    // The PEM on one line, with `\n` escapes, as a `.env` file holds it, gives a secret that verifies.
    let one_line = key.pem().replace('\n', "\\n");
    let from_line = apple::client_secret(TEAM, KEY_ID, "com.example.app.web", &one_line, now_ms).expect("a secret from one line");
    jsonwebtoken::decode::<Value>(&from_line, &public, &validation).expect("the one-line key signs");

    for bad in ["not a key", "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n", ""] {
        let refused = apple::client_secret(TEAM, KEY_ID, "com.example.app.web", bad, now_ms);
        assert_eq!(refused.map(|_| ()).map_err(|error| error.code), Err("invalid_request"), "{bad:?}");
    }
}

/// The args of an Apple provider row of the test provider, with the key `key`.
fn apple_args(provider: &TestProvider, key: &TestEcKey, scopes: Option<&str>) -> Value {
    let mut args = json!({
        "id": "apple", "kind": "oidc", "name": "Apple", "issuer": provider.issuer(), "clientId": "com.example.app.web",
        "clientSecret": key.pem().as_str(), "apple": {"teamId": TEAM, "keyId": KEY_ID},
    });
    if let Some(scopes) = scopes {
        args["scopes"] = json!(scopes);
    }
    args
}

/// Spec 20.1 `apple_scope_is_openid_only`: an Apple provider has the scope `openid` only, so Apple sends the code in
/// the query. A row with another scope is refused; with none it gets `openid`; a later change cannot add a scope; a
/// secret that is not a key is refused. The request of a flow asks for `openid` only, and its token request sends a
/// client secret that the server signed with ES256 from the team's key.
#[tokio::test]
async fn apple_scope_is_openid_only() {
    let (auth, provider) = start_with(SettingsPatch::default().set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)).await;
    let key = TestEcKey::new();
    let set = |args: Value| {
        let auth = &auth;
        async move { auth.control(&json!({"v": 1, "op": "provider.set", "args": args})).await }
    };
    let refused = set(apple_args(&provider, &key, Some("openid email"))).await;
    assert_eq!(refused["error"]["code"], "invalid_request", "a scope beside openid: {refused}");
    let mut not_a_key = apple_args(&provider, &key, None);
    not_a_key["clientSecret"] = json!("a client secret that is not a key");
    let refused = set(not_a_key).await;
    assert_eq!(refused["error"]["code"], "invalid_request", "the secret of an Apple row is the team's key: {refused}");

    let stored = set(apple_args(&provider, &key, None)).await;
    assert_eq!(stored["ok"], true, "{stored}");
    assert_eq!(stored["result"]["scopes"], "openid", "{stored}");
    let mut change =
        json!({"id": "apple", "kind": "oidc", "issuer": provider.issuer(), "clientId": "com.example.app.web", "scopes": "openid name"});
    let refused = set(change.clone()).await;
    assert_eq!(refused["error"]["code"], "invalid_request", "the stored apple field keeps the rule: {refused}");
    change["scopes"] = json!("openid");
    assert_eq!(set(change).await["ok"], true, "the positive control of a change");

    let back = flow_fragment(&auth, "apple", "sign_in", None).await;
    assert!(back.contains_key("code"), "{back:?}");
    let query = provider.authorize_queries().pop().expect("an authorize request");
    assert_eq!(query.get("scope").map(String::as_str), Some("openid"), "{query:?}");
    let secret = provider.token_secrets().pop().expect("a token request");
    assert_eq!(part(&secret, 0)["alg"], "ES256", "the token request sends the signed client secret");
    let claims = part(&secret, 1);
    assert_eq!((claims["iss"].as_str(), claims["sub"].as_str()), (Some(TEAM), Some("com.example.app.web")), "{claims}");
    assert_eq!(claims["iat"], auth.clock().now_ms() / 1000, "signed on the server's clock: {claims}");
}

/// Spec 20.4 `native_flow`: a flow with `native: true` returns to `auth.urls.oauthReturnNative`; with no such
/// template R34 is `not_configured`; the code is of no use with another verifier.
#[tokio::test]
async fn native_flow() {
    let patch = SettingsPatch::default().set("auth.urls.oauthReturn", TEST_OAUTH_RETURN).set("auth.urls.oauthReturnNative", NATIVE_RETURN);
    let (auth, provider) = start_with(patch).await;
    auth.oidc_provider(&provider, OIDC).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    provider.set_person("native-subject", json!({}));
    let linked = auth.oauth_run(OIDC, "link", Some(&signed.access_token), json!({}), json!({})).await;
    assert_eq!(linked.status, 200, "{linked:?}");

    // The positive control: a native sign-in returns to the app's scheme, and the verifier ends it.
    let (verifier, challenge) = pkce();
    let started =
        oauth_start(&auth, None, &json!({"provider": OIDC, "purpose": "sign_in", "clientChallenge": challenge, "native": true})).await;
    assert_eq!(started.status, 200, "{started:?}");
    // Review 36, item 1: the client checks the return URL against the template, before it takes the verifier.
    assert_eq!(started.json()["returnTo"], "com.example.app:/oauth", "the native return URL with no fragment: {started:?}");
    let go = started.json()["url"].as_str().expect("the URL").to_string();
    let mut browser = Browser::new();
    let at_go = browser.server(&auth, &go).await;
    let (_, back) = browser.provider(at_go.header("location").expect("to the provider")).await;
    let at_callback = browser.server(&auth, &back.expect("back to R36")).await;
    let location = at_callback.header("location").expect("R36 redirects").to_string();
    assert!(location.starts_with("com.example.app:/oauth#code="), "the native return: {location}");
    let code = fragment(&location)["code"].clone();
    let session = auth.http().post("/api/auth/oauth/exchange", &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(session.status, 200, "{session:?}");
    assert_eq!(session.json()["user"]["id"], user.id.as_str());

    // Another app that takes the scheme has the code, not the verifier.
    let (_, challenge) = pkce();
    let started =
        oauth_start(&auth, None, &json!({"provider": OIDC, "purpose": "sign_in", "clientChallenge": challenge, "native": true})).await;
    let go = started.json()["url"].as_str().expect("the URL").to_string();
    let back = Browser::new().follow(&auth, &go).await;
    let (other_verifier, _) = pkce();
    let refused = auth.http().post("/api/auth/oauth/exchange", &json!({"code": back["code"], "clientVerifier": other_verifier})).await;
    assert_eq!(answer(&refused), (400, "invalid_token".to_string()), "{refused:?}");

    // No native template: R34 with native is not_configured; the web flow still starts.
    let (auth, provider) = start_with(SettingsPatch::default().set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)).await;
    auth.oidc_provider(&provider, OIDC).await;
    let (_, challenge) = pkce();
    let refused =
        oauth_start(&auth, None, &json!({"provider": OIDC, "purpose": "sign_in", "clientChallenge": challenge, "native": true})).await;
    assert_eq!(answer(&refused), (503, "not_configured".to_string()), "{refused:?}");
    let web = oauth_start(&auth, None, &json!({"provider": OIDC, "purpose": "sign_in", "clientChallenge": challenge})).await;
    assert_eq!(web.status, 200, "the positive control: {web:?}");
    assert_eq!(web.json()["returnTo"], "https://app.example.test/oauth", "the web return URL with no fragment: {web:?}");
}

/// Spec 24.3 `web_flow_needs_its_template`: a web flow is `not_configured` with no `auth.urls.oauthReturn`, also when
/// the native template is set; a native flow then starts.
#[tokio::test]
async fn web_flow_needs_its_template() {
    let (auth, provider) = start_with(SettingsPatch::default().set("auth.urls.oauthReturnNative", NATIVE_RETURN)).await;
    auth.oidc_provider(&provider, OIDC).await;
    let (_, challenge) = pkce();
    let refused = oauth_start(&auth, None, &json!({"provider": OIDC, "purpose": "sign_in", "clientChallenge": challenge})).await;
    assert_eq!(answer(&refused), (503, "not_configured".to_string()), "{refused:?}");
    let native =
        oauth_start(&auth, None, &json!({"provider": OIDC, "purpose": "sign_in", "clientChallenge": challenge, "native": true})).await;
    assert_eq!(native.status, 200, "the positive control: {native:?}");
}
