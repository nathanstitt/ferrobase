//! R55 `GET /api/auth/tokens/current` and R56 `DELETE /api/auth/tokens/current` (remote-cli plan, Task 4, rulings
//! 15-17): an API token describes and revokes itself, with any scope; a session is refused. No test waits on real
//! time: a socket test waits on a close.
use std::collections::BTreeSet;

use ferrobase_auth::test_support::{Reply, SettingsPatch, TestAuth};
use serde_json::Value;

use crate::api_tokens::{answer, assert_ended, held, list, token_of};

/// The path of R55 and R56.
const CURRENT: &str = "/api/auth/tokens/current";

/// R55 with the bearer `bearer`.
async fn describe(auth: &TestAuth, bearer: &str) -> Reply {
    auth.http().with_bearer(bearer).get(CURRENT).await
}

/// A `DELETE` of `path` with the bearer `bearer`.
async fn delete(auth: &TestAuth, bearer: &str, path: &str) -> Reply {
    auth.http().with_bearer(bearer).send("DELETE", path, Some("application/json"), Vec::new()).await
}

/// The keys of the object `value`.
fn keys(value: &Value) -> BTreeSet<String> {
    value.as_object().unwrap_or_else(|| panic!("not an object: {value}")).keys().cloned().collect()
}

/// The names of `names` as a set.
fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(ToString::to_string).collect()
}

/// C1: a token with only `write` gets 200 with its id, name, kind, scopes, start and end, and its user's id and email.
/// The body holds no part of the token text and names no other token of the user.
#[tokio::test]
async fn a_token_describes_itself() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (signed, made) = token_of(&auth, &user, &["write"]).await;
    let (_, other) = token_of(&auth, &user, &["read"]).await;
    let reply = describe(&auth, &made.token).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    assert_eq!(keys(&body), set(&["user", "token"]), "{body}");
    assert_eq!(keys(&body["user"]), set(&["id", "email"]), "{body}");
    assert_eq!(keys(&body["token"]), set(&["id", "name", "kind", "scopes", "createdAt", "expiresAt"]), "{body}");
    assert_eq!(body["user"]["id"], user.id.as_str(), "{body}");
    assert_eq!(body["user"]["email"], user.email.as_str(), "{body}");
    let token = &body["token"];
    assert_eq!(token["id"], made.id.as_str(), "{body}");
    assert_eq!(token["name"], "a script", "{body}");
    assert_eq!(token["kind"], "personal", "{body}");
    assert_eq!(token["scopes"], serde_json::json!(["write"]), "{body}");
    assert_eq!(token["expiresAt"].as_i64(), made.expires_at, "{body}");
    let listed = list(&auth, &signed.access_token).await;
    let row = listed.iter().find(|row| row["id"] == made.id.as_str()).unwrap_or_else(|| panic!("not listed: {listed:?}"));
    assert_eq!(token["createdAt"], row["createdAt"], "{body}");
    let text = String::from_utf8_lossy(&reply.body);
    // The public id is in the body; no 8 characters of either secret are.
    for token in [&made.token, &other.token] {
        let secret = secret_of(token);
        for start in 0..=secret.len() - 8 {
            assert!(!text.contains(&secret[start..start + 8]), "the body holds a part of a secret at {start}");
        }
    }
    assert!(!text.contains(other.id.as_str()), "the body names another token");
}

/// The secret of the token text `token`: its last 43 characters (base64url can hold `_`).
fn secret_of(token: &str) -> &str {
    &token[token.len() - 43..]
}

/// C2: a token with only `read`, only `write`, or only `admin` (of a superuser) gets 200 with its own scopes.
#[tokio::test]
async fn each_scope_passes() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    for scope in ["read", "write", "admin"] {
        let (_, made) = token_of(&auth, &root, &[scope]).await;
        let reply = describe(&auth, &made.token).await;
        assert_eq!(reply.status, 200, "{scope}: {reply:?}");
        assert_eq!(reply.json()["token"]["scopes"], serde_json::json!([scope]), "{scope}: {reply:?}");
    }
}

/// C3: a `read` token gets 204 from R56; its next use is `invalid_token`; its socket closes with 4003; the event
/// `api_token.revoked` names it. A second token of the user still works.
#[tokio::test]
async fn a_token_revokes_itself() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (_, made) = token_of(&auth, &user, &["read"]).await;
    let (_, other) = token_of(&auth, &user, &["read"]).await;
    let mut client = held(&auth, &made.token).await;
    assert_eq!(describe(&auth, &made.token).await.status, 200, "the positive control");
    let reply = delete(&auth, &made.token, CURRENT).await;
    assert_eq!(reply.status, 204, "{reply:?}");
    assert_ended(&auth, &mut client, &made.token, "invalid_token").await;
    assert_eq!(answer(&describe(&auth, &made.token).await), (401, "invalid_token".to_string()));
    assert_eq!(answer(&delete(&auth, &made.token, CURRENT).await), (401, "invalid_token".to_string()));
    let kept = describe(&auth, &other.token).await;
    assert_eq!(kept.status, 200, "the second token still works: {kept:?}");
    let revoked: Vec<_> = auth.events().into_iter().filter(|event| event.event == "api_token.revoked").collect();
    let names: BTreeSet<_> = revoked.iter().filter_map(|event| event.api_token.clone()).collect();
    assert_eq!(names, set(&[made.id.as_str()]), "{revoked:?}");
    assert_eq!(revoked[0].detail["tokenId"], made.id.as_str(), "{revoked:?}");
    assert_eq!(revoked[0].user.as_deref(), Some(user.id.as_str()), "{revoked:?}");
}

/// C4: a session bearer gets 403 `not_allowed` on R55 and R56, and the tokens of its user stay live.
#[tokio::test]
async fn a_session_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (signed, made) = token_of(&auth, &user, &["read"]).await;
    let got = describe(&auth, &signed.access_token).await;
    assert_eq!(answer(&got), (403, "not_allowed".to_string()), "{got:?}");
    let ended = delete(&auth, &signed.access_token, CURRENT).await;
    assert_eq!(answer(&ended), (403, "not_allowed".to_string()), "{ended:?}");
    let ids: BTreeSet<String> =
        list(&auth, &signed.access_token).await.iter().filter_map(|row| row["id"].as_str().map(str::to_string)).collect();
    assert_eq!(ids, set(&[made.id.as_str()]), "the token stays live");
    assert_eq!(describe(&auth, &made.token).await.status, 200, "the token still works");
    assert!(auth.events().iter().all(|event| event.event != "api_token.revoked"), "no revoke");
}

/// C5 (fact B5): `DELETE /tokens/current` goes to R56, not to R31 with the id `current`. With a session, R56 answers
/// `not_allowed` where R31 answers `invalid_request` for a path that is not a token id; with a token, R56 answers 204
/// where R31 answers `not_allowed`.
#[tokio::test]
async fn the_path_is_not_a_token_id() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (signed, made) = token_of(&auth, &user, &["read"]).await;
    let other = delete(&auth, &signed.access_token, "/api/auth/tokens/curren").await;
    assert_eq!(answer(&other), (400, "invalid_request".to_string()), "R31 with a path that is not a token id: {other:?}");
    let current = delete(&auth, &signed.access_token, CURRENT).await;
    assert_eq!(answer(&current), (403, "not_allowed".to_string()), "R56 with a session: {current:?}");
    let by_token = delete(&auth, &made.token, "/api/auth/tokens/curren").await;
    assert_eq!(answer(&by_token), (403, "not_allowed".to_string()), "R31 with a token: {by_token:?}");
    let revoked = delete(&auth, &made.token, CURRENT).await;
    assert_eq!(revoked.status, 204, "R56 with a token: {revoked:?}");
}
