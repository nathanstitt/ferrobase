//! The provider client (spec 20; plan Task 32): the checks of an ID token, discovery and its cache, the keys of a
//! provider, the rules of each request to a provider, and the provider rows of R51 to R53. The provider is the test
//! provider of `test_support`, in the process; no test waits on real time: each wait is on a `TestClock`.
use std::{sync::Arc, time::Duration};

use data_encoding::BASE64URL_NOPAD;
use ferrobase_auth::{
    mail::MailKind,
    oidc::{
        JwkSet,
        client::ProviderHttp,
        discovery::{discover, jwks},
        id_token::{Expected, IdTokenFault, verify},
        providers::subject_per_client,
    },
    test_provider::{TestKey, TestProvider},
    test_support::{Reply, SettingsPatch, TestAuth},
};
use ferrobase_sync::{test_support::TestClock, time::Timer};
use hmac::{Hmac, Mac as _};
use serde_json::{Value, json};
use sha2::Sha256;

const MINUTE: Duration = Duration::from_secs(60);
const DISCOVERY: &str = "/.well-known/openid-configuration";
const NOW_MS: i64 = 1_700_000_000_000;
const NOW: i64 = NOW_MS / 1000;
const ISSUER: &str = "https://id.example.test";
const CLIENT: &str = "client-1";
const NONCE: &str = "the-nonce-of-the-flow";

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_default().to_string()
}

/// The claims of a right ID token.
fn claims() -> Value {
    json!({"iss": ISSUER, "aud": CLIENT, "sub": "248289761001", "exp": NOW + 300, "iat": NOW, "nonce": NONCE})
}

/// `claims` with `field` set to `value` (or removed with `Value::Null`).
fn with(field: &str, value: Value) -> Value {
    let mut claims = claims();
    if value.is_null() {
        claims.as_object_mut().expect("an object").remove(field);
    } else {
        claims[field] = value;
    }
    claims
}

fn part(value: &Value) -> String {
    BASE64URL_NOPAD.encode(value.to_string().as_bytes())
}

/// Spec 20.3 and 28 `oidc_id_token_checks`: one case for each fault, with a right token as the positive control.
#[test]
fn oidc_id_token_checks() {
    let key = TestKey::new("k1");
    let keys: JwkSet = TestKey::set(&[&key]);
    let eddsa = vec!["EdDSA".to_string()];
    let expected = Expected { issuer: ISSUER, client_id: CLIENT, nonce: NONCE, now: NOW_MS, algs: &eddsa };
    assert_eq!(verify(&key.sign(&claims()), &keys, &expected), Ok("248289761001".to_string()), "the positive control");

    let forged = TestKey::new("k1").sign(&claims());
    let none = format!("{}.{}.", part(&json!({"alg": "none", "kid": "k1"})), part(&claims()));
    let hs256 = {
        let message = format!("{}.{}", part(&json!({"alg": "HS256", "kid": "k1", "typ": "JWT"})), part(&claims()));
        let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(&key.public()).expect("a key");
        mac.update(message.as_bytes());
        format!("{message}.{}", BASE64URL_NOPAD.encode(&mac.finalize().into_bytes()))
    };
    let two = json!([CLIENT, "another-client"]);
    let mut two_wrong_azp = with("aud", two.clone());
    two_wrong_azp["azp"] = json!("another-client");
    let mut two_right_azp = with("aud", two.clone());
    two_right_azp["azp"] = json!(CLIENT);
    let cases: Vec<(&str, String, IdTokenFault)> = vec![
        ("a wrong signature", forged, IdTokenFault::Signature),
        ("alg none", none, IdTokenFault::Alg),
        ("HS256 with the public key as the secret", hs256, IdTokenFault::Alg),
        ("a wrong iss", key.sign(&with("iss", json!("https://other.example.test"))), IdTokenFault::Issuer),
        ("no iss", key.sign(&with("iss", Value::Null)), IdTokenFault::Issuer),
        ("aud without the client id", key.sign(&with("aud", json!("another-client"))), IdTokenFault::Audience),
        ("two audiences and a wrong azp", key.sign(&two_wrong_azp), IdTokenFault::Azp),
        ("two audiences and no azp", key.sign(&with("aud", two)), IdTokenFault::Azp),
        ("exp 61 s in the past", key.sign(&with("exp", json!(NOW - 61))), IdTokenFault::Expired),
        ("no exp", key.sign(&with("exp", Value::Null)), IdTokenFault::Expired),
        ("iat 11 minutes old", key.sign(&with("iat", json!(NOW - 11 * 60))), IdTokenFault::IssuedAt),
        ("iat 61 s in the future", key.sign(&with("iat", json!(NOW + 61))), IdTokenFault::IssuedAt),
        ("one audience and the azp of another client", key.sign(&with("azp", json!("another-client"))), IdTokenFault::Azp),
        ("a wrong nonce", key.sign(&with("nonce", json!("another nonce"))), IdTokenFault::Nonce),
        ("no nonce", key.sign(&with("nonce", Value::Null)), IdTokenFault::Nonce),
        ("an empty sub", key.sign(&with("sub", json!(""))), IdTokenFault::Subject),
        ("a sub of 256 characters", key.sign(&with("sub", json!("s".repeat(256)))), IdTokenFault::Subject),
        ("three parts that are not base64url", "a*b.c*d.e*f".to_string(), IdTokenFault::Malformed),
        ("two parts", format!("{}.{}", part(&json!({"alg": "EdDSA"})), part(&claims())), IdTokenFault::Malformed),
    ];
    assert!(!cases.is_empty());
    for (what, token, fault) in cases {
        assert_eq!(verify(&token, &keys, &expected), Err(fault), "{what}");
    }
    let rs256 = vec!["RS256".to_string()];
    let not_named = Expected { algs: &rs256, ..expected };
    assert_eq!(verify(&key.sign(&claims()), &keys, &not_named), Err(IdTokenFault::Alg), "an alg that the metadata does not name");
    // A key whose JWK names another algorithm than the header (review 32, item 4: M5).
    let mut labelled = key.jwk();
    labelled.common.key_algorithm = Some(jsonwebtoken::jwk::KeyAlgorithm::ES256);
    let labelled = JwkSet { keys: vec![labelled] };
    assert_eq!(verify(&key.sign(&claims()), &labelled, &expected), Err(IdTokenFault::Alg), "the JWK names another alg");
    // The edges that pass.
    for (what, claims) in [
        ("iat 59 s in the future", with("iat", json!(NOW + 59))),
        ("one audience and the azp of the client", with("azp", json!(CLIENT))),
        ("exp 59 s in the past", with("exp", json!(NOW - 59))),
        ("iat 10 minutes old", with("iat", json!(NOW - 10 * 60))),
        ("two audiences and the right azp", two_right_azp),
        ("a sub of 255 characters", with("sub", json!("s".repeat(255)))),
    ] {
        assert!(verify(&key.sign(&claims), &keys, &expected).is_ok(), "{what}");
    }
}

/// A signed ID token whose claims hold a token key of serde_json is `Malformed`: serde_json with `raw_value` on reads
/// the key `$serde_json::private::RawValue` as its marker and parses its text again as the claims.
#[test]
fn an_id_token_with_a_serde_json_token_key_is_malformed() {
    let key = TestKey::new("k1");
    let keys: JwkSet = TestKey::set(&[&key]);
    let eddsa = vec!["EdDSA".to_string()];
    let expected = Expected { issuer: ISSUER, client_id: CLIENT, nonce: NONCE, now: NOW_MS, algs: &eddsa };
    for marker in ["$serde_json::private::RawValue", "$serde_json::private::Number"] {
        let inner = json!({ marker: claims().to_string() });
        assert_eq!(verify(&key.sign(&inner), &keys, &expected), Err(IdTokenFault::Malformed), "{marker} as the claims");
        let mut nested = claims();
        nested["extra"] = json!({ marker: "{\"a\": 1}" });
        assert_eq!(verify(&key.sign(&nested), &keys, &expected), Err(IdTokenFault::Malformed), "{marker} in a claim");
    }
}

/// A clock and the client of `provider` with it.
fn client_of(provider: &TestProvider) -> (TestClock, ProviderHttp) {
    let clock = TestClock::at(NOW_MS);
    let timer: Arc<dyn Timer> = Arc::new(clock.clone());
    (clock.clone(), provider.http(timer))
}

/// Spec 20.3 `discovery_issuer_must_match`: the `issuer` of the document must equal the row's issuer exactly.
#[tokio::test]
async fn discovery_issuer_must_match() {
    let provider = TestProvider::start().await;
    let (clock, http) = client_of(&provider);
    for other in [format!("{}/", provider.issuer()), "https://other.example.test".to_string()] {
        provider.set_issuer_claim(&other);
        let refused = discover(&http, &provider.issuer(), &clock).await.expect_err("another issuer");
        assert_eq!(refused.code, "provider_error", "{other}");
    }
    provider.set_issuer_claim(&provider.issuer());
    let metadata = discover(&http, &provider.issuer(), &clock).await.expect("the positive control");
    assert_eq!(metadata.issuer, provider.issuer());
    assert_eq!(metadata.jwks_uri.as_str(), format!("{}/jwks", provider.issuer()));
    assert_eq!(metadata.id_token_algs, ["EdDSA"]);
    assert!(metadata.iss_parameter);
}

/// Spec 20.3 `discovery_cache`: one request in an hour of the clock; the next after it.
#[tokio::test]
async fn discovery_cache() {
    let provider = TestProvider::start().await;
    let (clock, http) = client_of(&provider);
    discover(&http, &provider.issuer(), &clock).await.expect("the document");
    clock.advance(59 * MINUTE);
    discover(&http, &provider.issuer(), &clock).await.expect("the document");
    assert_eq!(provider.requests(DISCOVERY), 1, "kept for an hour");
    clock.advance(MINUTE);
    discover(&http, &provider.issuer(), &clock).await.expect("the document");
    assert_eq!(provider.requests(DISCOVERY), 2, "read again after an hour");
}

/// Spec 20.3 `jwks_refetch_for_unknown_kid`: an unknown `kid` reads the keys one more time, then not again for 5
/// minutes of the clock; a new key of the provider is found by the read.
#[tokio::test]
async fn jwks_refetch_for_unknown_kid() {
    let provider = TestProvider::start().await;
    let (clock, http) = client_of(&provider);
    let metadata = discover(&http, &provider.issuer(), &clock).await.expect("the document");
    let first = jwks(&http, &metadata, Some(&provider.kid()), &clock).await.expect("the keys");
    assert!(first.find(&provider.kid()).is_some());
    assert_eq!(provider.requests("/jwks"), 1);
    let new = provider.add_key("k2");
    let found = jwks(&http, &metadata, Some(new.kid()), &clock).await.expect("the keys");
    assert!(found.find("k2").is_some(), "the read again finds the new key");
    assert_eq!(provider.requests("/jwks"), 2, "one more request for an unknown kid");
    for _ in 0..3 {
        let keys = jwks(&http, &metadata, Some("unknown"), &clock).await.expect("the keys");
        assert!(keys.find("unknown").is_none());
    }
    clock.advance(5 * MINUTE - Duration::from_millis(1));
    jwks(&http, &metadata, Some("unknown"), &clock).await.expect("the keys");
    assert_eq!(provider.requests("/jwks"), 2, "no request in the 5 minutes");
    clock.advance(Duration::from_millis(1));
    jwks(&http, &metadata, Some("unknown"), &clock).await.expect("the keys");
    assert_eq!(provider.requests("/jwks"), 3, "one request after 5 minutes");
    jwks(&http, &metadata, Some("k2"), &clock).await.expect("the keys");
    assert_eq!(provider.requests("/jwks"), 3, "a known kid makes no request");
}

/// Review 32, item 3: a read of the keys for an unknown `kid` is one at a time for each provider, and the others take
/// its result; a failed read counts as a read, so a failing provider is not asked again for each token in 5 minutes.
#[tokio::test]
async fn jwks_refetch_is_single_flight() {
    let provider = TestProvider::start().await;
    let (clock, http) = client_of(&provider);
    let metadata = discover(&http, &provider.issuer(), &clock).await.expect("the document");
    jwks(&http, &metadata, Some(&provider.kid()), &clock).await.expect("the keys");
    assert_eq!(provider.requests("/jwks"), 1);
    provider.add_key("k2");
    let (first, second) = tokio::join!(jwks(&http, &metadata, Some("k2"), &clock), jwks(&http, &metadata, Some("k2"), &clock));
    assert!(first.expect("the keys").find("k2").is_some() && second.expect("the keys").find("k2").is_some());
    assert_eq!(provider.requests("/jwks"), 2, "two unknown kids at once make one request");

    clock.advance(5 * MINUTE);
    provider.set_jwks_fails(true);
    let failed = jwks(&http, &metadata, Some("k3"), &clock).await.expect_err("the read fails");
    assert_eq!(failed.code, "provider_error");
    assert_eq!(provider.requests("/jwks"), 3);
    for _ in 0..3 {
        let kept = jwks(&http, &metadata, Some("k4"), &clock).await.expect("the kept keys");
        assert!(kept.find("k2").is_some());
    }
    assert_eq!(provider.requests("/jwks"), 3, "a failed read counts: no request in the 5 minutes");
}

/// Spec 20.3 `provider_http_rules`: a redirect is not followed; a body of more than 1 MiB is `provider_error`; an
/// `http://` URL is refused outside the test provider's origin; a provider that never answers is `provider_error` after
/// 10 s of the clock.
#[tokio::test]
async fn provider_http_rules() {
    let provider = TestProvider::start().await;
    let (clock, http) = client_of(&provider);
    let base = provider.issuer();
    let fetched = http.get_json(&format!("{base}/jwks")).await.expect("the positive control");
    assert!(fetched["keys"].is_array());
    assert_eq!(provider.requests("/jwks"), 1);
    let redirect = http.get_json(&format!("{base}/redirect")).await.expect_err("a redirect");
    assert_eq!(redirect.code, "provider_error");
    assert_eq!(provider.requests("/jwks"), 1, "the redirect was not followed");
    let big = http.get_json(&format!("{base}/big")).await.expect_err("a big body");
    assert_eq!(big.code, "provider_error");
    // Review 32, item 4 (M7): a body of chunks with no Content-Length is cut at the limit too.
    let streamed = http.get_json(&format!("{base}/big-stream")).await.expect_err("a big streamed body");
    assert_eq!(streamed.code, "provider_error");
    let just = http.get_json(&format!("{base}/one-mib")).await.expect("a body of 1 MiB is the limit, not past it");
    assert!(just.is_string());
    // Another http origin, with this client and with a client that allows no http origin.
    let plain = ProviderHttp::new(Arc::new(clock.clone()), None).expect("a client");
    for (client, url) in [(&http, "http://127.0.0.1:9/x".to_string()), (&plain, format!("{base}/jwks"))] {
        let refused = client.get_json(&url).await.expect_err("http");
        assert_eq!(refused.code, "provider_error", "{url}");
    }
    assert_eq!(provider.requests("/jwks"), 1, "an http URL makes no request");
    let refused = discover(&plain, &base, &clock).await.expect_err("an http issuer");
    assert_eq!(refused.code, "provider_error");
    // A provider that never answers.
    let waits = clock.waits();
    let hang = ferrobase_spawn::spawn({
        let url = format!("{base}/hang");
        async move { http.get_json(&url).await }
    });
    clock.sleeping(waits + 1).await;
    provider.hang_reached().await;
    clock.advance(Duration::from_secs(10) - Duration::from_millis(1));
    assert!(!hang.is_finished(), "not before 10 s");
    clock.advance(Duration::from_millis(1));
    let hung = hang.await.expect("the task").expect_err("no answer");
    assert_eq!(hung.code, "provider_error");
}

/// A test server with a superuser signed in just now (so a step route passes) and the test provider.
async fn admin(patch: SettingsPatch) -> (TestAuth, TestProvider, String) {
    let auth = TestAuth::start(patch).await;
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    let root = auth.make_superuser().await;
    let signed = auth.sign_in(&root).await;
    (auth, provider, signed.access_token)
}

async fn put(auth: &TestAuth, bearer: &str, id: &str, body: &Value) -> Reply {
    let bytes = serde_json::to_vec(body).expect("JSON");
    auth.http().with_bearer(bearer).send("PUT", &format!("/api/auth/admin/providers/{id}"), Some("application/json"), bytes).await
}

/// The bytes of each file of the database directory, as one text with no secret.
fn database_text(auth: &TestAuth) -> Vec<u8> {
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

fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

fn identities(auth: &TestAuth, provider: &str) -> i64 {
    let provider = provider.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _oauth_identities WHERE provider = ?1", [provider], |row| row.get(0)))
        .expect("the identities")
}

/// Spec 20.1 and 12.7 `provider_rows`: R52 reads the discovery document first, and stores nothing when it fails; R51,
/// R1 and the control socket never give the secret; the database file holds no secret text; an env secret wins and is
/// not stored; R53 deletes the provider's identities and its row.
#[tokio::test]
async fn provider_rows() {
    let marked = "MARKclient-secret-9f8e7d6c";
    let env_marked = "MARKenv-secret-1a2b3c4d";
    let patch = SettingsPatch::default().env("FERROBASE_AUTH_PROVIDER_ENVP_CLIENT_SECRET", env_marked);
    let (auth, provider, bearer) = admin(patch).await;
    let body = json!({"kind": "oidc", "name": "Test ID", "issuer": provider.issuer(), "clientId": CLIENT, "clientSecret": marked, "enabled": true});

    provider.set_issuer_claim("https://other.example.test");
    let refused = put(&auth, &bearer, "bad", &body).await;
    assert_eq!((refused.status, code(&refused).as_str()), (502, "provider_error"), "{refused:?}");
    assert!(!refused.json().to_string().contains("other.example"), "the answer has no detail: {refused:?}");
    assert_eq!(provider.requests(DISCOVERY), 1, "R52 read the document");
    provider.set_issuer_claim(&provider.issuer());

    let stored = put(&auth, &bearer, "test", &body).await;
    assert_eq!(stored.status, 200, "{stored:?}");
    assert_eq!(provider.requests(DISCOVERY), 2, "R52 reads the document before it stores the row");
    let view = stored.json();
    assert_eq!(view["id"], "test");
    assert_eq!(view["kind"], "oidc");
    assert_eq!(view["clientId"], CLIENT);
    assert_eq!(view["scopes"], "openid");
    assert_eq!(view["enabled"], true);
    assert!(view.get("clientSecret").is_none());

    let disabled = json!({"kind": "github", "name": "Off", "clientId": "c2", "clientSecret": "MARKoff-provider-secret", "enabled": false});
    assert_eq!(put(&auth, &bearer, "off", &disabled).await.status, 200);
    let env_only = json!({"kind": "github", "name": "Env", "clientId": "c3", "enabled": true});
    assert_eq!(put(&auth, &bearer, "envp", &env_only).await.status, 200, "the env gives the secret");
    let no_secret = put(&auth, &bearer, "nosecret", &env_only).await;
    assert_eq!((no_secret.status, code(&no_secret).as_str()), (400, "invalid_request"), "no secret from any source");

    let listed = auth.http().with_bearer(&bearer).get("/api/auth/admin/providers").await;
    assert_eq!(listed.status, 200, "{listed:?}");
    let ids: Vec<String> =
        listed.json()["providers"].as_array().expect("providers").iter().map(|p| p["id"].as_str().expect("id").into()).collect();
    assert_eq!(ids, ["envp", "off", "test"], "the failed R52 stored nothing");
    let control = auth.control(&json!({"v": 1, "op": "provider.list"})).await;
    assert_eq!(control["ok"], true, "{control}");
    assert_eq!(control["result"]["providers"].as_array().expect("providers").len(), 3);
    let config = auth.http().get("/api/auth/config").await.json();
    assert_eq!(
        config["providers"],
        json!([{"id": "envp", "kind": "github", "name": "Env"}, {"id": "test", "kind": "oidc", "name": "Test ID"}]),
        "R1 lists the enabled providers"
    );
    for text in [stored.json().to_string(), listed.json().to_string(), control.to_string(), config.to_string()] {
        assert!(!text.contains("MARK"), "a secret in an answer: {text}");
    }
    let db = database_text(&auth);
    assert!(!holds(&db, marked) && !holds(&db, env_marked), "a secret in the database file");

    assert_eq!(auth.auth().provider_secret("test").expect("the secret").as_str(), marked);
    assert_eq!(auth.auth().provider_secret("envp").expect("the secret").as_str(), env_marked, "the env secret");
    let with_body = json!({"kind": "github", "name": "Env", "clientId": "c3", "clientSecret": "MARKbody", "enabled": true});
    assert_eq!(put(&auth, &bearer, "envp", &with_body).await.status, 200);
    assert_eq!(auth.auth().provider_secret("envp").expect("the secret").as_str(), env_marked, "the env secret wins");
    let stored_env: Option<Vec<u8>> = auth
        .database()
        .auth_read(|conn| conn.query_row("SELECT client_secret FROM _oauth_providers WHERE id = 'envp'", [], |row| row.get(0)))
        .expect("the row");
    assert!(stored_env.is_some(), "a body secret is stored, sealed");
    let off: Option<Vec<u8>> = auth
        .database()
        .auth_read(|conn| conn.query_row("SELECT client_secret FROM _oauth_providers WHERE id = 'off'", [], |row| row.get(0)))
        .expect("the row");
    // The marker is long, so random sealed bytes cannot hold it by chance (a 2-byte secret did, about 1 run in 1000).
    assert!(off.is_some_and(|sealed| !holds(&sealed, "MARKoff-provider-secret")), "sealed");

    // R53: the provider's identities go with it; another provider's stay. Each user has a password, so the provider
    // is no user's only sign-in method.
    let (u1, u2) = (auth.make_user("member").await, auth.make_user("member").await);
    link(&auth, &[("i", "s1", "test", &u1.id), ("i", "s2", "test", &u2.id), ("j", "s3", "off", &u1.id)]);
    assert_eq!(identities(&auth, "test"), 2);
    let delete = || {
        let client = auth.http().with_bearer(&bearer);
        async move { client.send("DELETE", "/api/auth/admin/providers/test", Some("application/json"), Vec::new()).await }
    };
    let removed = delete().await;
    assert_eq!(removed.status, 204, "{removed:?}");
    assert_eq!(identities(&auth, "test"), 0, "the identities of the provider are deleted");
    assert_eq!(identities(&auth, "off"), 1, "another provider's identities stay");
    let again = delete().await;
    assert_eq!((again.status, code(&again).as_str()), (404, "not_found"));
    let missing = auth.auth().provider_secret("test").expect_err("no row");
    assert_eq!(missing.code, "not_found");

    let events = auth.events();
    let changed: Vec<_> = events.iter().filter(|event| event.event == "provider.changed").collect();
    assert_eq!(changed.len(), 4, "{changed:?}");
    assert!(changed.iter().any(|event| event.detail["provider"] == "test"));
    assert!(events.iter().any(|event| event.event == "provider.removed" && event.detail["provider"] == "test"));
    assert!(!format!("{events:?}").contains("MARK"), "a secret in an event");

    // A member is refused.
    let member = auth.make_user("member").await;
    let member = auth.sign_in(&member).await;
    let refused = auth.http().with_bearer(&member.access_token).get("/api/auth/admin/providers").await;
    assert_eq!((refused.status, code(&refused).as_str()), (403, "forbidden"));
}

/// Writes the identities `(issuer, subject, provider, user)`.
fn link(auth: &TestAuth, rows: &[(&str, &str, &str, &str)]) {
    let rows: Vec<[String; 4]> = rows
        .iter()
        .map(|(issuer, subject, provider, user)| [(*issuer).into(), (*subject).into(), (*provider).into(), (*user).into()])
        .collect();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            for row in &rows {
                tx.execute(
                    "INSERT INTO _oauth_identities (issuer, subject, provider, user, created_at) VALUES (?1, ?2, ?3, ?4, 1)",
                    rusqlite::params_from_iter(row.iter()),
                )?;
            }
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the identities");
}

/// The ruling after Task 32: R53 and `provider.remove` refuse to remove a provider that is the only sign-in method of
/// a user (no password and no identity of another provider), with `last_sign_in_method` and the count of such users,
/// unless the request says `force`. With `force` the users keep their accounts, and the mail password reset gives each
/// a password. The positive controls: a user with a password, or with an identity of another provider, does not count.
#[tokio::test]
async fn provider_remove_needs_force_for_an_only_method() {
    let (auth, _provider, bearer) = admin(SettingsPatch::default()).await;
    for id in ["gh", "gh2"] {
        let body = json!({"kind": "github", "name": id, "clientId": "c", "clientSecret": "s", "enabled": true});
        assert_eq!(put(&auth, &bearer, id, &body).await.status, 200);
    }
    let no_password = || ferrobase_auth::test_support::NewTestUser { password: None, ..Default::default() };
    let with_password = auth.make_user("member").await;
    let only = auth.make_user_with(no_password()).await;
    let two = auth.make_user_with(no_password()).await;
    let only_too = auth.make_user_with(no_password()).await;
    let gh = "https://github.com";
    link(
        &auth,
        &[
            (gh, "1", "gh", &with_password.id),
            (gh, "2", "gh", &only.id),
            (gh, "3", "gh", &two.id),
            // A working link names the issuer of its provider (review 34, item 1).
            (gh, "33", "gh2", &two.id),
            (gh, "4", "gh", &only_too.id),
        ],
    );
    let delete = |query: &'static str| {
        let client = auth.http().with_bearer(&bearer);
        async move { client.send("DELETE", &format!("/api/auth/admin/providers/gh{query}"), Some("application/json"), Vec::new()).await }
    };
    for query in ["", "?force=false"] {
        let refused = delete(query).await;
        assert_eq!(refused.status, 409, "{query}: {refused:?}");
        assert_eq!(code(&refused), "last_sign_in_method", "{query}");
        let message = refused.json()["error"]["message"].as_str().unwrap_or_default().to_string();
        assert!(message.contains(" 2 "), "the message names the count: {message}");
        assert_eq!(identities(&auth, "gh"), 4, "{query}: nothing is deleted");
    }
    let bad = delete("?force=yes").await;
    assert_eq!((bad.status, code(&bad).as_str()), (400, "invalid_request"), "{bad:?}");
    let control = auth.control(&json!({"v": 1, "op": "provider.remove", "args": {"id": "gh"}})).await;
    assert_eq!(control["error"]["code"], "last_sign_in_method", "{control}");

    let only_token = session_of(&auth, &only.id).await;
    assert_eq!(auth.http().with_bearer(&only_token).get("/api/auth/me").await.status, 200, "the positive control");
    let forced = delete("?force=true").await;
    assert_eq!(forced.status, 204, "{forced:?}");
    // Review 33, item 4: the forced remove ends the sessions of the users that it marks.
    assert_eq!(auth.http().with_bearer(&only_token).get("/api/auth/me").await.status, 401, "the session ended");
    assert_eq!(identities(&auth, "gh"), 0);
    let removed = auth.events().into_iter().find(|event| event.event == "provider.removed").expect("the event");
    assert_eq!((removed.detail["forced"].clone(), removed.detail["onlyMethod"].clone()), (json!(true), json!(2)), "{removed:?}");

    // The users keep their accounts, and each can get a password by the mail reset.
    let users = auth.http().with_bearer(&bearer).get("/api/auth/admin/users").await.json();
    let state =
        |id: &str| users["users"].as_array().expect("users").iter().find(|user| user["id"] == id).expect("the user")["state"].clone();
    assert_eq!(state(&only.id), "active", "{users}");
    let asked = auth.http().post("/api/auth/password/reset/request", &json!({"email": only.email})).await;
    assert_eq!(asked.status, 202, "{asked:?}");
    let mails = auth.mails().await;
    let mail = mails.iter().find(|mail| mail.to == only.email && mail.kind == MailKind::Reset).expect("a reset mail");
    let start = mail.text.find("fb_reset_").expect("a token");
    let token: String = mail.text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    let password = "a new long password after the removal";
    let confirmed = auth.http().post("/api/auth/password/reset/confirm", &json!({"token": token, "password": password})).await;
    assert_eq!(confirmed.status, 204, "{confirmed:?}");
    let signed = auth.http().post("/api/auth/sign-in", &json!({"name": only.email, "password": password})).await;
    assert_eq!(signed.status, 200, "{signed:?}");

    // `two` now has gh2 only: the control socket refuses, then takes `force`.
    let control = auth.control(&json!({"v": 1, "op": "provider.remove", "args": {"id": "gh2"}})).await;
    assert_eq!(control["error"]["code"], "last_sign_in_method", "{control}");
    let control = auth.control(&json!({"v": 1, "op": "provider.remove", "args": {"id": "gh2", "force": true}})).await;
    assert_eq!(control["ok"], true, "{control}");
}

/// A session of `user` from the control socket (no password needed): its access token.
async fn session_of(auth: &TestAuth, user: &str) -> String {
    let token = auth.control(&json!({"v": 1, "op": "session.token", "args": {"user": user}})).await;
    token["result"]["accessToken"].as_str().unwrap_or_else(|| panic!("a session: {token}")).to_string()
}

/// `_credentials.lost_method_at` of `user`.
fn lost_method_at(auth: &TestAuth, user: &str) -> Option<i64> {
    let user = user.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT lost_method_at FROM _credentials WHERE user = ?1", [user], |row| row.get(0)))
        .expect("the credentials row")
}

/// The open mail tokens of `user`.
fn mail_tokens(auth: &TestAuth, user: &str) -> i64 {
    let user = user.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _auth_tokens WHERE user = ?1", [user], |row| row.get(0)))
        .expect("the mail tokens")
}

/// Review 33, items 1, 2 and 4 (P9, P12, P13). A provider change that ends the only sign-in method of a user (a
/// disable, or a new issuer) takes the guard of R53: `last_sign_in_method` unless `force`. Only an identity of an
/// ENABLED provider is another method. A forced change, and a forced R53, is a change of trust for each user that it
/// marks with `lost_method_at`: the user's sessions end and the open mail tokens go. The positive controls: a
/// disable that ends no user's only method, and a change that keeps the method, need no `force`; a user with a
/// password keeps the session.
#[tokio::test]
async fn provider_change_that_ends_an_only_method_needs_force() {
    let (auth, provider, bearer) = admin(SettingsPatch::default()).await;
    for id in ["gh", "gh2", "gh3"] {
        let body = json!({"kind": "github", "name": id, "clientId": "c", "clientSecret": "s", "enabled": true});
        assert_eq!(put(&auth, &bearer, id, &body).await.status, 200);
    }
    let no_password = || ferrobase_auth::test_support::NewTestUser { password: None, ..Default::default() };
    let with_password = auth.make_user("member").await;
    let only = auth.make_user_with(no_password()).await;
    let two = auth.make_user_with(no_password()).await;
    let gh = "https://github.com";
    link(&auth, &[(gh, "1", "gh", &with_password.id), (gh, "2", "gh", &only.id), (gh, "3", "gh", &two.id), (gh, "33", "gh3", &two.id)]);
    let set = |id: &str, enabled: bool, query: &str| {
        let body = json!({"kind": "github", "name": id, "clientId": "c", "enabled": enabled});
        let (auth, bearer, path) = (&auth, &bearer, format!("{id}{query}"));
        async move { put(auth, bearer, &path, &body).await }
    };

    // gh3 is not the only method of `two` (gh is enabled): its disable needs no force.
    assert_eq!(set("gh3", false, "").await.status, 200, "the positive control of a disable");
    // Item 2: the identity of the disabled gh3 is no method, so R53 of gh now counts `two`.
    let refused =
        auth.http().with_bearer(&bearer).send("DELETE", "/api/auth/admin/providers/gh", Some("application/json"), Vec::new()).await;
    assert_eq!((refused.status, code(&refused).as_str()), (409, "last_sign_in_method"), "{refused:?}");
    assert!(refused.json()["error"]["message"].as_str().unwrap_or_default().contains(" 2 "), "{refused:?}");

    // Item 1: the disable of gh, by R52 and by the control socket, and a new issuer, are refused.
    let refused = set("gh", false, "").await;
    assert_eq!((refused.status, code(&refused).as_str()), (409, "last_sign_in_method"), "a disable: {refused:?}");
    let control = auth
        .control(&json!({"v": 1, "op": "provider.set", "args": {"id": "gh", "kind": "github", "clientId": "c", "enabled": false}}))
        .await;
    assert_eq!(control["error"]["code"], "last_sign_in_method", "{control}");
    let reissued = json!({"id": "gh", "kind": "oidc", "issuer": provider.issuer(), "clientId": "c"});
    let control = auth.control(&json!({"v": 1, "op": "provider.set", "args": reissued})).await;
    assert_eq!(control["error"]["code"], "last_sign_in_method", "a new issuer: {control}");
    let listed = auth.http().with_bearer(&bearer).get("/api/auth/admin/providers").await.json();
    let gh_row = listed["providers"].as_array().expect("providers").iter().find(|row| row["id"] == "gh").expect("gh").clone();
    assert_eq!((gh_row["enabled"].clone(), gh_row["issuer"].clone()), (json!(true), json!(gh)), "nothing changed: {gh_row}");
    assert_eq!(set("gh", true, "").await.status, 200, "the positive control: a change that keeps the method");

    // Item 4: a forced disable is a change of trust for each user that it marks.
    let (only_token, two_token, kept_token) =
        (session_of(&auth, &only.id).await, session_of(&auth, &two.id).await, session_of(&auth, &with_password.id).await);
    let asked = auth.http().post("/api/auth/password/reset/request", &json!({"email": only.email})).await;
    assert_eq!(asked.status, 202, "{asked:?}");
    auth.mails().await;
    assert_eq!(mail_tokens(&auth, &only.id), 1, "an open reset token");
    for (number, user) in [&only, &two, &with_password].into_iter().enumerate() {
        let device = ferrobase_auth::push_devices::NewPushDevice {
            platform: "android".into(),
            token: format!("tok-lost-{number}"),
            bundle: "org.example.app".into(),
            environment: "production".into(),
        };
        auth.auth().push_device_register(&user.id, device, None).expect("a device");
    }
    assert_eq!(set("gh", false, "?force=true").await.status, 200, "a forced disable");
    let devices = |id: &str| auth.auth().push_devices(id).expect("the devices").len();
    assert_eq!((devices(&only.id), devices(&two.id), devices(&with_password.id)), (0, 0, 1), "the devices of a marked user go");
    let now = ferrobase_data::Clock::now_ms(auth.clock());
    assert_eq!((lost_method_at(&auth, &only.id), lost_method_at(&auth, &two.id)), (Some(now), Some(now)));
    assert_eq!(lost_method_at(&auth, &with_password.id), None, "a user with a password keeps a method");
    for (token, who) in [(&only_token, "only"), (&two_token, "two")] {
        let me = auth.http().with_bearer(token).get("/api/auth/me").await;
        assert_eq!(me.status, 401, "{who}: the session ended: {me:?}");
    }
    assert_eq!(auth.http().with_bearer(&kept_token).get("/api/auth/me").await.status, 200, "the user with a password");
    assert_eq!(mail_tokens(&auth, &only.id), 0, "the open mail tokens went");
    let changed = auth.events().into_iter().rev().find(|event| event.event == "provider.changed").expect("the event");
    assert_eq!((changed.detail["forced"].clone(), changed.detail["onlyMethod"].clone()), (json!(true), json!(2)), "{changed:?}");
}

/// The links of `provider`.
fn links_of(auth: &TestAuth, provider: &str) -> i64 {
    let provider = provider.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _oauth_identities WHERE provider = ?1", [provider], |row| row.get(0)))
        .expect("the links")
}

/// Review 34, item 1 (probes P14a and P14b). A link counts as a sign-in method only when its issuer is the issuer of
/// its provider and the provider is enabled. A change of the issuer or the kind of a provider deletes its links that
/// the change makes stale, in the same write, under the same force guard. So a stale link never keeps R53 or R38
/// from the guard: the last working link of a user stays.
#[tokio::test]
async fn a_stale_link_is_no_sign_in_method() {
    let (auth, provider, bearer) = admin(SettingsPatch::default()).await;
    for id in ["gh", "gh2", "gh3"] {
        let body = json!({"kind": "github", "name": id, "clientId": "c", "clientSecret": "s", "enabled": true});
        assert_eq!(put(&auth, &bearer, id, &body).await.status, 200);
    }
    let no_password = || ferrobase_auth::test_support::NewTestUser { password: None, ..Default::default() };
    let user = auth.make_user_with(no_password()).await;
    let other = auth.make_user_with(no_password()).await;
    let gh = "https://github.com";
    // `other` has a working link of gh3 and a link of gh2 that names an old issuer of gh2 (it is stale already).
    link(
        &auth,
        &[
            (gh, "1", "gh", &user.id),
            (gh, "2", "gh2", &user.id),
            (gh, "3", "gh3", &other.id),
            ("https://old.example.test", "4", "gh2", &other.id),
        ],
    );

    // A new kind and issuer of gh: the link of gh of `user` is stale. `user` keeps gh2, so no force is needed.
    let reissued = json!({"id": "gh", "kind": "oidc", "issuer": provider.issuer(), "clientId": "c"});
    let set = auth.control(&json!({"v": 1, "op": "provider.set", "args": reissued})).await;
    assert_eq!(set["ok"], true, "{set}");
    assert_eq!(links_of(&auth, "gh"), 0, "the change deleted the stale link");

    // R38: the link of gh2 is the last working link of `user`.
    let token = session_of(&auth, &user.id).await;
    let me = auth.http().with_bearer(&token).get("/api/auth/me").await.json();
    let identity = me["identities"].as_array().expect("identities").iter().find(|row| row["provider"] == "gh2").expect("gh2")["id"]
        .as_str()
        .expect("an id")
        .to_string();
    let caller = ferrobase_auth::service::Caller {
        user: ferrobase_data::UserId::from(user.id.clone()),
        session: me["session"]["id"].as_str().expect("a session").to_string(),
        kind: ferrobase_sync::auth::SessionKind::User,
        scopes: None,
    };
    let unlinked = auth.auth().identity_unlink(&caller, &identity).expect_err("the last working link");
    assert_eq!(unlinked.code, "last_sign_in_method", "P14b");

    // R53 of gh2 without force: it is the only working method of `user`.
    let remove = |id: &'static str, query: &'static str| {
        let (auth, bearer) = (&auth, &bearer);
        async move {
            let path = format!("/api/auth/admin/providers/{id}{query}");
            auth.http().with_bearer(bearer).send("DELETE", &path, Some("application/json"), Vec::new()).await
        }
    };
    let refused = remove("gh2", "").await;
    assert_eq!(refused.status, 409, "P14a: {refused:?}");
    assert_eq!(code(&refused), "last_sign_in_method", "P14a");
    // R53 of gh3: the stale link of gh2 of `other` is no method, so gh3 is its only one.
    let refused = remove("gh3", "").await;
    assert_eq!(refused.status, 409, "a stale link counted: {refused:?}");
    assert_eq!(code(&refused), "last_sign_in_method");
    // The positive control: with force both go.
    assert_eq!(remove("gh2", "?force=true").await.status, 204);
    assert_eq!(remove("gh3", "?force=true").await.status, 204);
}

/// The ruling after Task 36 (spec 20.2): Microsoft's `sub` is per application and Apple's is per team, so a new
/// client id of such a provider is a new issuer for its links: the force guard applies, and its links go in the same
/// write. A new client id of another provider keeps the links and needs no force. The test provider stands in for
/// Apple (a row with the Apple fields); Microsoft's issuer is checked by the function that the change calls.
#[tokio::test]
async fn a_new_client_id_of_microsoft_or_apple_is_a_new_issuer() {
    let (auth, provider, _bearer) = admin(SettingsPatch::default()).await;
    let key = ferrobase_auth::test_provider::TestEcKey::new();
    let set = |args: Value| {
        let auth = &auth;
        async move { auth.control(&json!({"v": 1, "op": "provider.set", "args": args})).await }
    };
    let apple = json!({
        "id": "apple", "kind": "oidc", "issuer": provider.issuer(), "clientId": "com.example.app.web",
        "clientSecret": key.pem().as_str(), "apple": {"teamId": "TEAM123456", "keyId": "KEY7654321"},
    });
    assert_eq!(set(apple).await["ok"], true);
    assert_eq!(set(json!({"id": "gh", "kind": "github", "clientId": "c", "clientSecret": "s"})).await["ok"], true);
    let no_password = || ferrobase_auth::test_support::NewTestUser { password: None, ..Default::default() };
    let (only, two) = (auth.make_user_with(no_password()).await, auth.make_user_with(no_password()).await);
    let issuer = provider.issuer();
    link(&auth, &[(&issuer, "1", "apple", &only.id), (&issuer, "2", "apple", &two.id), ("https://github.com", "3", "gh", &two.id)]);

    let new_client = json!({"id": "apple", "kind": "oidc", "issuer": provider.issuer(), "clientId": "com.example.other"});
    let refused = set(new_client.clone()).await;
    assert_eq!(refused["error"]["code"], "last_sign_in_method", "the guard of a new issuer: {refused}");
    assert_eq!(links_of(&auth, "apple"), 2, "a refused change keeps the links");
    let mut forced = new_client;
    forced["force"] = json!(true);
    let changed = set(forced).await;
    assert_eq!(changed["ok"], true, "{changed}");
    assert_eq!(links_of(&auth, "apple"), 0, "the change deleted the links of the old client");
    let now = ferrobase_data::Clock::now_ms(auth.clock());
    assert_eq!((lost_method_at(&auth, &only.id), lost_method_at(&auth, &two.id)), (Some(now), None));
    let event = auth.events().into_iter().rev().find(|event| event.event == "provider.changed").expect("the event");
    assert_eq!((event.detail["staleLinks"].clone(), event.detail["onlyMethod"].clone()), (json!(2), json!(1)), "{event:?}");

    // GitHub gives one subject for each person: a new client id keeps the link, with no force for the only method.
    let github = set(json!({"id": "gh", "kind": "github", "clientId": "c2"})).await;
    assert_eq!(github["ok"], true, "{github}");
    assert_eq!(links_of(&auth, "gh"), 1, "the link of a github provider stays");

    let microsoft = "https://login.microsoftonline.com/9188040d-6c67-4c5b-b112-36a304b66dad/v2.0";
    assert!(subject_per_client(microsoft, false), "Microsoft: the subject is per application");
    assert!(subject_per_client("https://appleid.apple.com", false), "Apple's issuer: the subject is per team");
    assert!(subject_per_client("https://id.example.test", true), "a row with the Apple fields");
    for issuer in ["https://accounts.google.com", "https://github.com", "https://login.microsoftonline.com.example.test/x/v2.0"] {
        assert!(!subject_per_client(issuer, false), "one subject for each person: {issuer}");
    }
}

/// The count of the open flows of `provider`.
fn flows(auth: &TestAuth, provider: &str) -> i64 {
    let provider = provider.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _oauth_flows WHERE provider = ?1", [provider], |row| row.get(0)))
        .expect("the flows")
}

/// Writes one open flow of `provider`.
fn open_flow(auth: &TestAuth, provider: &str, n: u8) {
    let provider = provider.to_string();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute(
                "INSERT INTO _oauth_flows (state_hash, provider, purpose, nonce, verifier, client_challenge, native, expires_at) \
                 VALUES (?1, ?2, 'sign_in', 'n', x'00', 'c', 0, 9999999999999)",
                rusqlite::params![vec![n; 32], provider],
            )?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("a flow");
}

/// Review 32, items 1 and 2 (P7, P8, M13): `provider.set` keeps the stored `enabled`, `scopes` and `apple` when the
/// args leave them out, so a new secret does not turn a provider on again; a change of a provider and its remove each
/// delete its open flows, and the flows of another provider stay.
#[tokio::test]
async fn provider_set_keeps_fields_and_ends_flows() {
    let (auth, _provider, _bearer) = admin(SettingsPatch::default()).await;
    let set = |args: Value| {
        let auth = &auth;
        async move { auth.control(&json!({"v": 1, "op": "provider.set", "args": args})).await }
    };
    let off =
        set(json!({"id": "gh", "kind": "github", "clientId": "c", "clientSecret": "s", "enabled": false, "scopes": "read:user"})).await;
    assert_eq!(off["ok"], true, "{off}");
    assert_eq!(set(json!({"id": "other", "kind": "github", "clientId": "c", "clientSecret": "s"})).await["ok"], true);
    open_flow(&auth, "gh", 1);
    open_flow(&auth, "other", 2);
    let again = set(json!({"id": "gh", "kind": "github", "clientId": "c", "clientSecret": "s2"})).await;
    assert_eq!((again["result"]["enabled"].clone(), again["result"]["scopes"].clone()), (json!(false), json!("read:user")), "{again}");
    let config = auth.http().get("/api/auth/config").await.json();
    assert_eq!(config["providers"], json!([{"id": "other", "kind": "github", "name": "other"}]), "still off: {config}");
    assert_eq!((flows(&auth, "gh"), flows(&auth, "other")), (0, 1), "a change ends the provider's open flows");
    let on = set(json!({"id": "gh", "kind": "github", "clientId": "c", "enabled": true})).await;
    assert_eq!(on["result"]["enabled"], true, "{on}");
    open_flow(&auth, "gh", 3);
    let removed = auth.control(&json!({"v": 1, "op": "provider.remove", "args": {"id": "gh"}})).await;
    assert_eq!(removed["ok"], true, "{removed}");
    assert_eq!((flows(&auth, "gh"), flows(&auth, "other")), (0, 1), "a remove ends the provider's open flows");
}

/// Review 32, item 4 (M14): the provider ops check the actor again inside the write. An actor value that says
/// superuser for a user who is not one is `forbidden`. The positive control: the same with a superuser.
#[tokio::test]
async fn provider_ops_check_the_superuser_in_the_write() {
    let (auth, _provider, _bearer) = admin(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    let signed = auth.sign_in(&member).await;
    let claimed = ferrobase_auth::Actor::User {
        id: member.id.clone().into(),
        session: signed.session.clone(),
        superuser: true,
        role: "member".to_string(),
        api_token: false,
    };
    let args = |id: &str| {
        serde_json::from_value::<ferrobase_auth::oidc::providers::ProviderArgs>(
            json!({"id": id, "kind": "github", "clientId": "c", "clientSecret": "s"}),
        )
        .expect("the args")
    };
    let refused = auth.auth().provider_set(&claimed, args("gh")).await.expect_err("not a superuser");
    assert_eq!(refused.code, "forbidden");
    assert_eq!(
        auth.control(&json!({"v": 1, "op": "provider.set", "args": {"id": "gh", "kind": "github", "clientId": "c", "clientSecret": "s"}}))
            .await["ok"],
        true
    );
    let refused = auth.auth().provider_remove(&claimed, "gh", false).expect_err("not a superuser");
    assert_eq!(refused.code, "forbidden");
    assert_eq!(auth.auth().providers().expect("the rows").len(), 1, "the row stays");
}

/// Review 32, item 5: an `oidc` issuer that the client may not reach (plain HTTP) is `invalid_request` before any
/// request. The positive control: the test provider's own origin.
#[tokio::test]
async fn an_http_issuer_is_invalid_request() {
    let (auth, provider, bearer) = admin(SettingsPatch::default()).await;
    let body = |issuer: &str| json!({"kind": "oidc", "name": "x", "issuer": issuer, "clientId": "c", "clientSecret": "s", "enabled": true});
    let refused = put(&auth, &bearer, "plain", &body("http://id.example.test")).await;
    assert_eq!((refused.status, code(&refused).as_str()), (400, "invalid_request"), "{refused:?}");
    assert_eq!(put(&auth, &bearer, "plain", &body(&provider.issuer())).await.status, 200);
}

/// Spec 20.1 `microsoft_common_is_refused`: an issuer of Microsoft's `common` (and `organizations`, `consumers`)
/// endpoints names no tenant, and is refused before any request; a document whose issuer has the placeholder is refused
/// by the exact check. The positive control: an issuer with a tenant id passes the first check.
#[tokio::test]
async fn microsoft_common_is_refused() {
    let (auth, provider, bearer) = admin(SettingsPatch::default()).await;
    for tenant in ["common", "organizations", "consumers"] {
        let body = json!({"kind": "oidc", "name": "MS", "issuer": format!("https://login.microsoftonline.com/{tenant}/v2.0"), "clientId": "c", "clientSecret": "s", "enabled": true});
        let refused = put(&auth, &bearer, "ms", &body).await;
        assert_eq!((refused.status, code(&refused).as_str()), (400, "invalid_request"), "{tenant}: {refused:?}");
    }
    provider.set_issuer_claim(&format!("{}/{{tenantid}}/v2.0", provider.issuer()));
    let body = json!({"kind": "oidc", "name": "MS", "issuer": provider.issuer(), "clientId": "c", "clientSecret": "s", "enabled": true});
    let refused = put(&auth, &bearer, "ms", &body).await;
    assert_eq!((refused.status, code(&refused).as_str()), (502, "provider_error"), "the placeholder issuer: {refused:?}");
    provider.set_issuer_claim(&provider.issuer());
    assert_eq!(put(&auth, &bearer, "ms", &body).await.status, 200, "the positive control");
}

/// Plan mail-1b, Task 4, fix round 3, item 2: a forced provider remove marks each user who lost the only method with
/// `lost_method_at`, also a user with no `_credentials` row (a `users` row that server code wrote): the user stays
/// accepted, so the last owner of the org is still guarded. The twin: an owner with a `_credentials` row. The
/// `last_owner` refusal is checked first, so a fault of the mark or of the trigger makes that assertion fail on its own
/// (final wave of mail-1b, item R26(b)).
#[tokio::test]
async fn a_forced_remove_keeps_an_owner_without_credentials_accepted() {
    let tinycld = SettingsPatch::default().set("auth.roles", "owner,admin,member").set("auth.firstRole", "owner");
    for with_row in [false, true] {
        let (auth, _provider, bearer) = admin(tinycld.clone()).await;
        let body = json!({"kind": "github", "name": "gh", "clientId": "c", "clientSecret": "s", "enabled": true});
        assert_eq!(put(&auth, &bearer, "gh", &body).await.status, 200);
        let owner = auth
            .make_user_with(ferrobase_auth::test_support::NewTestUser { role: "owner".into(), password: None, ..Default::default() })
            .await;
        link(&auth, &[("https://github.com", "1", "gh", &owner.id)]);
        if !with_row {
            let id = owner.id.clone();
            auth.database()
                .system_write(Vec::new(), move |tx| {
                    tx.execute("DELETE FROM _credentials WHERE user = ?1", [id])?;
                    Ok::<(), ferrobase_data::WriteError>(())
                })
                .expect("the row goes");
        }
        let forced = auth.control(&json!({"v": 1, "op": "provider.remove", "args": {"id": "gh", "force": true}})).await;
        assert_eq!(forced["ok"], true, "{forced}");
        let refused = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": owner.id}})).await;
        assert_eq!(refused["error"]["code"], "last_owner", "with a row {with_row}: the owner is still accepted: {refused}");
        let marked = credentials_of(&auth, &owner.id).map(|row| row.2);
        assert!(marked.flatten().is_some(), "with a row {with_row}: the owner is marked");
    }
}

/// The `email`, `username` and `lost_method_at` of the `_credentials` row of `user`, or `None` with no row.
fn credentials_of(auth: &TestAuth, user: &str) -> Option<(Option<String>, Option<String>, Option<i64>)> {
    use rusqlite::OptionalExtension as _;
    let id = user.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row("SELECT email, username, lost_method_at FROM _credentials WHERE user = ?1", [id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()
        })
        .expect("the read")
}

/// The counts of the `_credentials` and `_oauth_identities` rows of `user`.
fn credential_rows(auth: &TestAuth, user: &str) -> (i64, i64) {
    let id = user.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row(
                "SELECT (SELECT count(*) FROM _credentials WHERE user = ?1), (SELECT count(*) FROM _oauth_identities WHERE user = ?1)",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
        .expect("the read")
}

/// Spec 6a, Q2: a deleted user (a row with no address and no sign-in name) never gains a credential. The user's only
/// method was a link of `gh`. After the delete: R12 and R34 `link` with the user's old access token are refused,
/// `user.set_password` of the control socket is `not_found`, and the forced remove of `gh` (`providers.rs`, which makes
/// a `_credentials` row for each user whose only method it was) does not count the user; none of them leaves a
/// `_credentials` or `_oauth_identities` row of the user, and the row stays deleted. The twin: a live user whose only
/// method was `gh` gets the row of the forced remove, with its mark.
#[tokio::test]
async fn a_deleted_user_never_gains_a_credential() {
    let (auth, _provider, bearer) = admin(SettingsPatch::default()).await;
    let body = json!({"kind": "github", "name": "gh", "clientId": "c", "clientSecret": "s", "enabled": true});
    assert_eq!(put(&auth, &bearer, "gh", &body).await.status, 200);
    let no_password = || ferrobase_auth::test_support::NewTestUser { password: None, ..Default::default() };
    let (gone, live) = (auth.make_user_with(no_password()).await, auth.make_user_with(no_password()).await);
    link(&auth, &[("https://github.com", "1", "gh", &gone.id), ("https://github.com", "2", "gh", &live.id)]);
    let token = auth.control(&json!({"v": 1, "op": "session.token", "args": {"user": gone.id}})).await;
    let access = token["result"]["accessToken"].as_str().unwrap_or_else(|| panic!("a token: {token}")).to_string();
    let deleted = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": gone.id}})).await;
    assert_eq!(deleted["ok"], true, "{deleted}");
    assert_eq!(credential_rows(&auth, &gone.id), (0, 0), "the delete took the rows");
    let old = auth.http().with_bearer(&access);
    let change = old.post("/api/auth/password/change", &json!({"password": "a new long password of the user"})).await;
    assert_eq!((change.status, code(&change).as_str()), (401, "session_ended"), "R12: {change:?}");
    let (_, challenge) = ferrobase_auth::test_provider::pkce();
    let start = old.post("/api/auth/oauth/start", &json!({"provider": "gh", "purpose": "link", "clientChallenge": challenge})).await;
    assert_eq!((start.status, code(&start).as_str()), (401, "session_ended"), "R34 link: {start:?}");
    let set = auth
        .control(&json!({"v": 1, "op": "user.set_password", "args": {"user": gone.id, "password": "another long password of the user"}}))
        .await;
    assert_eq!(set["error"]["code"], "not_found", "user.set_password: {set}");
    assert_eq!(credential_rows(&auth, &gone.id), (0, 0), "after R12, R34 and user.set_password");
    let forced = auth.control(&json!({"v": 1, "op": "provider.remove", "args": {"id": "gh", "force": true}})).await;
    assert_eq!(forced["ok"], true, "{forced}");
    assert_eq!(credential_rows(&auth, &gone.id), (0, 0), "after the forced remove");
    let id = gone.id.clone();
    let state: (bool, Option<String>, Option<String>) = auth
        .database()
        .auth_read(move |conn| {
            conn.query_row("SELECT deleted, email, username FROM users WHERE id = ?1", [id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
        })
        .expect("the row stays");
    assert_eq!(state, (true, None, None));
    assert!(credentials_of(&auth, &live.id).and_then(|row| row.2).is_some(), "the twin: the live user is marked");
}

/// Final wave of mail-1b, item R26(a): a forced remove makes the `_credentials` row of a user who has none. When the
/// row of another user holds the user's email or username (data written outside the runtime), that
/// field is not copied: the remove does not fail on the unique index, and the user is marked. The twin: with no such
/// row, both fields are copied.
#[tokio::test]
async fn a_forced_remove_leaves_out_a_name_that_another_row_holds() {
    for taken in ["none", "email", "username"] {
        let (auth, _provider, bearer) = admin(SettingsPatch::default()).await;
        let body = json!({"kind": "github", "name": "gh", "clientId": "c", "clientSecret": "s", "enabled": true});
        assert_eq!(put(&auth, &bearer, "gh", &body).await.status, 200);
        let user = auth
            .make_user_with(ferrobase_auth::test_support::NewTestUser {
                username: Some("linked".into()),
                password: None,
                ..Default::default()
            })
            .await;
        let other = auth.make_user("member").await;
        link(&auth, &[("https://github.com", "1", "gh", &user.id)]);
        let (id, other_id, email) = (user.id.clone(), other.id.clone(), user.email.clone());
        auth.database()
            .system_write(Vec::new(), move |tx| {
                tx.execute("DELETE FROM _credentials WHERE user = ?1", [&id])?;
                match taken {
                    "email" => tx.execute("UPDATE _credentials SET email = ?1 WHERE user = ?2", [&email, &other_id])?,
                    "username" => tx.execute("UPDATE _credentials SET username = 'linked' WHERE user = ?1", [&other_id])?,
                    _ => 0,
                };
                Ok::<(), ferrobase_data::WriteError>(())
            })
            .expect("the rows change");
        let forced = auth.control(&json!({"v": 1, "op": "provider.remove", "args": {"id": "gh", "force": true}})).await;
        assert_eq!(forced["ok"], true, "{taken} taken: {forced}");
        let (email, username, marked) = credentials_of(&auth, &user.id).unwrap_or_default();
        assert!(marked.is_some(), "{taken} taken: the user is marked");
        let expected_email = (taken != "email").then(|| user.email.clone());
        let expected_username = (taken != "username").then(|| "linked".to_string());
        assert_eq!((email, username), (expected_email, expected_username), "{taken} taken: the copied fields");
    }
}
