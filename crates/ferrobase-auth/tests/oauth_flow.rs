//! The provider flow (spec 20.2, 20.3; plan Task 33): R34 starts a flow, R35 sends the browser to the provider with
//! the flow cookie, R36 checks the answer of the provider and gives the app a one-time code after `#`, R37 ends the
//! flow, and R38 removes a link. The provider is the test OIDC provider in the process. A [`Browser`] keeps the cookies
//! and follows each redirect by hand. No test waits on real time: the server's clock is a `TestClock`.
use std::time::Duration;

use ferrobase_auth::{
    test_provider::{Browser, TEST_OAUTH_RETURN, TestProvider, fragment, pkce},
    test_support::{Reply, SettingsPatch, TestAuth},
};
use ferrobase_data::{Clock as _, test_id};
use serde_json::{Value, json};

const MINUTE: Duration = Duration::from_secs(60);

/// The provider id of the tests.
const PROVIDER: &str = "test";

/// The redirect URI of each flow: the public URL of the test server and the path of R36.
const REDIRECT_URI: &str = "https://app.example.test/api/auth/oauth/callback";

fn code(reply: &Reply) -> String {
    serde_json::from_slice::<Value>(&reply.body).unwrap_or(Value::Null)["error"]["code"].as_str().unwrap_or_default().to_string()
}

fn answer(reply: &Reply) -> (u16, String) {
    (reply.status, code(reply))
}

/// A test server with the web return template and the `oidc` provider `test` of a test provider.
async fn start() -> (TestAuth, TestProvider) {
    start_with(SettingsPatch::default()).await
}

async fn start_with(patch: SettingsPatch) -> (TestAuth, TestProvider) {
    let auth = TestAuth::start(patch.set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)).await;
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    auth.oidc_provider(&provider, PROVIDER).await;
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

/// R37 with `body` and `bearer`.
async fn exchange(auth: &TestAuth, bearer: Option<&str>, body: &Value) -> Reply {
    let client = match bearer {
        Some(bearer) => auth.http().with_bearer(bearer),
        None => auth.http(),
    };
    client.post("/api/auth/oauth/exchange", body).await
}

/// The URL of R35 of a new flow of `purpose`, with its client verifier.
async fn go_url(auth: &TestAuth, purpose: &str, bearer: Option<&str>) -> (String, String) {
    let (verifier, challenge) = pkce();
    let started = oauth_start(auth, bearer, &json!({"provider": PROVIDER, "purpose": purpose, "clientChallenge": challenge})).await;
    assert_eq!(started.status, 200, "R34: {started:?}");
    (started.json()["url"].as_str().expect("the URL").to_string(), verifier)
}

/// The identities of `user` in R6.
async fn identities(auth: &TestAuth, bearer: &str) -> Vec<Value> {
    let me = auth.http().with_bearer(bearer).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "{me:?}");
    me.json()["identities"].as_array().expect("identities").clone()
}

/// A user with no password who accepted an invite with the provider as `subject`, and the session of the accept.
async fn invited_by_provider(auth: &TestAuth, provider: &TestProvider, subject: &str) -> (String, Value) {
    let root = auth.make_superuser().await;
    let root = auth.sign_in(&root).await;
    let id = test_id(&format!("inv {subject}").chars().take(12).collect::<String>());
    let email = format!("{subject}@example.test");
    let made = auth
        .http()
        .with_bearer(&root.access_token)
        .post("/api/auth/admin/users", &json!({"id": id, "email": email, "role": "member"}))
        .await;
    assert_eq!(made.status, 200, "{made:?}");
    let invite = made.json()["invite"]["token"].as_str().expect("the invite token").to_string();
    provider.set_person(subject, json!({}));
    let accepted = auth.oauth_run(PROVIDER, "invite", None, json!({"inviteToken": invite}), json!({"name": "Invited Person"})).await;
    assert_eq!(accepted.status, 200, "{accepted:?}");
    (id, accepted.json())
}

/// Spec 20.2 `link_then_sign_in`: a signed-in user links the provider identity (purpose `link`, with step-up); then a
/// provider sign-in gives a session of that user, with the method of the provider. The events `identity.linked` and
/// `sign_in` hold the provider; R6 lists the identity.
#[tokio::test]
async fn link_then_sign_in() {
    let (auth, provider) = start().await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    provider.set_person("alice-subject", json!({}));
    let linked = auth.oauth_run(PROVIDER, "link", Some(&signed.access_token), json!({}), json!({})).await;
    assert_eq!(linked.status, 200, "{linked:?}");
    let identity = linked.json()["identity"].clone();
    assert_eq!(identity["provider"], PROVIDER, "{identity}");
    let listed = identities(&auth, &signed.access_token).await;
    assert_eq!(listed, vec![identity.clone()], "R6 lists the link");
    assert!(!identity.to_string().contains("alice-subject"), "the id is not the subject: {identity}");

    let session = auth.oauth_run(PROVIDER, "sign_in", None, json!({}), json!({})).await;
    assert_eq!(session.status, 200, "{session:?}");
    let body = session.json();
    assert_eq!(body["user"]["id"], user.id.as_str(), "{body}");
    assert!(body["accessToken"].is_string() && body["refreshToken"].is_string(), "{body}");
    let events = auth.events();
    let linked = events.iter().find(|event| event.event == "identity.linked").expect("identity.linked");
    assert_eq!((linked.user.as_deref(), linked.detail["provider"].as_str()), (Some(user.id.as_str()), Some(PROVIDER)));
    let signed_in = events.iter().rev().find(|event| event.event == "sign_in").expect("sign_in");
    assert_eq!((signed_in.user.as_deref(), signed_in.detail["method"].as_str()), (Some(user.id.as_str()), Some(PROVIDER)), "{signed_in:?}");
    assert!(!format!("{events:?}").contains("fb_code_"), "no code in an event");
}

/// Spec 28 `oidc_no_email_link`: an ID token with the email of a user and `email_verified: true`, and a subject that
/// no user has, gets `identity_not_linked` and makes no user and no link.
#[tokio::test]
async fn oidc_no_email_link() {
    let (auth, provider) = start().await;
    let user = auth.make_user("member").await;
    let users =
        |auth: &TestAuth| auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM users", [], |row| row.get::<_, i64>(0)));
    let before = users(&auth).expect("the users");
    provider.set_person("a-new-subject", json!({"email": user.email, "email_verified": true}));
    let refused = auth.oauth_run(PROVIDER, "sign_in", None, json!({}), json!({})).await;
    assert_eq!(answer(&refused), (403, "identity_not_linked".to_string()), "{refused:?}");
    assert_eq!(users(&auth).expect("the users"), before, "no user is made");
    let links = auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM _oauth_identities", [], |row| row.get::<_, i64>(0)));
    assert_eq!(links.expect("the links"), 0, "no link is made");
}

/// Spec 20.3 `identity_in_use`: an identity that a user has cannot be linked to another user; the first user keeps it.
#[tokio::test]
async fn identity_in_use() {
    let (auth, provider) = start().await;
    let (alice, bob) = (auth.make_user("member").await, auth.make_user("member").await);
    let (alice, bob) = (auth.sign_in(&alice).await, auth.sign_in(&bob).await);
    provider.set_person("shared-subject", json!({}));
    let linked = auth.oauth_run(PROVIDER, "link", Some(&alice.access_token), json!({}), json!({})).await;
    assert_eq!(linked.status, 200, "{linked:?}");
    let refused = auth.oauth_run(PROVIDER, "link", Some(&bob.access_token), json!({}), json!({})).await;
    assert_eq!(answer(&refused), (409, "identity_in_use".to_string()), "{refused:?}");
    assert_eq!(identities(&auth, &alice.access_token).await.len(), 1);
    assert!(identities(&auth, &bob.access_token).await.is_empty());
}

/// Spec 28 `oauth_flow_binding`: the flow belongs to the client and the browser that started it. R36 with another
/// browser's cookie, a used `state`, a wrong `clientVerifier`, a code used two times, a code after 61 s of the clock, a
/// `link` exchange with another user's bearer, and R35 a second time for one flow: each fails. The positive control is
/// the whole right flow.
#[tokio::test]
async fn oauth_flow_binding() {
    let (auth, provider) = start().await;
    let (alice, bob) = (auth.make_user("member").await, auth.make_user("member").await);
    let (alice, bob) = (auth.sign_in(&alice).await, auth.sign_in(&bob).await);
    provider.set_person("alice-subject", json!({}));
    let linked = auth.oauth_run(PROVIDER, "link", Some(&alice.access_token), json!({}), json!({})).await;
    assert_eq!(linked.status, 200, "the positive control: {linked:?}");

    // R36 with another browser's cookie; the starter's browser then ends the flow.
    let (go, verifier) = go_url(&auth, "sign_in", None).await;
    let mut starter = Browser::new();
    let at_go = starter.server(&auth, &go).await;
    assert_eq!(at_go.status, 302, "{at_go:?}");
    let again = starter.server(&auth, &go).await;
    assert_eq!(again.status, 400, "R35 a second time: {again:?}");
    assert!(again.header("content-type").is_some_and(|value| value.starts_with("text/plain")), "{again:?}");
    let (_, back) = starter.provider(at_go.header("location").expect("to the provider")).await;
    let back = back.expect("back to R36");
    let mut other = Browser::new();
    let (other_go, _) = go_url(&auth, "sign_in", None).await;
    assert_eq!(other.server(&auth, &other_go).await.status, 302, "the other browser has a flow cookie of its own");
    let stolen = other.server(&auth, &back).await;
    assert_eq!(fragment(stolen.header("location").expect("a redirect"))["error"], "invalid_token", "{stolen:?}");
    let right = starter.server(&auth, &back).await;
    let code = fragment(right.header("location").expect("a redirect"))["code"].clone();
    // A used state.
    let used = starter.server(&auth, &back).await;
    assert_eq!(fragment(used.header("location").expect("a redirect"))["error"], "invalid_token", "a used state: {used:?}");

    // A wrong client verifier; the code is then used.
    let (wrong, _) = pkce();
    let refused = exchange(&auth, None, &json!({"code": code, "clientVerifier": wrong})).await;
    assert_eq!(answer(&refused), (400, "invalid_token".to_string()), "a wrong verifier: {refused:?}");
    let after = exchange(&auth, None, &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(answer(&after), (400, "invalid_token".to_string()), "the code went with the wrong try: {after:?}");

    // A code used two times.
    let (go, verifier) = go_url(&auth, "sign_in", None).await;
    let code = Browser::new().follow(&auth, &go).await["code"].clone();
    let first = exchange(&auth, None, &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(first.status, 200, "{first:?}");
    let second = exchange(&auth, None, &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(answer(&second), (400, "invalid_token".to_string()), "a code two times: {second:?}");

    // A code after 61 s of the clock; one after 59 s passes.
    let (go, verifier) = go_url(&auth, "sign_in", None).await;
    let code = Browser::new().follow(&auth, &go).await["code"].clone();
    auth.clock().advance(Duration::from_secs(59));
    let in_time = exchange(&auth, None, &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(in_time.status, 200, "59 s: {in_time:?}");
    let (go, verifier) = go_url(&auth, "sign_in", None).await;
    let code = Browser::new().follow(&auth, &go).await["code"].clone();
    auth.clock().advance(Duration::from_secs(61));
    let late = exchange(&auth, None, &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(answer(&late), (400, "invalid_token".to_string()), "61 s: {late:?}");

    // A `link` exchange with another user's bearer.
    let fresh = auth.make_user("member").await;
    let fresh = auth.sign_in(&fresh).await;
    provider.set_person("fresh-subject", json!({}));
    let (go, verifier) = go_url(&auth, "link", Some(&fresh.access_token)).await;
    let code = Browser::new().follow(&auth, &go).await["code"].clone();
    let moved = exchange(&auth, Some(&bob.access_token), &json!({"code": code, "clientVerifier": verifier})).await;
    assert_eq!(answer(&moved), (403, "forbidden".to_string()), "another user's bearer: {moved:?}");
    assert!(identities(&auth, &bob.access_token).await.is_empty());
    assert!(identities(&auth, &fresh.access_token).await.is_empty(), "the refused exchange used the code");
}

/// RFC 9207 `mix_up_iss`: the provider's metadata says that it sends `iss`; a redirect with another `iss`, or with
/// none, is `provider_error` in the fragment. The positive control: the right `iss`.
#[tokio::test]
async fn mix_up_iss() {
    let (auth, provider) = start().await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    provider.set_person("mix-subject", json!({}));
    assert_eq!(auth.oauth_run(PROVIDER, "link", Some(&signed.access_token), json!({}), json!({})).await.status, 200);
    for iss in [Some("https://evil.example.test"), None] {
        provider.set_callback_iss(iss);
        let (go, _) = go_url(&auth, "sign_in", None).await;
        let back = Browser::new().follow(&auth, &go).await;
        assert_eq!(back.get("error").map(String::as_str), Some("provider_error"), "{iss:?}: {back:?}");
        assert!(!back.contains_key("code"));
    }
    provider.set_callback_iss(Some(&provider.issuer()));
    let (go, _) = go_url(&auth, "sign_in", None).await;
    assert!(Browser::new().follow(&auth, &go).await.contains_key("code"), "the positive control");
}

/// Spec 7 and 20.3 `callback_errors_go_to_the_fragment`: R36 redirects to the app's return URL with `#error=<code>`
/// for an unknown state and for an error of the provider, and with `#code=` for the right flow. No redirect has a
/// query: a code is never in a query.
#[tokio::test]
async fn callback_errors_go_to_the_fragment() {
    let (auth, provider) = start().await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    provider.set_person("frag-subject", json!({}));
    assert_eq!(auth.oauth_run(PROVIDER, "link", Some(&signed.access_token), json!({}), json!({})).await.status, 200);
    let location = |reply: &Reply| {
        assert_eq!(reply.status, 302, "{reply:?}");
        let location = reply.header("location").expect("a redirect").to_string();
        let url = url::Url::parse(&location).expect("a URL");
        assert_eq!(url.query(), None, "no query: {location}");
        assert!(location.starts_with("https://app.example.test/oauth#"), "{location}");
        location
    };
    let mut browser = Browser::new();
    let unknown = browser.server(&auth, &format!("/api/auth/oauth/callback?code=c&state={}", "s".repeat(43))).await;
    assert_eq!(fragment(&location(&unknown))["error"], "invalid_token");
    let none = browser.server(&auth, "/api/auth/oauth/callback").await;
    assert_eq!(fragment(&location(&none))["error"], "invalid_token");

    let (go, _) = go_url(&auth, "sign_in", None).await;
    let at_go = browser.server(&auth, &go).await;
    let to_provider = url::Url::parse(at_go.header("location").expect("to the provider")).expect("a URL");
    let state = to_provider.query_pairs().find(|(key, _)| key == "state").expect("a state").1.to_string();
    let denied = browser.server(&auth, &format!("/api/auth/oauth/callback?error=access_denied&state={state}")).await;
    assert_eq!(fragment(&location(&denied))["error"], "provider_error");

    let (go, _) = go_url(&auth, "sign_in", None).await;
    let at_go = browser.server(&auth, &go).await;
    let (_, back) = browser.provider(at_go.header("location").expect("to the provider")).await;
    let right = browser.server(&auth, &back.expect("back")).await;
    assert!(fragment(&location(&right))["code"].starts_with("fb_code_"), "{right:?}");
}

/// Spec 20.3 `request_to_provider_form`: the redirect of R35 to the provider has `response_type=code`, the scope
/// `openid`, `code_challenge_method=S256`, the one redirect URI, the client id, and a `state`, a `nonce` and a
/// challenge of 43 characters each; R35 sets the flow cookie of spec 20.3.
#[tokio::test]
async fn request_to_provider_form() {
    let (auth, provider) = start().await;
    let (go, _) = go_url(&auth, "sign_in", None).await;
    assert!(go.starts_with("https://app.example.test/api/auth/oauth/go?flow="), "{go}");
    let mut browser = Browser::new();
    let at_go = browser.server(&auth, &go).await;
    assert_eq!(at_go.status, 302, "{at_go:?}");
    let cookie = at_go.header("set-cookie").expect("the flow cookie");
    assert!(cookie.starts_with("__Host-fb_oauth="), "{cookie}");
    for part in ["Path=/", "Secure", "HttpOnly", "SameSite=Lax", "Max-Age=600"] {
        assert!(cookie.split("; ").any(|each| each == part), "{part} in {cookie}");
    }
    let to_provider = at_go.header("location").expect("to the provider").to_string();
    assert!(to_provider.starts_with(&format!("{}/authorize?", provider.issuer())), "{to_provider}");
    let (status, _) = browser.provider(&to_provider).await;
    assert_eq!(status, 302);
    let queries = provider.authorize_queries();
    let query = queries.last().expect("a request");
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["scope"], "openid");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["redirect_uri"], REDIRECT_URI);
    assert_eq!(query["client_id"], format!("client-{PROVIDER}"));
    for field in ["state", "nonce", "code_challenge"] {
        assert_eq!(query[field].len(), 43, "{field}: {query:?}");
        assert!(query[field].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'), "{field}");
    }
    assert_ne!(query["state"], query["nonce"]);
}

/// Spec 16.1 and 20.2 `invite_with_provider`: an invite accepted with the provider consumes the invite, links the
/// identity, sets the name, and signs in; the user has no password, and R12 sets one.
#[tokio::test]
async fn invite_with_provider() {
    let (auth, provider) = start().await;
    let root = auth.make_superuser().await;
    let root = auth.sign_in(&root).await;
    let id = test_id("invitee");
    let made = auth
        .http()
        .with_bearer(&root.access_token)
        .post("/api/auth/admin/users", &json!({"id": id, "email": "invitee@example.test", "role": "member"}))
        .await;
    let invite = made.json()["invite"]["token"].as_str().expect("the invite token").to_string();
    provider.set_person("invitee-subject", json!({}));
    let (go, verifier) = {
        let (verifier, challenge) = pkce();
        let body = json!({"provider": PROVIDER, "purpose": "invite", "clientChallenge": challenge, "inviteToken": invite});
        let started = oauth_start(&auth, None, &body).await;
        assert_eq!(started.status, 200, "{started:?}");
        (started.json()["url"].as_str().expect("the URL").to_string(), verifier)
    };
    let wrong = oauth_start(
        &auth,
        None,
        &json!({"provider": PROVIDER, "purpose": "invite", "clientChallenge": pkce().1, "inviteToken": "fb_invite_wrong"}),
    )
    .await;
    assert_eq!(answer(&wrong), (400, "invalid_token".to_string()), "{wrong:?}");
    let code = Browser::new().follow(&auth, &go).await["code"].clone();
    let accepted = exchange(&auth, None, &json!({"code": code, "clientVerifier": verifier, "name": "Invited Person"})).await;
    assert_eq!(accepted.status, 200, "{accepted:?}");
    let session = accepted.json();
    assert_eq!((session["user"]["id"].as_str(), session["user"]["name"].as_str()), (Some(id.as_str()), Some("Invited Person")));
    let bearer = session["accessToken"].as_str().expect("an access token").to_string();
    let inspect = auth.http().post("/api/auth/invite/inspect", &json!({"token": invite})).await;
    assert_eq!(answer(&inspect), (400, "invalid_token".to_string()), "the invite is consumed");
    let me = auth.http().with_bearer(&bearer).get("/api/auth/me").await.json();
    assert_eq!(me["hasPassword"], false, "{me}");
    assert_eq!(me["identities"].as_array().map(Vec::len), Some(1), "{me}");
    assert_eq!(auth.stored_password(&id), None);
    assert!(auth.events().iter().any(|event| event.event == "invite.accepted" && event.user.as_deref() == Some(id.as_str())));

    let password = "a password set after a provider invite";
    let changed = auth.http().with_bearer(&bearer).post("/api/auth/password/change", &json!({"password": password})).await;
    assert_eq!(changed.status, 204, "{changed:?}");
    let signed = auth.http().post("/api/auth/sign-in", &json!({"name": "invitee@example.test", "password": password})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
}

/// Spec 19.3 `reauth_with_provider`: a user with no password proves again with the provider flow (purpose `reauth`);
/// the proof opens a `step` route that a proof of 11 minutes did not. Review 33, item 3 (P11): a user who also has a
/// password can prove with a linked provider too (a provider sign-in gives a fresh proof anyway); an identity that is
/// not the caller's is `forbidden`.
#[tokio::test]
async fn reauth_with_provider() {
    let (auth, provider) = start().await;
    let (_, session) = invited_by_provider(&auth, &provider, "reauth-subject").await;
    let refresh = session["refreshToken"].as_str().expect("a refresh token").to_string();
    auth.clock().advance(11 * MINUTE);
    let renewed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": refresh})).await.json();
    let bearer = renewed["accessToken"].as_str().expect("an access token").to_string();
    let create = |bearer: String| {
        let client = auth.http().with_bearer(&bearer);
        async move { client.post("/api/auth/tokens", &json!({"name": "a script", "scopes": ["read"], "expiresInDays": 30})).await }
    };
    assert_eq!(answer(&create(bearer.clone()).await), (403, "reauth_required".to_string()));
    let proved = auth.oauth_run(PROVIDER, "reauth", Some(&bearer), json!({}), json!({})).await;
    assert_eq!(proved.status, 200, "{proved:?}");
    let proof = proved.json();
    assert_eq!(proof["provedAt"], auth.clock().now_ms(), "{proof}");
    assert!(proof["validUntil"].as_i64() > proof["provedAt"].as_i64());
    assert_eq!(create(bearer).await.status, 200, "the step route takes the new proof");

    let with_password = auth.make_user("member").await;
    let with_password = auth.sign_in(&with_password).await;
    provider.set_person("password-user-reauth", json!({}));
    let linked = auth.oauth_run(PROVIDER, "link", Some(&with_password.access_token), json!({}), json!({})).await;
    assert_eq!(linked.status, 200, "{linked:?}");
    auth.clock().advance(11 * MINUTE);
    let renewed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": with_password.refresh_token})).await.json();
    let bearer = renewed["accessToken"].as_str().expect("an access token").to_string();
    assert_eq!(answer(&create(bearer.clone()).await), (403, "reauth_required".to_string()));
    provider.set_person("not-this-users-subject", json!({}));
    let refused = auth.oauth_run(PROVIDER, "reauth", Some(&bearer), json!({}), json!({})).await;
    assert_eq!(answer(&refused), (403, "forbidden".to_string()), "another identity: {refused:?}");
    provider.set_person("password-user-reauth", json!({}));
    let proved = auth.oauth_run(PROVIDER, "reauth", Some(&bearer), json!({}), json!({})).await;
    assert_eq!(proved.status, 200, "a user with a password and a linked provider: {proved:?}");
    assert_eq!(create(bearer).await.status, 200, "the step route takes the new proof");
}

/// Spec 20.2 `unlink_last_method`: R38 refuses to remove the last sign-in method of a user with no password
/// (`last_sign_in_method`); with a second identity it removes one, with the event `identity.unlinked`. A user with a
/// password removes the only identity. An unknown id is `not_found`.
#[tokio::test]
async fn unlink_last_method() {
    let (auth, provider) = start().await;
    let (_, session) = invited_by_provider(&auth, &provider, "only-subject").await;
    let bearer = session["accessToken"].as_str().expect("an access token").to_string();
    let unlink = |id: String| {
        let client = auth.http().with_bearer(&bearer);
        async move { client.send("DELETE", &format!("/api/auth/identities/{id}"), Some("application/json"), Vec::new()).await }
    };
    let first = identities(&auth, &bearer).await[0]["id"].as_str().expect("an id").to_string();
    assert_eq!(answer(&unlink(first.clone()).await), (409, "last_sign_in_method".to_string()));
    provider.set_person("second-subject", json!({}));
    assert_eq!(auth.oauth_run(PROVIDER, "link", Some(&bearer), json!({}), json!({})).await.status, 200);
    assert_eq!(identities(&auth, &bearer).await.len(), 2);
    assert_eq!(unlink(first.clone()).await.status, 204);
    assert!(auth.events().iter().any(|event| event.event == "identity.unlinked" && event.detail["provider"] == PROVIDER));
    let second = identities(&auth, &bearer).await[0]["id"].as_str().expect("an id").to_string();
    assert_eq!(answer(&unlink(second).await), (409, "last_sign_in_method".to_string()), "the last one stays");
    assert_eq!(answer(&unlink(first).await), (404, "not_found".to_string()), "gone");

    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    provider.set_person("password-user-subject", json!({}));
    assert_eq!(auth.oauth_run(PROVIDER, "link", Some(&signed.access_token), json!({}), json!({})).await.status, 200);
    let only = identities(&auth, &signed.access_token).await[0]["id"].as_str().expect("an id").to_string();
    let removed = auth
        .http()
        .with_bearer(&signed.access_token)
        .send("DELETE", &format!("/api/auth/identities/{only}"), Some("application/json"), Vec::new())
        .await;
    assert_eq!(removed.status, 204, "a user with a password: {removed:?}");
}

/// Review 33, item 2 (P13): R38 counts only an identity of an ENABLED provider as another sign-in method. With the
/// other identity's provider disabled, the last link of an enabled provider stays; after the other provider is enabled
/// again, the link goes.
#[tokio::test]
async fn unlink_counts_only_enabled_providers() {
    let (auth, provider) = start().await;
    let (_, session) = invited_by_provider(&auth, &provider, "enabled-subject").await;
    let bearer = session["accessToken"].as_str().expect("an access token").to_string();
    auth.oidc_provider(&provider, "other").await;
    provider.set_person("other-subject", json!({}));
    assert_eq!(auth.oauth_run("other", "link", Some(&bearer), json!({}), json!({})).await.status, 200);
    let set_other = |enabled: bool| {
        let args = json!({"id": "other", "kind": "oidc", "issuer": provider.issuer(), "clientId": "client-other", "enabled": enabled});
        let auth = &auth;
        async move { auth.control(&json!({"v": 1, "op": "provider.set", "args": args})).await }
    };
    let off = set_other(false).await;
    assert_eq!(off["ok"], true, "{off}");
    let first = identities(&auth, &bearer).await.iter().find(|link| link["provider"] == PROVIDER).expect("the link")["id"]
        .as_str()
        .expect("an id")
        .to_string();
    let unlink = || {
        let client = auth.http().with_bearer(&bearer);
        let path = format!("/api/auth/identities/{first}");
        async move { client.send("DELETE", &path, Some("application/json"), Vec::new()).await }
    };
    assert_eq!(answer(&unlink().await), (409, "last_sign_in_method".to_string()), "the other provider is disabled");
    assert_eq!(set_other(true).await["ok"], true);
    assert_eq!(unlink().await.status, 204, "the positive control: the other provider is enabled");
}

/// Spec 20.1 `disabled_provider_is_not_found`: R34 with a disabled provider, or with an unknown one, is `not_found`.
/// The positive control: the enabled provider.
#[tokio::test]
async fn disabled_provider_is_not_found() {
    let (auth, provider) = start().await;
    let args = json!({"id": "off", "kind": "oidc", "issuer": provider.issuer(), "clientId": "c", "clientSecret": "s", "enabled": false});
    assert_eq!(auth.control(&json!({"v": 1, "op": "provider.set", "args": args})).await["ok"], true);
    for id in ["off", "nobody"] {
        let refused = oauth_start(&auth, None, &json!({"provider": id, "purpose": "sign_in", "clientChallenge": pkce().1})).await;
        assert_eq!(answer(&refused), (404, "not_found".to_string()), "{id}: {refused:?}");
    }
    let started = oauth_start(&auth, None, &json!({"provider": PROVIDER, "purpose": "sign_in", "clientChallenge": pkce().1})).await;
    assert_eq!(started.status, 200, "{started:?}");
    // A flow whose provider is turned off before R35 does not go on (review 32, item 2).
    let go = started.json()["url"].as_str().expect("the URL").to_string();
    let off = json!({"id": PROVIDER, "kind": "oidc", "issuer": provider.issuer(), "clientId": "c", "enabled": false});
    assert_eq!(auth.control(&json!({"v": 1, "op": "provider.set", "args": off})).await["ok"], true);
    assert_eq!(Browser::new().server(&auth, &go).await.status, 400, "R35 of a flow of a disabled provider");
}

/// Spec 8 `flow_rows_are_trimmed`: the trim deletes a flow row at its end: 10 minutes after R34, or 60 s after R36.
/// One minute before, it stays.
#[tokio::test]
async fn flow_rows_are_trimmed() {
    let (auth, provider) = start().await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    provider.set_person("trim-subject", json!({}));
    assert_eq!(auth.oauth_run(PROVIDER, "link", Some(&signed.access_token), json!({}), json!({})).await.status, 200);
    let flows = |auth: &TestAuth| {
        auth.database()
            .auth_read(|conn| conn.query_row("SELECT count(*) FROM _oauth_flows", [], |row| row.get::<_, i64>(0)))
            .expect("the count")
    };
    assert_eq!(flows(&auth), 0, "an exchange deletes its flow");
    let _started = go_url(&auth, "sign_in", None).await;
    let (go, _) = go_url(&auth, "sign_in", None).await;
    let _code = Browser::new().follow(&auth, &go).await;
    assert_eq!(flows(&auth), 2);
    auth.clock().advance(Duration::from_secs(59));
    auth.auth().trim().expect("the trim");
    assert_eq!(flows(&auth), 2, "59 s");
    auth.clock().advance(Duration::from_secs(2));
    auth.auth().trim().expect("the trim");
    assert_eq!(flows(&auth), 1, "the code of R36 lives 60 s");
    auth.clock().advance(8 * MINUTE);
    auth.auth().trim().expect("the trim");
    assert_eq!(flows(&auth), 1, "9 minutes and 1 s");
    auth.clock().advance(MINUTE);
    auth.auth().trim().expect("the trim");
    assert_eq!(flows(&auth), 0, "10 minutes after R34");
}
