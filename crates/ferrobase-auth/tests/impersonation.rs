//! Impersonation (spec 21, R33; plan Task 31): who can start it, whom it can act as, what it cannot do, when it ends,
//! and what it leaves in the records. No test waits on real time: the server's clock is a `TestClock`.
use std::time::Duration;

use ferrobase_auth::{
    AuthAuthenticator,
    http::ROUTES,
    mail::MailKind,
    test_support::{HttpClient, NewTestUser, Reply, SettingsPatch, Signed, TestAuth, TestUser},
};
use ferrobase_data::{Clock as _, Expr, Row, Scalar, SessionField, WriteError};
use ferrobase_sync::{
    auth::{Authenticator as _, session_user},
    test_support::Client,
};
use serde_json::{Value, json};

const MINUTE: Duration = Duration::from_secs(60);

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_default().to_string()
}

fn tinycld() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
}

/// R33 by the session `by` for the user `target`.
async fn impersonate(auth: &TestAuth, by: &str, target: &str) -> Reply {
    auth.http().with_bearer(by).post("/api/auth/impersonate", &json!({"user": target})).await
}

/// An impersonation session of `root` (a new sign-in, so a new proof) on `target`: the root's session and the answer.
async fn started(auth: &TestAuth, root: &TestUser, target: &TestUser) -> (Signed, Value) {
    let signed = auth.sign_in(root).await;
    let reply = impersonate(auth, &signed.access_token, &target.id).await;
    assert_eq!(reply.status, 200, "R33: {reply:?}");
    (signed, reply.json())
}

fn token_of(answer: &Value) -> String {
    answer["accessToken"].as_str().unwrap_or_else(|| panic!("no accessToken: {answer}")).to_string()
}

async fn me(auth: &TestAuth, token: &str) -> Reply {
    auth.http().with_bearer(token).get("/api/auth/me").await
}

/// The socket of `token`, after its `ready`.
async fn socket(auth: &TestAuth, token: &str) -> Client {
    let (client, ready) = auth.socket(token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client
}

/// The impersonation token is refused with `session_ended`, and its socket closed with 4003.
async fn ended(auth: &TestAuth, token: &str, client: &mut Client, what: &str) {
    auth.user_changes_settled().await;
    assert_eq!(client.close_before_pong().await, Some(4003), "{what}: the socket");
    let reply = me(auth, token).await;
    assert_eq!((reply.status, code(&reply).as_str()), (401, "session_ended"), "{what}: {reply:?}");
}

async fn system_sql(auth: &TestAuth, sql: &'static str, id: &str) {
    let (database, id) = (auth.database().clone(), id.to_string());
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute(sql, [&id])?;
            Ok::<(), WriteError>(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the write");
}

/// Spec 28 `impersonate_who`: a manager, a superuser with an old proof, an API token with `admin` and an impersonation
/// session are refused; a superuser with a new proof is the positive control.
#[tokio::test]
async fn impersonate_who() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let manager = auth.make_user("admin").await;
    let by_manager = impersonate(&auth, &auth.sign_in(&manager).await.access_token, &target.id).await;
    assert_eq!((by_manager.status, code(&by_manager).as_str()), (403, "forbidden"), "a manager: {by_manager:?}");

    let old = auth.sign_in(&root).await;
    auth.clock().advance(11 * MINUTE);
    let renewed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": old.refresh_token})).await;
    let renewed = renewed.json()["accessToken"].as_str().expect("an access token").to_string();
    let by_old = impersonate(&auth, &renewed, &target.id).await;
    assert_eq!((by_old.status, code(&by_old).as_str()), (403, "reauth_required"), "an old proof: {by_old:?}");

    let root_session = auth.sign_in(&root).await;
    let made = auth
        .http()
        .with_bearer(&root_session.access_token)
        .post("/api/auth/tokens", &json!({"name": "a script", "scopes": ["read", "write", "admin"], "expiresInDays": 30}))
        .await;
    assert_eq!(made.status, 200, "{made:?}");
    let api_token = made.json()["token"].as_str().expect("a token").to_string();
    let by_token = impersonate(&auth, &api_token, &target.id).await;
    assert_eq!((by_token.status, code(&by_token).as_str()), (403, "not_allowed"), "an API token: {by_token:?}");

    let (_, answer) = started(&auth, &root, &target).await;
    let other = auth.make_user("member").await;
    let by_impersonation = impersonate(&auth, &token_of(&answer), &other.id).await;
    assert_eq!((by_impersonation.status, code(&by_impersonation).as_str()), (403, "not_allowed"), "{by_impersonation:?}");
}

/// Spec 28 `impersonate_target`: a superuser, a disabled user and an unknown id are `invalid_target`; a member passes.
#[tokio::test]
async fn impersonate_target() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let other_root = auth.make_superuser().await;
    let disabled = auth.make_user_with(NewTestUser { disabled: true, ..NewTestUser::default() }).await;
    let nobody = ferrobase_data::test_id("nobody");
    for (what, id) in [("a superuser", other_root.id.as_str()), ("a disabled user", &disabled.id), ("an unknown id", &nobody)] {
        let reply = impersonate(&auth, &token, id).await;
        assert_eq!((reply.status, code(&reply).as_str()), (422, "invalid_target"), "{what}: {reply:?}");
    }
    let member = auth.make_user("member").await;
    let reply = impersonate(&auth, &token, &member.id).await;
    assert_eq!(reply.status, 200, "the positive control: {reply:?}");
    assert_eq!(reply.json()["user"]["id"], member.id.as_str());
    assert!(auth.events().iter().all(|event| event.event != "impersonation.start" || event.user.as_deref() == Some(&member.id)));
}

/// The request of the route `route` of `ROUTES` with `client`: its method and path, an id in the path, and an empty JSON
/// object for a method with a body.
async fn call(client: &HttpClient, method: &str, path: &str) -> Reply {
    let path = format!("/api/auth{}", path.replace("{id}", &ferrobase_data::test_id("anyone")));
    let body = if method == "GET" { Vec::new() } else { b"{}".to_vec() };
    client.send(method, &path, Some("application/json"), body).await
}

/// Spec 28 `impersonation_route_list`: each route of `ROUTES` whose `impersonation` column is false answers
/// `not_allowed` to an impersonation session; exactly R4, R6 and R9 have the column; R9 shows one row; the `token`
/// frame is `not_allowed`.
#[tokio::test]
async fn impersonation_route_list() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let own = auth.sign_in(&target).await;
    let (_, answer) = started(&auth, &root, &target).await;
    let token = token_of(&answer);
    let client = auth.http().with_bearer(&token);
    assert!(!ROUTES.is_empty());
    let opens = |route: &&ferrobase_auth::http::RouteInfo| route.limited.allows(ferrobase_sync::auth::SessionKind::Impersonation);
    let allowed: Vec<&str> = ROUTES.iter().filter(opens).map(|route| route.id).collect();
    assert_eq!(allowed, ["R4", "R6", "R9"]);
    assert!(ROUTES.iter().any(|route| route.id == "R33"), "R33 is a route");
    for route in ROUTES.iter().filter(|route| !opens(route)) {
        let reply = call(&client, route.method.as_str(), route.path).await;
        assert_eq!((reply.status, code(&reply).as_str()), (403, "not_allowed"), "{} {}: {reply:?}", route.id, route.path);
    }
    let me = client.get("/api/auth/me").await;
    assert_eq!((me.status, &me.json()["user"]["id"]), (200, &json!(target.id)), "R6: {me:?}");
    assert_eq!(me.json()["session"]["kind"], "impersonation");
    let rows = client.get("/api/auth/sessions").await.json()["sessions"].as_array().expect("sessions").clone();
    assert_eq!(rows.len(), 1, "R9 shows only its own row: {rows:?}");
    let mut socket = socket(&auth, &token).await;
    socket.send(json!({"t": "token", "id": "t1"})).await;
    let refused = socket.next().await;
    assert_eq!((refused["code"].as_str(), refused["id"].as_str()), (Some("not_allowed"), Some("t1")), "{refused}");
    // The positive control: the target's own session calls a route that impersonation cannot.
    assert_eq!(auth.http().with_bearer(&own.access_token).get("/api/auth/events").await.status, 200);
    let out = client.post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "R4: {out:?}");
}

/// Spec 28 `impersonation_ends`: the answer has no refresh token and no cookie; the token lives 60 minutes and then
/// fails, and the socket closes with 4003 at that time through the timer.
#[tokio::test]
async fn impersonation_ends_at_its_time() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let signed = auth.sign_in(&root).await;
    let browser = auth.http().with_bearer(&signed.access_token).with_origin(ferrobase_auth::test_support::TEST_PUBLIC_URL);
    let reply = browser.post("/api/auth/impersonate", &json!({"user": target.id})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.header("set-cookie"), None, "no cookie");
    let answer = reply.json();
    assert!(answer.get("refreshToken").is_none(), "no refresh token: {answer}");
    let expires_at = answer["expiresAt"].as_i64().expect("expiresAt");
    assert_eq!(expires_at, auth.clock().now_ms() + 60 * 60 * 1000, "60 minutes");
    assert_eq!(answer["session"]["kind"], "impersonation");
    let token = token_of(&answer);
    let before = auth.clock().waits();
    let mut client = socket(&auth, &token).await;
    auth.clock().sleeping(before + 1).await;
    auth.clock().set(expires_at - 1);
    assert_eq!(me(&auth, &token).await.status, 200, "the positive control: one millisecond before the end");
    client.expect_nothing_before_pong().await;
    auth.clock().set(expires_at);
    assert_eq!(client.close_before_pong().await, Some(4003), "the timer closes the socket");
    let late = me(&auth, &token).await;
    assert_eq!((late.status, code(&late).as_str()), (401, "token_expired"), "{late:?}");
}

/// Spec 21 and 29a: the end of the actor's session ends the impersonation, by sign-out (R4) and by a disable of the
/// actor; a second start ends the first.
#[tokio::test]
async fn impersonation_ends_with_the_actor() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (root, other_root) = (auth.make_superuser().await, auth.make_superuser().await);
    let target = auth.make_user("member").await;

    let (signed, answer) = started(&auth, &root, &target).await;
    let token = token_of(&answer);
    let mut client = socket(&auth, &token).await;
    let out = auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    ended(&auth, &token, &mut client, "the actor signed out").await;

    let (signed, answer) = started(&auth, &root, &target).await;
    let first = token_of(&answer);
    let mut first_client = socket(&auth, &first).await;
    let second = impersonate(&auth, &signed.access_token, &target.id).await;
    assert_eq!(second.status, 200, "{second:?}");
    ended(&auth, &first, &mut first_client, "a second start").await;
    let second = token_of(&second.json());
    assert_eq!(me(&auth, &second).await.status, 200, "the second session is live");

    let mut second_client = socket(&auth, &second).await;
    let admin = auth.sign_in(&other_root).await.access_token;
    let path = format!("/api/auth/admin/users/{}", root.id);
    let disabled = auth.http().with_bearer(&admin).send("PATCH", &path, Some("application/json"), br#"{"disabled":true}"#.to_vec()).await;
    assert_eq!(disabled.status, 200, "{disabled:?}");
    ended(&auth, &second, &mut second_client, "the actor is disabled").await;
}

/// Spec 21 and 29a: the loss of the actor's `superuser` flag ends the impersonation sessions that the actor started,
/// by R43 and by a system write of `users`; the actor's own session stays.
#[tokio::test]
async fn impersonation_ends_with_the_superuser_flag() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (root, other_root, third) = (auth.make_superuser().await, auth.make_superuser().await, auth.make_superuser().await);
    let target = auth.make_user("member").await;
    let admin = auth.sign_in(&other_root).await.access_token;

    let (signed, answer) = started(&auth, &root, &target).await;
    let token = token_of(&answer);
    let mut client = socket(&auth, &token).await;
    let path = format!("/api/auth/admin/users/{}", root.id);
    let demoted = auth.http().with_bearer(&admin).send("PATCH", &path, Some("application/json"), br#"{"superuser":false}"#.to_vec()).await;
    assert_eq!(demoted.status, 200, "{demoted:?}");
    ended(&auth, &token, &mut client, "R43 removes superuser").await;
    assert_eq!(me(&auth, &signed.access_token).await.status, 200, "the actor's own session stays");

    let (_, answer) = started(&auth, &third, &target).await;
    let token = token_of(&answer);
    let mut client = socket(&auth, &token).await;
    system_sql(&auth, "UPDATE users SET superuser = 0 WHERE id = ?1", &third.id).await;
    ended(&auth, &token, &mut client, "a system write removes superuser").await;
}

/// Spec 29a: R5 of the target ends each impersonation session on the target.
#[tokio::test]
async fn sign_out_all_ends_impersonation_on_the_user() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let own = auth.sign_in(&target).await;
    let (actor, answer) = started(&auth, &root, &target).await;
    let token = token_of(&answer);
    let mut client = socket(&auth, &token).await;
    let all = auth.http().with_bearer(&own.access_token).post("/api/auth/sign-out-all", &json!({})).await;
    assert_eq!(all.status, 204, "{all:?}");
    ended(&auth, &token, &mut client, "R5 of the target").await;
    assert_eq!(me(&auth, &actor.access_token).await.status, 200, "the actor's session stays");
}

/// The rows of `_impersonation_commits`: (seq, session, actor, user).
fn marks(auth: &TestAuth) -> Vec<(i64, String, String, String)> {
    auth.database()
        .auth_read(|conn| {
            conn.prepare("SELECT seq, session, actor, user FROM _impersonation_commits ORDER BY seq")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
                .collect()
        })
        .expect("the marks")
}

/// A write of a new row `note` of `demo/notes` on `client`: the `writeResult`.
async fn rename(client: &mut Client, id: &str, key: &str, note: &str) -> Value {
    let row = json!({"id": ferrobase_data::test_id(note), "title": format!("a note {key}")});
    let op = json!({"op": "insert", "collection": "demo/notes", "row": row});
    client.send(json!({"t": "write", "id": id, "key": key, "ops": [op]})).await;
    loop {
        let message = client.next().await;
        if message["t"] == "writeResult" {
            return message;
        }
    }
}

/// Spec 28 `impersonation_commits_marked`: each commit of the session has a row of `_impersonation_commits` in the same
/// transaction (its number, the session, the actor, the target); a commit of the target's own session has none.
#[tokio::test]
async fn impersonation_commits_marked() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let own = auth.sign_in(&target).await;
    let (_, answer) = started(&auth, &root, &target).await;
    let session = answer["session"]["id"].as_str().expect("a session id").to_string();
    let mut acting = socket(&auth, &token_of(&answer)).await;
    let first = rename(&mut acting, "w1", "0123456789abcdef", "n1").await;
    let second = rename(&mut acting, "w2", "0123456789abcde0", "n2").await;
    let mut own_client = socket(&auth, &own.access_token).await;
    let by_target = rename(&mut own_client, "w3", "0123456789abcde1", "n3").await;
    for result in [&first, &second, &by_target] {
        assert_eq!(result["ok"], true, "{result}");
    }
    let seq = |result: &Value| result["seq"].as_i64().expect("a seq");
    let expected: Vec<(i64, String, String, String)> =
        [&first, &second].iter().map(|result| (seq(result), session.clone(), root.id.clone(), target.id.clone())).collect();
    assert_eq!(marks(&auth), expected, "one mark for each commit of the session, none for the target's own");
    // A write sent again under its key is answered from the store: no new commit and no new mark.
    let again = rename(&mut acting, "w4", "0123456789abcdef", "n1").await;
    assert_eq!(seq(&again), seq(&first));
    assert_eq!(marks(&auth).len(), 2);
}

/// An impersonation session of a superuser on a member, its token and its socket, after a write of the socket that
/// passes (the positive control), and after the change `sql` of the actor's row. The effect of the change in the
/// user-change worker fails one time (a test hook), so that the session is not ended by it: only the check of the
/// actor's row can stop the token.
async fn acting_after_actor_change(auth: &TestAuth, sql: &'static str) -> (String, Client) {
    let (root, _other_root) = (auth.make_superuser().await, auth.make_superuser().await);
    let target = auth.make_user("member").await;
    let (_, answer) = started(auth, &root, &target).await;
    let token = token_of(&answer);
    let mut client = socket(auth, &token).await;
    assert_eq!(me(auth, &token).await.status, 200, "the actor is an enabled superuser");
    assert_eq!(rename(&mut client, "w1", "0123456789abcdef", "n1").await["ok"], true, "a write of the socket");
    auth.auth().fail_next_user_change();
    system_sql(auth, sql, &root.id).await;
    auth.user_changes_settled().await;
    (token, client)
}

/// The first answer of a write frame on `client` that is not a commit (the commit of the actor's change reaches each
/// socket first).
async fn answer_of_a_write(client: &mut Client) -> Value {
    let row = json!({"id": ferrobase_data::test_id("n2"), "title": "a note"});
    let op = json!({"op": "insert", "collection": "demo/notes", "row": row});
    client.send(json!({"t": "write", "id": "w2", "key": "0123456789abcde0", "ops": [op]})).await;
    let mut frame = client.next().await;
    while frame["t"] == "commit" {
        frame = client.next().await;
    }
    frame
}

/// Final review of 1c, item 6 (spec 21): after a disable of the actor that the worker has not applied, the next frame
/// of the impersonation socket gets `session_ended` and the close 4003, and the write does not run.
#[tokio::test]
async fn a_socket_frame_after_the_actor_is_disabled_closes_with_4003() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (_, mut client) = acting_after_actor_change(&auth, "UPDATE users SET disabled = 1 WHERE id = ?1").await;
    let frame = answer_of_a_write(&mut client).await;
    assert_eq!((&frame["t"], &frame["code"]), (&json!("error"), &json!("session_ended")), "{frame}");
    assert_eq!(client.close_before_pong().await, Some(4003));
}

/// Final review of 1c, item 6 (spec 21): after the actor lost `superuser` (not applied by the worker), the next frame
/// of the impersonation socket gets `session_ended` and the close 4003, and the write does not run.
#[tokio::test]
async fn a_socket_frame_after_the_actor_is_no_superuser_closes_with_4003() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (_, mut client) = acting_after_actor_change(&auth, "UPDATE users SET superuser = 0 WHERE id = ?1").await;
    let frame = answer_of_a_write(&mut client).await;
    assert_eq!((&frame["t"], &frame["code"]), (&json!("error"), &json!("session_ended")), "{frame}");
    assert_eq!(client.close_before_pong().await, Some(4003));
}

/// Final review of 1c, item 6 (spec 21): a request with the impersonation token after a disable of the actor (not
/// applied by the worker) is `session_ended`.
#[tokio::test]
async fn a_request_after_the_actor_is_disabled_is_session_ended() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (token, _client) = acting_after_actor_change(&auth, "UPDATE users SET disabled = 1 WHERE id = ?1").await;
    let reply = me(&auth, &token).await;
    assert_eq!((reply.status, code(&reply).as_str()), (401, "session_ended"), "{reply:?}");
}

/// Final review of 1c, item 6 (spec 21): a request with the impersonation token after the actor lost `superuser` (not
/// applied by the worker) is `session_ended`.
#[tokio::test]
async fn a_request_after_the_actor_is_no_superuser_is_session_ended() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (token, _client) = acting_after_actor_change(&auth, "UPDATE users SET superuser = 0 WHERE id = ?1").await;
    let reply = me(&auth, &token).await;
    assert_eq!((reply.status, code(&reply).as_str()), (401, "session_ended"), "{reply:?}");
}

/// Final review of 1c, item 6 (spec 21): an impersonation session whose actor is not a superuser is refused at a
/// request and at `hello`.
#[tokio::test]
async fn a_session_whose_actor_is_no_superuser_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let target = auth.make_user("member").await;
    let not_a_superuser = auth.make_user("member").await;
    let forged = auth.impersonation_session(&target, &not_a_superuser).await;
    let reply = me(&auth, &forged.access_token).await;
    assert_eq!((reply.status, code(&reply).as_str()), (401, "session_ended"), "a request");
    let (_, refused) = auth.socket(&forged.access_token).await;
    assert_eq!(refused["code"], "session_ended", "hello: {refused}");
}

/// Spec 21 and 23: `impersonation.start` and `impersonation.stop` hold the actor, the target and the reason; the
/// target gets a notice mail that names the actor and the time; with `auth.impersonation.notice` off, no mail.
#[tokio::test]
async fn impersonation_events_and_notice() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let (signed, answer) = started(&auth, &root, &target).await;
    let session = answer["session"]["id"].as_str().expect("a session id").to_string();
    let start = auth.events().into_iter().find(|event| event.event == "impersonation.start").expect("the start event");
    assert_eq!((start.user.as_deref(), start.actor.as_deref()), (Some(target.id.as_str()), Some(root.id.as_str())), "{start:?}");
    assert_eq!(start.session.as_deref(), Some(session.as_str()));
    assert_eq!((&start.detail["actor"], &start.detail["target"]), (&json!(root.id), &json!(target.id)), "{start:?}");
    auth.auth().mails_settled().await;
    let mails = auth.mails().await;
    let notice = mails.iter().find(|mail| mail.kind == MailKind::ImpersonationNotice).expect("the notice mail");
    assert_eq!(notice.to, target.email);
    assert!(notice.text.contains(&root.email), "the actor: {}", notice.text);
    assert!(notice.text.contains("2023-11-14 22:13 UTC"), "the time: {}", notice.text);
    let out = auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204);
    let stop = auth.events().into_iter().find(|event| event.event == "impersonation.stop").expect("the stop event");
    assert_eq!((stop.user.as_deref(), stop.actor.as_deref()), (Some(target.id.as_str()), Some(root.id.as_str())), "{stop:?}");
    assert_eq!((&stop.detail["reason"], &stop.detail["target"]), (&json!("sign_out"), &json!(target.id)), "{stop:?}");

    let quiet = TestAuth::start(SettingsPatch::default().set("auth.impersonation.notice", "false")).await;
    let root = quiet.make_superuser().await;
    let target = quiet.make_user("member").await;
    started(&quiet, &root, &target).await;
    quiet.auth().mails_settled().await;
    assert!(quiet.mails().await.iter().all(|mail| mail.kind != MailKind::ImpersonationNotice), "no notice with the setting off");
}

/// Spec 29a "Signing key rotated": an impersonation token, signed before a rotation, works to the end of its session
/// (60 minutes), past the 10 minutes of a user's access token.
#[tokio::test]
async fn impersonation_token_survives_key_rotation_for_its_life() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let (_, answer) = started(&auth, &root, &target).await;
    let token = token_of(&answer);
    // The rotation comes 1 ms after the start (review 31, item 3): the retired key verifies 1 ms past the token's
    // `exp`, so the refusal at the end is the token's own expiry, not a key that stopped.
    auth.clock().advance(Duration::from_millis(1));
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate"})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
    auth.clock().advance(59 * MINUTE);
    let reply = me(&auth, &token).await;
    assert_eq!(reply.status, 200, "59 minutes after the start, after a rotation: {reply:?}");
    auth.clock().advance(MINUTE - Duration::from_millis(1));
    let reply = me(&auth, &token).await;
    assert_eq!((reply.status, code(&reply).as_str()), (401, "token_expired"), "{reply:?}");
}

/// Review 31, item 3: the retired key lives at least as long as the longest impersonation session that the settings
/// allow, so a token of such a session never outlives the key that signed it.
#[test]
fn the_retired_key_outlives_the_longest_impersonation() {
    let longest = i64::from(ferrobase_auth::settings::IMPERSONATION_MAX_MINUTES) * 60_000;
    assert!(ferrobase_auth::keys::RETIRED_LIFE_MS >= longest);
    let layers = ferrobase_config::Layers {
        flags: vec![
            ("http.publicUrl".into(), "https://app.example.test".into()),
            ("auth.impersonation.minutes".into(), (ferrobase_auth::settings::IMPERSONATION_MAX_MINUTES + 1).to_string()),
        ],
        ..Default::default()
    };
    let refused = ferrobase_auth::settings::AuthSettings::load(&layers, &ferrobase_auth::settings::AuthSettings::test_registry());
    assert!(refused.is_err(), "a cap above the retired key's life is refused");
}

/// Review 31, item 1 (probe P3): in a browser, R4 with the impersonation bearer also carries the superuser's refresh
/// cookie. It ends only the impersonation session: the cookie is not read and not cleared, and the superuser's
/// session goes on.
#[tokio::test]
async fn stop_in_a_browser_keeps_the_superusers_session() {
    use ferrobase_auth::test_support::TEST_PUBLIC_URL;
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let signed =
        auth.http().with_origin(TEST_PUBLIC_URL).post("/api/auth/sign-in", &json!({"name": root.email, "password": root.password})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    let cookie = signed.header("set-cookie").expect("a cookie").split(';').next().expect("the pair").to_string();
    let own = signed.json()["accessToken"].as_str().expect("accessToken").to_string();
    let started = impersonate(&auth, &own, &target.id).await;
    assert_eq!(started.status, 200, "{started:?}");
    let token = token_of(&started.json());
    let stop =
        auth.http().with_origin(TEST_PUBLIC_URL).with_cookie(&cookie).with_bearer(&token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(stop.status, 204, "{stop:?}");
    assert_eq!(stop.header("set-cookie"), None, "the superuser's cookie is not cleared");
    assert_eq!(me(&auth, &token).await.status, 401, "the impersonation ended");
    assert_eq!(me(&auth, &own).await.status, 200, "the superuser's session goes on");
    let refresh = auth.http().with_origin(TEST_PUBLIC_URL).with_cookie(&cookie).post("/api/auth/refresh", &json!({})).await;
    assert_eq!(refresh.status, 200, "the superuser's cookie still refreshes: {refresh:?}");
    // The positive control: R4 with the superuser's own bearer and the cookie ends the session and clears the cookie.
    let refresh_cookie = refresh.header("set-cookie").expect("a new cookie").split(';').next().expect("the pair").to_string();
    let own = refresh.json()["accessToken"].as_str().expect("accessToken").to_string();
    let out = auth
        .http()
        .with_origin(TEST_PUBLIC_URL)
        .with_cookie(&refresh_cookie)
        .with_bearer(&own)
        .post("/api/auth/sign-out", &json!({}))
        .await;
    assert_eq!(out.status, 204, "{out:?}");
    assert!(out.header("set-cookie").is_some(), "the own sign-out clears the cookie");
    assert_eq!(me(&auth, &own).await.status, 401);
}

/// Spec 21 and 22a: `ready.auth` of an impersonation session is `{kind: "impersonation", mfa: false}`, also for an
/// actor who proved a second factor; a rule on `session.kind` sees `impersonation` and `user.id` is the target's.
#[tokio::test]
async fn impersonation_session_values() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let (_, answer) = started(&auth, &root, &target).await;
    let token = token_of(&answer);
    let (_, ready) = auth.socket(&token).await;
    assert_eq!(ready["auth"], json!({"kind": "impersonation", "mfa": false, "scopes": null, "package": null, "reason": null}), "{ready}");
    assert_eq!(ready["user"]["id"], target.id.as_str());
    let identity = AuthAuthenticator::new(auth.auth().clone()).authenticate(&token).expect("the identity");
    let user = session_user(identity.user.id.clone(), identity.user.role.clone(), identity.kind, identity.mfa, None, None);
    let rule = |kind: &str| Expr::Eq(Box::new(Expr::Session(SessionField::Kind)), Box::new(Expr::Value(Scalar::Text(kind.into()))));
    assert!(rule("impersonation").eval(&Row::new(), &user), "a rule on session.kind sees impersonation");
    assert!(!rule("user").eval(&Row::new(), &user), "the positive control: not user");
    assert_eq!(user.id.as_str(), target.id, "user.id is the target's");
    let mark = identity.mark.expect("the commit mark of an impersonation identity");
    assert_eq!((mark.actor.as_str(), mark.user.as_str()), (root.id.as_str(), target.id.as_str()));
}
