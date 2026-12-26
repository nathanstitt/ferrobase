//! API tokens and scopes (spec 22, 9.2, 12.5, 28 "API tokens and scopes"; plan Task 28): R29 to R32, the scopes on
//! the routes and on the socket, the revoke, the expiry, the prefix of the app, and what is stored. No test waits on
//! real time: the server's clock is a `TestClock`, and a socket test waits on a frame or a close.
use std::{path::Path, time::Duration};

use ferrobase_auth::{
    http::{ApiTokenUse, ROUTES, RouteAuth},
    test_support::{HttpClient, Reply, SettingsPatch, Signed, TestAuth, TestUser},
};
use ferrobase_data::{Clock as _, CollectionName, Op, Row, Value as DataValue, WriteError};
use ferrobase_sync::test_support::Client;
use serde_json::{Value, json};

/// One day, in milliseconds.
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// One minute.
const MINUTE: Duration = Duration::from_secs(60);

/// The status and the error code of `reply` (an empty code for an answer with none).
pub(crate) fn answer(reply: &Reply) -> (u16, String) {
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    (reply.status, body["error"]["code"].as_str().unwrap_or_default().to_string())
}

/// R30 with the access token `access`.
async fn create(auth: &TestAuth, access: &str, body: &Value) -> Reply {
    auth.http().with_bearer(access).post("/api/auth/tokens", body).await
}

/// A token that R30 made: its text and its id.
pub(crate) struct Made {
    pub(crate) token: String,
    pub(crate) id: String,
    pub(crate) expires_at: Option<i64>,
}

/// The token of an R30 answer.
fn made(reply: &Reply) -> Made {
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    Made {
        token: body["token"].as_str().unwrap_or_else(|| panic!("no token: {body}")).to_string(),
        id: body["id"].as_str().unwrap_or_else(|| panic!("no id: {body}")).to_string(),
        expires_at: body["expiresAt"].as_i64(),
    }
}

/// A new session of `user` and a token with `scopes` that it makes (30 days).
pub(crate) async fn token_of(auth: &TestAuth, user: &TestUser, scopes: &[&str]) -> (Signed, Made) {
    let signed = auth.sign_in(user).await;
    let reply = create(auth, &signed.access_token, &json!({"name": "a script", "scopes": scopes, "expiresInDays": 30})).await;
    let made = made(&reply);
    (signed, made)
}

/// R6 with the bearer `token`.
async fn me(auth: &TestAuth, token: &str) -> Reply {
    auth.http().with_bearer(token).get("/api/auth/me").await
}

/// R29 of the session `access`: the list.
pub(crate) async fn list(auth: &TestAuth, access: &str) -> Vec<Value> {
    let reply = auth.http().with_bearer(access).get("/api/auth/tokens").await;
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()["tokens"].as_array().unwrap_or_else(|| panic!("no tokens: {reply:?}")).clone()
}

/// A write that makes a commit: a new `name` of `user`. Returns its number.
async fn marker(auth: &TestAuth, user: &str) -> u64 {
    let users = CollectionName::parse("users").expect("users");
    let set: Row = [("name".to_string(), DataValue::Text(format!("marker {}", auth.clock().now_ms())))].into_iter().collect();
    let op = Op::Update { collection: users, id: user.to_string().into(), set };
    let database = auth.database().clone();
    let (seq, ()) = ferrobase_spawn::spawn_blocking(move || database.system_write(vec![op], |_| Ok::<(), WriteError>(())))
        .await
        .expect("the write ends")
        .expect("the marker");
    seq
}

/// Reads the socket until the `commit` frame of `seq` or later.
async fn gets_commit(client: &mut Client, seq: u64) {
    loop {
        let message = client.next().await;
        if message["t"] == "commit" && message["seq"].as_u64().is_some_and(|got| got >= seq) {
            return;
        }
    }
}

/// A socket of the API token `token`, subscribed to `users`.
pub(crate) async fn held(auth: &TestAuth, token: &str) -> Client {
    let (mut client, ready) = auth.socket(token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    let snapshot = client.next().await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    client
}

/// Each file below `dir`, with its bytes.
fn files(dir: &Path, found: &mut Vec<(String, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).expect("a directory") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            files(&path, found);
        } else if path.is_file() {
            found.push((path.display().to_string(), std::fs::read(&path).expect("a file")));
        }
    }
}

/// Spec 22 and 28 `api_token_prefix`: with `auth.apiTokenPrefix` `tc_pat`, a new token is `tc_pat_<12>_<43>` and works;
/// the same text with the prefix `fb_pat` is refused. The default prefix is `fb_pat`.
#[tokio::test]
async fn api_token_prefix() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.apiTokenPrefix", "tc_pat")).await;
    let user = auth.make_user("member").await;
    let (_, made) = token_of(&auth, &user, &["read"]).await;
    assert!(made.token.starts_with("tc_pat_"), "{}", made.token.len());
    assert_eq!(made.token.len(), "tc_pat".len() + 1 + 12 + 1 + 43);
    assert_eq!(&made.token["tc_pat_".len().."tc_pat_".len() + 12], made.id);
    assert_eq!(me(&auth, &made.token).await.status, 200, "the positive control");
    let other = made.token.replacen("tc_pat_", "fb_pat_", 1);
    assert_eq!(answer(&me(&auth, &other).await), (401, "invalid_token".to_string()));

    let default = TestAuth::start(SettingsPatch::default()).await;
    let user = default.make_user("member").await;
    let (_, made) = token_of(&default, &user, &["read"]).await;
    assert!(made.token.starts_with("fb_pat_"), "the default prefix");
}

/// Spec 22 and 28 `api_token_storage`: no file of the data directory holds the token text or its secret; the row
/// holds the SHA-256 of the text; the list never has the secret.
#[tokio::test]
async fn api_token_storage() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (signed, made) = token_of(&auth, &user, &["read", "write"]).await;
    // The secret is base64url, which can hold `_`: it is read by position (spec 22).
    let secret = made.token[made.token.len() - 43..].to_string();
    assert_eq!(&made.token[..made.token.len() - 44], format!("fb_pat_{}", made.id));
    let mut found = Vec::new();
    files(auth.data_dir(), &mut found);
    assert!(!found.is_empty(), "the data directory has files");
    for (path, bytes) in &found {
        for text in [made.token.as_str(), secret.as_str()] {
            assert!(!bytes.windows(text.len()).any(|window| window == text.as_bytes()), "{path} holds the token");
        }
    }
    let id = made.id.clone();
    let hash: Vec<u8> = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT hash FROM _api_tokens WHERE id = ?1", [id], |row| row.get(0)))
        .expect("the row");
    let expected = ferrobase_auth::random::sha256(&made.token);
    assert_eq!(hash, expected.to_vec(), "the SHA-256 of the full text");
    let listed = list(&auth, &signed.access_token).await;
    assert_eq!(listed.len(), 1);
    let text = serde_json::to_string(&listed).expect("json");
    assert!(!text.contains(&secret), "{text}");
    assert!(listed[0].get("token").is_none(), "{text}");
    assert_eq!(listed[0]["id"], made.id.as_str());
    assert_eq!(listed[0]["scopes"], json!(["read", "write"]));
}

/// Spec 22 and 28 `api_token_form`: a text one character short, a text with another prefix, and the right id with a
/// wrong secret are `invalid_token`, on HTTP and in a `hello` (4002). The positive control: the right text passes both.
#[tokio::test]
async fn api_token_form() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (_, made) = token_of(&auth, &user, &["read"]).await;
    let short = made.token[..made.token.len() - 1].to_string();
    let prefix = made.token.replacen("fb_pat_", "xx_pat_", 1);
    let last = made.token.chars().last().expect("a character");
    let wrong = format!("{}{}", &made.token[..made.token.len() - 1], if last == 'A' { 'B' } else { 'A' });
    for (what, text) in [("one character short", &short), ("another prefix", &prefix), ("a wrong secret", &wrong)] {
        assert_eq!(answer(&me(&auth, text).await), (401, "invalid_token".to_string()), "{what}");
        let (mut client, ready) = auth.socket(text).await;
        assert_eq!((ready["t"].as_str(), ready["code"].as_str()), (Some("error"), Some("invalid_token")), "{what}: {ready}");
        assert_eq!(client.close_code().await, Some(4002), "{what}");
    }
    assert_eq!(me(&auth, &made.token).await.status, 200);
    let (_, ready) = auth.socket(&made.token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
}

/// The answer of the socket to a `sub` (`s2`) and a `write` (`w1`) on `client`: the code of the refusal, or "" for none.
async fn socket_codes(client: &mut Client, user: &str) -> (String, String) {
    client.send(json!({"t": "sub", "id": "s2", "collection": "users", "where": null})).await;
    let sub = client.next().await;
    let sub_code = if sub["t"] == "error" { sub["code"].as_str().unwrap_or_default().to_string() } else { String::new() };
    assert!(sub["t"] == "snapshot" || sub["id"] == "s2", "the answer of s2: {sub}");
    let op = json!({"op": "update", "collection": "users", "id": user, "set": {"name": "Renamed by a script"}});
    client.send(json!({"t": "write", "id": "w1", "key": "0123456789abcdef", "ops": [op]})).await;
    let write = loop {
        let message = client.next().await;
        if message["t"] == "writeResult" {
            break message;
        }
    };
    let write_code = write["error"]["code"].as_str().unwrap_or_default().to_string();
    (sub_code, write_code)
}

/// Spec 22 and 28 `scope_read_only`: a `read` token subscribes and cannot write (`insufficient_scope`, the socket stays
/// open); a `write` token cannot subscribe and its write is not refused for its scope; neither calls an admin route.
#[tokio::test]
async fn scope_read_only() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let (_, read) = token_of(&auth, &root, &["read"]).await;
    let (mut client, _) = auth.socket(&read.token).await;
    let (sub, write) = socket_codes(&mut client, &root.id).await;
    assert_eq!((sub.as_str(), write.as_str()), ("", "insufficient_scope"), "a read token");
    let seq = marker(&auth, &root.id).await;
    gets_commit(&mut client, seq).await;
    let (_, writer) = token_of(&auth, &root, &["write"]).await;
    let (mut client, _) = auth.socket(&writer.token).await;
    let (sub, write) = socket_codes(&mut client, &root.id).await;
    assert_eq!(sub, "insufficient_scope", "a write token cannot subscribe");
    assert_ne!(write, "insufficient_scope", "a write token writes");
    for token in [&read.token, &writer.token] {
        let reply = auth.http().with_bearer(token).get("/api/auth/admin/users").await;
        assert_eq!(answer(&reply), (403, "insufficient_scope".to_string()), "{reply:?}");
    }
    assert_eq!(me(&auth, &read.token).await.status, 200, "R6 with read");
    assert_eq!(answer(&me(&auth, &writer.token).await), (403, "insufficient_scope".to_string()), "R6 needs read");
}

/// Spec 22 and 28 `scope_admin`: a user who is not a superuser cannot make an `admin` token (`invalid_scope`); a
/// superuser's `read` and `admin` token calls R39 (its answer carries data, so it needs `read` too); after the user loses
/// `superuser`, the token is `forbidden` there.
#[tokio::test]
async fn scope_admin() {
    let auth =
        TestAuth::start(SettingsPatch::default().set("auth.roles", "owner,admin,member").set("auth.managerRoles", "owner,admin")).await;
    let manager = auth.make_user("admin").await;
    let signed = auth.sign_in(&manager).await;
    let refused = create(&auth, &signed.access_token, &json!({"name": "admin", "scopes": ["admin"], "expiresInDays": 30})).await;
    assert_eq!(answer(&refused), (422, "invalid_scope".to_string()), "{refused:?}");
    let root = auth.make_superuser().await;
    let other_root = auth.make_superuser().await;
    let (_, admin) = token_of(&auth, &root, &["read", "admin"]).await;
    let users = auth.http().with_bearer(&admin.token).get("/api/auth/admin/users").await;
    assert_eq!(users.status, 200, "the positive control: {users:?}");
    let by = auth.sign_in(&other_root).await;
    let demote = auth
        .http()
        .with_bearer(&by.access_token)
        .send(
            "PATCH",
            &format!("/api/auth/admin/users/{}", root.id),
            Some("application/json"),
            serde_json::to_vec(&json!({"superuser": false})).expect("json"),
        )
        .await;
    assert_eq!(demote.status, 200, "{demote:?}");
    auth.user_changes_settled().await;
    let refused = auth.http().with_bearer(&admin.token).get("/api/auth/admin/users").await;
    assert_eq!(answer(&refused), (403, "forbidden".to_string()), "{refused:?}");
}

/// Fix H, the coordinator ruling on R7: an admin answer that carries data needs `read` and `admin`. An `admin`-only token
/// of a superuser gets 403 `insufficient_scope` on each admin route that answers data (the users, the user row after a
/// change, the events, the settings, the providers, and the invite token of R40 and R41, a credential). It still does an
/// admin write that answers no data (R47, 204). The twin: a token with `read` and `admin` reads the users and makes a
/// user.
#[tokio::test]
async fn an_admin_only_token_reads_no_admin_data() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let (_, admin) = token_of(&auth, &root, &["admin"]).await;
    let client = auth.http().with_bearer(&admin.token);
    for path in ["/admin/users", "/admin/events", "/admin/settings", "/admin/providers"] {
        let reply = client.get(&format!("/api/auth{path}")).await;
        assert_eq!(answer(&reply), (403, "insufficient_scope".to_string()), "{path}: {reply:?}");
    }
    let patch = client
        .send(
            "PATCH",
            &format!("/api/auth/admin/users/{}", target.id),
            Some("application/json"),
            serde_json::to_vec(&json!({"name": "renamed"})).expect("json"),
        )
        .await;
    assert_eq!(answer(&patch), (403, "insufficient_scope".to_string()), "R43 answers the user row: {patch:?}");
    // R40 and R41 answer an invite token: a credential that becomes a session with every scope.
    let invite = json!({"id": ferrobase_data::test_id("invited"), "email": "invited@example.test", "role": "member", "sendMail": false});
    let created = client.post("/api/auth/admin/users", &invite).await;
    assert_eq!(answer(&created), (403, "insufficient_scope".to_string()), "R40 answers an invite token: {created:?}");
    let again = client.post(&format!("/api/auth/admin/users/{}/invite", target.id), &json!({})).await;
    assert_eq!(answer(&again), (403, "insufficient_scope".to_string()), "R41 answers an invite token: {again:?}");
    let signed_out = client.post(&format!("/api/auth/admin/users/{}/sign-out", target.id), &json!({})).await;
    assert_eq!(signed_out.status, 204, "R47 answers no data: {signed_out:?}");

    let (_, both) = token_of(&auth, &root, &["read", "admin"]).await;
    let users = auth.http().with_bearer(&both.token).get("/api/auth/admin/users").await;
    assert_eq!(users.status, 200, "the twin: {users:?}");
    let created = auth.http().with_bearer(&both.token).post("/api/auth/admin/users", &invite).await;
    assert_eq!(created.status, 200, "the twin of R40: {created:?}");
    let invited = created.json()["user"]["id"].as_str().expect("the id of the invited user").to_string();
    let again = auth.http().with_bearer(&both.token).post(&format!("/api/auth/admin/users/{invited}/invite"), &json!({})).await;
    assert_eq!(again.status, 200, "the twin of R41: {again:?}");
}

/// The request of the route `info` with the bearer `client`, on the target `target` (a user id) or the session
/// `session` where the path has an id.
async fn call_route(client: &HttpClient, method: &str, path: &str, target: &str, session: &str) -> Reply {
    let path = if path.starts_with("/sessions/") { path.replace("{id}", session) } else { path.replace("{id}", target) };
    let body = if method == "GET" || method == "DELETE" { Vec::new() } else { b"{}".to_vec() };
    client.send(method, &format!("/api/auth{path}"), Some("application/json"), body).await
}

/// Spec 22 and 28 `api_token_limits`: the test reads `ROUTES`. With a token of each set of scopes (of a superuser), each
/// route that reads a bearer is refused (`not_allowed`, or `insufficient_scope` when the token lacks a scope that the
/// route takes), except where the token has each scope of its `api_token` column. R6 and R39 pass with the right
/// scopes, and R55 with each scope; R30 (a token cannot make a token), each `step` route, R9 and R12 are refused.
#[tokio::test]
async fn api_token_limits() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let target_session = auth.sign_in(&target).await.session;
    let routes: Vec<_> = ROUTES
        .iter()
        .filter(|route| {
            matches!(route.auth, RouteAuth::Bearer | RouteAuth::Step | RouteAuth::Manager | RouteAuth::EventReader | RouteAuth::Superuser)
                || ["R4", "R25", "R26"].contains(&route.id)
        })
        .collect();
    assert!(routes.len() > 20, "the routes that read a bearer: {}", routes.len());
    for id in ["R6", "R9", "R12", "R29", "R30", "R31", "R32", "R39", "R55", "R56"] {
        assert!(routes.iter().any(|route| route.id == id), "{id}");
    }
    // R56 revokes the token of the request, so a call of it would end the token of this loop; `token_current`
    // (C3) covers it.
    let routes: Vec<_> = routes.into_iter().filter(|route| route.id != "R56").collect();
    for scopes in [vec!["read"], vec!["write"], vec!["admin"], vec!["read", "admin"], vec!["read", "write", "admin"]] {
        let (_, made) = token_of(&auth, &root, &scopes).await;
        let client = auth.http().with_bearer(&made.token);
        for route in &routes {
            let reply = call_route(&client, route.method.as_str(), route.path, &target.id, &target_session).await;
            let (status, code) = answer(&reply);
            let what = format!("{} {} with {scopes:?}", route.id, route.path);
            // `Some(&[])`: each scope passes.
            let needed: Option<&[&str]> = match route.api_token {
                ApiTokenUse::No => None,
                ApiTokenUse::Read => Some(&["read"]),
                ApiTokenUse::Admin => Some(&["admin"]),
                ApiTokenUse::ReadAdmin => Some(&["read", "admin"]),
                ApiTokenUse::AnyScope => Some(&[]),
            };
            match needed {
                None => assert_eq!((status, code.as_str()), (403, "not_allowed"), "{what}: {reply:?}"),
                Some(needed) if !needed.iter().all(|scope| scopes.contains(scope)) => {
                    assert_eq!((status, code.as_str()), (403, "insufficient_scope"), "{what}: {reply:?}");
                }
                Some(_) => {
                    assert!(!["not_allowed", "insufficient_scope", "invalid_token"].contains(&code.as_str()), "{what}: {reply:?}");
                    assert!(status < 500, "{what}: {reply:?}");
                    if ["R6", "R39", "R55"].contains(&route.id) {
                        assert_eq!(status, 200, "{what}: {reply:?}");
                    }
                }
            }
        }
    }
    // The positive control: the same routes with the session's access token are not refused for the kind.
    let signed = auth.sign_in(&root).await;
    let reply = call_route(&auth.http().with_bearer(&signed.access_token), "GET", "/sessions", &target.id, &target_session).await;
    assert_eq!(reply.status, 200, "{reply:?}");
}

/// The close of `client` with 4003, and `token` refused on HTTP after it.
pub(crate) async fn assert_ended(auth: &TestAuth, client: &mut Client, token: &str, code: &str) {
    auth.user_changes_settled().await;
    assert_eq!(client.close_before_pong().await, Some(4003), "the socket closes");
    let reply = me(auth, token).await;
    assert_ne!(reply.status, 200, "{reply:?}");
    assert_eq!(answer(&reply).1, code, "{reply:?}");
}

/// Spec 22, 29a and 28 `api_token_revoke`: after R31, R32, R5 with `apiTokens: true`, and a disable, the next HTTP call
/// with the token fails and its open socket closes with 4003. The positive control: before each, the token works, and
/// R5 without `apiTokens` keeps the token.
#[tokio::test]
async fn api_token_revoke() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (signed, made) = token_of(&auth, &user, &["read"]).await;
    let mut client = held(&auth, &made.token).await;
    let reply = auth
        .http()
        .with_bearer(&signed.access_token)
        .send("DELETE", &format!("/api/auth/tokens/{}", made.id), Some("application/json"), Vec::new())
        .await;
    assert_eq!(reply.status, 204, "R31: {reply:?}");
    assert_ended(&auth, &mut client, &made.token, "invalid_token").await;
    let again = auth
        .http()
        .with_bearer(&signed.access_token)
        .send("DELETE", &format!("/api/auth/tokens/{}", made.id), Some("application/json"), Vec::new())
        .await;
    assert_eq!(answer(&again), (404, "not_found".to_string()), "a revoked token is not found");

    let (signed, made) = token_of(&auth, &user, &["read"]).await;
    let mut client = held(&auth, &made.token).await;
    assert_eq!(me(&auth, &made.token).await.status, 200);
    let reply = auth.http().with_bearer(&signed.access_token).post("/api/auth/tokens/revoke-all", &json!({})).await;
    assert_eq!(reply.status, 204, "R32: {reply:?}");
    assert_ended(&auth, &mut client, &made.token, "invalid_token").await;

    let (signed, made) = token_of(&auth, &user, &["read"]).await;
    let mut client = held(&auth, &made.token).await;
    let kept = auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out-all", &json!({})).await;
    assert_eq!(kept.status, 204);
    assert_eq!(me(&auth, &made.token).await.status, 200, "R5 with no apiTokens keeps the token");
    let signed = auth.sign_in(&user).await;
    let reply = auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out-all", &json!({"apiTokens": true})).await;
    assert_eq!(reply.status, 204, "R5: {reply:?}");
    assert_ended(&auth, &mut client, &made.token, "invalid_token").await;

    let root = auth.make_superuser().await;
    let root = auth.sign_in(&root).await;
    let (_, made) = token_of(&auth, &user, &["read"]).await;
    let mut client = held(&auth, &made.token).await;
    let disable = auth
        .http()
        .with_bearer(&root.access_token)
        .send(
            "PATCH",
            &format!("/api/auth/admin/users/{}", user.id),
            Some("application/json"),
            serde_json::to_vec(&json!({"disabled": true})).expect("json"),
        )
        .await;
    assert_eq!(disable.status, 200, "{disable:?}");
    // Review 28, item 2: a disable revokes the token, so it is `invalid_token`, also while the user is disabled.
    assert_ended(&auth, &mut client, &made.token, "invalid_token").await;
}

/// Spec 22, 29a and plan Task 28 `revoke_api_token_at_expiry`: the socket of a token closes with 4003 when the server's
/// clock reaches the token's expiry (the timer of Task 15), and the token is then `invalid_token`.
#[tokio::test]
async fn revoke_api_token_at_expiry() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let made = made(&create(&auth, &signed.access_token, &json!({"name": "a day", "scopes": ["read"], "expiresInDays": 1})).await);
    let expires_at = made.expires_at.expect("an expiry");
    assert_eq!(expires_at, auth.clock().now_ms() + DAY_MS);
    let before = auth.clock().waits();
    let mut client = held(&auth, &made.token).await;
    auth.clock().sleeping(before + 1).await;
    auth.clock().set(expires_at - 1);
    let seq = marker(&auth, &user.id).await;
    gets_commit(&mut client, seq).await;
    client.expect_nothing_before_pong().await;
    auth.clock().set(expires_at);
    assert_eq!(client.close_before_pong().await, Some(4003));
    assert_eq!(answer(&me(&auth, &made.token).await), (401, "invalid_token".to_string()));
}

/// Spec 22 (Q11) and 28 `api_tokens_survive_password_change`: R12 ends the other sessions, and the token and its socket
/// stay.
#[tokio::test]
async fn api_tokens_survive_password_change() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (signed, made) = token_of(&auth, &user, &["read"]).await;
    let mut client = held(&auth, &made.token).await;
    let changed = auth
        .http()
        .with_bearer(&signed.access_token)
        .post("/api/auth/password/change", &json!({"password": "a new long password of the user"}))
        .await;
    assert_eq!(changed.status, 204, "{changed:?}");
    auth.user_changes_settled().await;
    assert_eq!(me(&auth, &made.token).await.status, 200);
    let seq = marker(&auth, &user.id).await;
    gets_commit(&mut client, seq).await;
}

/// Spec 22 and 28 `too_many_tokens`: a user has at most 50 live tokens; the 51st is `too_many_tokens`. The positive
/// control: after a revoke, a new token is made.
#[tokio::test]
async fn too_many_tokens() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let body = json!({"name": "many", "scopes": ["read"], "expiresInDays": 30});
    let mut first = None;
    for n in 0..50 {
        let reply = create(&auth, &signed.access_token, &body).await;
        assert_eq!(reply.status, 200, "token {n}: {reply:?}");
        first.get_or_insert_with(|| made(&reply).id);
    }
    assert_eq!(answer(&create(&auth, &signed.access_token, &body).await), (422, "too_many_tokens".to_string()));
    let first = first.expect("a token");
    let revoked = auth
        .http()
        .with_bearer(&signed.access_token)
        .send("DELETE", &format!("/api/auth/tokens/{first}"), Some("application/json"), Vec::new())
        .await;
    assert_eq!(revoked.status, 204);
    assert_eq!(create(&auth, &signed.access_token, &body).await.status, 200, "the positive control");
}

/// Spec 22 and 28 `never_is_explicit`: `expiresInDays: null` is a token with no end; with no field the token lives 90
/// days (`auth.apiTokens.defaultDays`); 0 days is `invalid_request`.
#[tokio::test]
async fn never_is_explicit() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let never = create(&auth, &signed.access_token, &json!({"name": "never", "scopes": ["read"], "expiresInDays": null})).await;
    assert_eq!(never.status, 200, "{never:?}");
    assert_eq!(never.json()["expiresAt"], Value::Null, "{never:?}");
    let default = create(&auth, &signed.access_token, &json!({"name": "default", "scopes": ["read"]})).await;
    assert_eq!(made(&default).expires_at, Some(auth.clock().now_ms() + 90 * DAY_MS));
    let zero = create(&auth, &signed.access_token, &json!({"name": "zero", "scopes": ["read"], "expiresInDays": 0})).await;
    assert_eq!(answer(&zero), (400, "invalid_request".to_string()));
    let listed = list(&auth, &signed.access_token).await;
    let never_row = listed.iter().find(|row| row["name"] == "never").expect("the row");
    assert_eq!(never_row["expiresAt"], Value::Null);
}

/// Spec 22 and 28 `last_used_hourly`: `lastUsedAt` is written at the first use, and again only after an hour.
#[tokio::test]
async fn last_used_hourly() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (signed, made) = token_of(&auth, &user, &["read"]).await;
    let last_used = |listed: Vec<Value>| listed[0]["lastUsedAt"].as_i64();
    assert_eq!(last_used(list(&auth, &signed.access_token).await), None, "not used yet");
    let first = auth.clock().now_ms();
    assert_eq!(me(&auth, &made.token).await.status, 200);
    let renew = |auth: &TestAuth, refresh: &str| {
        let http = auth.http();
        let refresh = refresh.to_string();
        async move { http.post("/api/auth/refresh", &json!({"refreshToken": refresh})).await.json() }
    };
    assert_eq!(last_used(list(&auth, &signed.access_token).await), Some(first));
    auth.clock().advance(10 * MINUTE);
    assert_eq!(me(&auth, &made.token).await.status, 200);
    let body = renew(&auth, &signed.refresh_token).await;
    let access = body["accessToken"].as_str().expect("an access token").to_string();
    assert_eq!(last_used(list(&auth, &access).await), Some(first), "a use in the hour writes nothing");
    auth.clock().advance(51 * MINUTE);
    assert_eq!(me(&auth, &made.token).await.status, 200);
    let refresh = body["refreshToken"].as_str().expect("a refresh token").to_string();
    let access = renew(&auth, &refresh).await["accessToken"].as_str().expect("an access token").to_string();
    assert_eq!(last_used(list(&auth, &access).await), Some(first + 61 * 60_000), "a use after an hour");
}

/// R47 with the API token `token` on `target`, started and held after its reads and before its write. Returns the
/// request and the sender that releases it.
async fn held_admin_sign_out(auth: &TestAuth, token: &str, target: &str) -> (tokio::task::JoinHandle<Reply>, std::sync::mpsc::Sender<()>) {
    let (reached, release) = auth.auth().hold_admin_write();
    let request = {
        let (http, target) = (auth.http().with_bearer(token), target.to_string());
        ferrobase_spawn::spawn(async move { http.post(&format!("/api/auth/admin/users/{target}/sign-out"), &json!({})).await })
    };
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("R47 reached its write");
    (request, release)
}

/// The ruling after Task 28: the re-read of an API token actor inside the write checks the token's expiry and its
/// revoke. A token that expires, or that is revoked, while R47 waits before its write is `invalid_token`, and the
/// target's session stays. The positive control: with no change while it waits, R47 answers 204.
#[tokio::test]
async fn the_in_write_actor_checks_expiry_and_revoke() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let day = json!({"name": "admin", "scopes": ["admin"], "expiresInDays": 1});
    let signed = auth.sign_in(&root).await;
    let control = made(&create(&auth, &signed.access_token, &day).await);
    let (request, release) = held_admin_sign_out(&auth, &control.token, &target.id).await;
    release.send(()).expect("R47 waits");
    let reply = request.await.expect("the request ends");
    assert_eq!(reply.status, 204, "the positive control: {reply:?}");

    let target_session = auth.sign_in(&target).await;
    let expiring = made(&create(&auth, &signed.access_token, &day).await);
    let expires_at = expiring.expires_at.expect("an expiry");
    let (request, release) = held_admin_sign_out(&auth, &expiring.token, &target.id).await;
    auth.clock().set(expires_at);
    release.send(()).expect("R47 waits");
    let reply = request.await.expect("the request ends");
    assert_eq!(answer(&reply), (401, "invalid_token".to_string()), "a token that expired before the write: {reply:?}");
    let renewed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": target_session.refresh_token})).await;
    assert_eq!(renewed.status, 200, "the target's session stays: {renewed:?}");

    let signed = auth.sign_in(&root).await;
    let revoked = made(&create(&auth, &signed.access_token, &day).await);
    let (request, release) = held_admin_sign_out(&auth, &revoked.token, &target.id).await;
    let gone = auth
        .http()
        .with_bearer(&signed.access_token)
        .send("DELETE", &format!("/api/auth/tokens/{}", revoked.id), Some("application/json"), Vec::new())
        .await;
    assert_eq!(gone.status, 204, "R31: {gone:?}");
    release.send(()).expect("R47 waits");
    let reply = request.await.expect("the request ends");
    assert_eq!(answer(&reply), (401, "invalid_token".to_string()), "a token revoked before the write: {reply:?}");
}

/// Sets `disabled` of `user` by raw SQL on the writer: each value of `states` in order, in one transaction.
async fn set_disabled(auth: &TestAuth, user: &str, states: &[bool]) {
    let (uid, states) = (user.to_string(), states.to_vec());
    auth.database()
        .system_write(Vec::new(), move |tx| {
            for on in states {
                tx.execute("UPDATE users SET disabled = ?2 WHERE id = ?1", rusqlite::params![uid, on])?;
            }
            Ok::<(), WriteError>(())
        })
        .expect("the change");
    auth.user_changes_settled().await;
}

/// Review 28, item 2 (probe A1): a disable revokes the API tokens of the user (spec 22, 15.3), so they never work again
/// after a re-enable: by R43, by raw SQL, and by a disable and an enable in one transaction. The positive control: a
/// token made after the re-enable works.
#[tokio::test]
async fn a_disable_revokes_api_tokens() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let root = auth.sign_in(&root).await;
    let user = auth.make_user("member").await;
    for path in ["R43", "raw", "one transaction"] {
        let (_, made) = token_of(&auth, &user, &["read"]).await;
        assert_eq!(me(&auth, &made.token).await.status, 200, "{path}: before");
        match path {
            "R43" => {
                for on in [true, false] {
                    let reply = auth
                        .http()
                        .with_bearer(&root.access_token)
                        .send(
                            "PATCH",
                            &format!("/api/auth/admin/users/{}", user.id),
                            Some("application/json"),
                            serde_json::to_vec(&json!({"disabled": on})).expect("json"),
                        )
                        .await;
                    assert_eq!(reply.status, 200, "{path}: {reply:?}");
                    auth.user_changes_settled().await;
                }
            }
            "raw" => {
                set_disabled(&auth, &user.id, &[true]).await;
                set_disabled(&auth, &user.id, &[false]).await;
            }
            _ => set_disabled(&auth, &user.id, &[true, false]).await,
        }
        assert_eq!(answer(&me(&auth, &made.token).await), (401, "invalid_token".to_string()), "{path}: after the re-enable");
        let signed = auth.sign_in(&user).await;
        assert!(list(&auth, &signed.access_token).await.iter().all(|token| token["id"] != made.id.as_str()), "{path}: not listed");
    }
    let (_, made) = token_of(&auth, &user, &["read"]).await;
    assert_eq!(me(&auth, &made.token).await.status, 200, "the positive control");
}

/// Review 29 (probe A7): a disable and an enable in one transaction (the stale path of the change worker), and before
/// the worker writes the revoke time: (a) a trim keeps the row with `revoked_at = 0`, and (b) with the row gone, the
/// socket of the token still closes with 4003, because the stale path closes the token sockets of the user. In both
/// cases the token is refused after it. The positive control (probe A8): the same path with no trim closes the socket.
#[tokio::test]
async fn a_stale_disable_closes_token_sockets() {
    for case in ["no trim", "trim", "row gone"] {
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let user = auth.make_user("member").await;
        let (_, made) = token_of(&auth, &user, &["read"]).await;
        let (mut client, ready) = auth.socket(&made.token).await;
        assert_eq!(ready["t"], "ready", "{case}: {ready}");
        let (reached, release) = auth.auth().hold_user_change_end();
        let uid = user.id.clone();
        auth.database()
            .system_write(Vec::new(), move |tx| {
                tx.execute("UPDATE users SET disabled = 1 WHERE id = ?1", [&uid])?;
                tx.execute("UPDATE users SET disabled = 0 WHERE id = ?1", [&uid])?;
                Ok::<(), WriteError>(())
            })
            .expect("the disable and the enable");
        ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the worker is held");
        let waiting = || {
            auth.database()
                .auth_read(|conn| conn.query_row("SELECT count(*) FROM _api_tokens WHERE revoked_at = 0", [], |row| row.get::<_, i64>(0)))
                .expect("a read")
        };
        assert_eq!(waiting(), 1, "{case}: the trigger revoked the token");
        match case {
            "trim" => {
                auth.auth().trim().expect("the trim");
                assert_eq!(waiting(), 1, "{case}: the trim keeps a row that waits for its revoke time");
            }
            "row gone" => {
                auth.database()
                    .system_write(Vec::new(), |tx| {
                        tx.execute("DELETE FROM _api_tokens WHERE revoked_at = 0", [])?;
                        Ok::<(), WriteError>(())
                    })
                    .expect("the delete");
                assert_eq!(waiting(), 0, "{case}");
            }
            _ => {}
        }
        release.send(()).expect("the worker waits");
        assert_ended(&auth, &mut client, &made.token, "invalid_token").await;
    }
}

/// Spec 9.2, 22 and 28 `api_token_session_values`: the `ready` of a token's `hello` has `auth: {kind: "api_token", mfa:
/// false, scopes}` and the user with the role; the `token` frame is `not_allowed`.
#[tokio::test]
async fn api_token_session_values() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let (_, made) = token_of(&auth, &user, &["write", "read"]).await;
    let (mut client, ready) = auth.socket(&made.token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(ready["auth"], json!({"kind": "api_token", "mfa": false, "scopes": ["read", "write"], "package": null, "reason": null}));
    assert_eq!(ready["user"], json!({"id": user.id, "role": "member"}));
    client.send(json!({"t": "token", "id": "t1"})).await;
    let refused = client.next().await;
    assert_eq!((refused["code"].as_str(), refused["id"].as_str()), (Some("not_allowed"), Some("t1")), "{refused}");
    let me = me(&auth, &made.token).await;
    assert_eq!(me.status, 200, "{me:?}");
    assert_eq!(me.json()["session"]["kind"], "api_token");
    assert_eq!(me.json()["session"]["mfa"], false);
}
