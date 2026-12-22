//! Spec 6a and the security checklist "fail closed": a deleted user signs in on no path. One test for each path:
//! the password sign-in (R2), the email OTP (R22, R23), the reset by mail (R13), the provider sign-in (OIDC), Basic
//! auth (an app password and the account password), the refresh (R3) and the socket `hello`. Each test makes the user,
//! gets what the path needs before the delete, deletes the user with the control socket op `user.delete`, and then
//! tries the path. No test waits on real time: the server's clock is a `TestClock`.
use std::{collections::BTreeSet, net::IpAddr};

use ferrobase_auth::{
    app_passwords::BasicProtocol,
    basic::BasicRefusal,
    mail::MailKind,
    test_provider::{TEST_OAUTH_RETURN, TestProvider},
    test_support::{NewTestUser, Reply, SettingsPatch, TestAuth, TestUser},
};
use ferrobase_sync::{protocol::PROTOCOL_VERSION, test_support::Client};
use serde_json::{Value, json};

/// The status and the error code of `reply` (an empty code for an answer with none).
fn answer(reply: &Reply) -> (u16, String) {
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    (reply.status, body["error"]["code"].as_str().unwrap_or_default().to_string())
}

/// The count of the rows of `user` in the table of `sql`, which reads the user as `?1`.
fn count_of(auth: &TestAuth, sql: &'static str, user: &str) -> i64 {
    let user = user.to_string();
    auth.database().auth_read(move |conn| conn.query_row(sql, [user], |row| row.get(0))).expect("a count")
}

/// The count of the sessions of `user` that did not end.
fn live_sessions(auth: &TestAuth, user: &str) -> i64 {
    count_of(auth, "SELECT count(*) FROM _sessions WHERE user = ?1 AND ended_at IS NULL", user)
}

/// The delete of `user` by the control socket, and the end of the user-change work.
async fn delete(auth: &TestAuth, user: &TestUser) {
    let deleted = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": user.id}})).await;
    assert_eq!(deleted["ok"], true, "{deleted}");
    auth.user_changes_settled().await;
}

/// R2 with the old address and the old username of a deleted user, and the old password: each gives the answer of a
/// name that no user has (`invalid_credentials`), and no session. The twin: a live user signs in.
#[tokio::test]
async fn a_deleted_user_cannot_sign_in_with_a_password() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user_with(NewTestUser { username: Some("gone".into()), ..NewTestUser::default() }).await;
    let live = auth.make_user("member").await;
    delete(&auth, &user).await;
    let sign_in = |name: String, password: String| {
        let http = auth.http();
        async move { http.post("/api/auth/sign-in", &json!({"name": name, "password": password})).await }
    };
    let mut answers = BTreeSet::new();
    let names = [("address", user.email.clone()), ("username", "gone".to_string()), ("unknown", "nobody@example.test".to_string())];
    for (what, name) in names {
        answers.insert((what, answer(&sign_in(name, user.password.clone()).await)));
    }
    let refused = (401, "invalid_credentials".to_string());
    assert_eq!(answers, BTreeSet::from([("address", refused.clone()), ("username", refused.clone()), ("unknown", refused)]));
    assert_eq!(live_sessions(&auth, &user.id), 0);
    assert_eq!(sign_in(live.email.clone(), live.password.clone()).await.status, 200, "the twin");
}

/// R22 and R23: a code that went to the user before the delete does not sign in (the delete took the `_otp` row); a
/// request after the delete gets the answer of an unknown address, and no row and no mail.
#[tokio::test]
async fn a_deleted_user_cannot_sign_in_with_an_otp() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.otp.enabled", "true")).await;
    let user = auth.make_user("member").await;
    let requested = auth.http().post("/api/auth/otp/request", &json!({"email": user.email})).await;
    assert_eq!(requested.status, 200, "{requested:?}");
    let otp_id = requested.json()["otpId"].as_str().expect("an otpId").to_string();
    auth.auth().mails_settled().await;
    let mails = auth.mails().await;
    let mail = mails.iter().rev().find(|mail| mail.to == user.email && mail.kind == MailKind::Otp).expect("the OTP mail");
    let code: String = mail.text.split(|c: char| !c.is_ascii_digit()).find(|run| run.len() == 6).expect("the code").to_string();
    delete(&auth, &user).await;
    let verified = auth.http().post("/api/auth/otp/verify", &json!({"otpId": otp_id, "code": code})).await;
    assert_eq!(answer(&verified), (401, "invalid_code".to_string()), "{verified:?}");
    let sent = auth.mails().await.len();
    let again = auth.http().post("/api/auth/otp/request", &json!({"email": user.email})).await;
    let unknown = auth.http().post("/api/auth/otp/request", &json!({"email": "nobody@example.test"})).await;
    let form = |reply: &Reply| {
        let body = reply.json();
        (reply.status, body.as_object().map(|object| object.keys().cloned().collect::<BTreeSet<_>>()))
    };
    assert_eq!(form(&again), form(&unknown), "the answer of an unknown address");
    auth.auth().mails_settled().await;
    assert_eq!(auth.mails().await.len(), sent, "no mail");
    assert_eq!(count_of(&auth, "SELECT count(*) FROM _otp WHERE user = ?1", &user.id), 0);
    assert_eq!(live_sessions(&auth, &user.id), 0);
}

/// R13: a reset request with the old address of a deleted user gets the answer of an unknown address, and makes no
/// token and sends no mail.
#[tokio::test]
async fn a_deleted_user_gets_no_reset() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    delete(&auth, &user).await;
    let sent = auth.mails().await.len();
    let request = |email: String| {
        let http = auth.http();
        async move { http.post("/api/auth/password/reset/request", &json!({"email": email})).await }
    };
    let (gone, unknown) = (request(user.email.clone()).await, request("nobody@example.test".to_string()).await);
    assert_eq!((answer(&gone), gone.body.clone()), (answer(&unknown), unknown.body.clone()), "the answer of an unknown address");
    assert_eq!(gone.status, 202, "{gone:?}");
    auth.auth().mails_settled().await;
    assert_eq!(auth.mails().await.len(), sent, "no mail");
    assert_eq!(count_of(&auth, "SELECT count(*) FROM _auth_tokens WHERE user = ?1", &user.id), 0);
}

/// The provider sign-in: the identity of a deleted user went with the delete, so its next sign-in is
/// `identity_not_linked` and gives no session of the deleted user. The twin: before the delete, it signed the user in.
#[tokio::test]
async fn a_deleted_user_cannot_sign_in_with_a_provider() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)).await;
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    auth.oidc_provider(&provider, "test").await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    provider.set_person("gone-subject", json!({}));
    let linked = auth.oauth_run("test", "link", Some(&signed.access_token), json!({}), json!({})).await;
    assert_eq!(linked.status, 200, "{linked:?}");
    let twin = auth.oauth_run("test", "sign_in", None, json!({}), json!({})).await;
    assert_eq!((twin.status, twin.json()["user"]["id"].as_str()), (200, Some(user.id.as_str())), "the twin: {twin:?}");
    delete(&auth, &user).await;
    let refused = auth.oauth_run("test", "sign_in", None, json!({}), json!({})).await;
    assert_eq!(answer(&refused), (403, "identity_not_linked".to_string()), "{refused:?}");
    assert_eq!(live_sessions(&auth, &user.id), 0);
    assert_eq!(count_of(&auth, "SELECT count(*) FROM _oauth_identities WHERE user = ?1", &user.id), 0);
}

/// Basic auth (the DAV spec, section 8.1): the app password and the account password of a deleted user, with its old
/// address, are each `Invalid`. The twin: both passed before the delete.
#[tokio::test]
async fn a_deleted_user_fails_basic_auth() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let made = auth.http().with_bearer(&signed.access_token).post("/api/auth/app-passwords", &json!({"name": "a phone"})).await;
    assert_eq!(made.status, 200, "R54 answers 200 (status {})", made.status);
    let app_password = made.json()["password"].as_str().expect("the app password").to_string();
    let peer = IpAddr::from([198, 51, 100, 1]);
    let verify = |password: String| {
        let (service, name) = (auth.auth().clone(), user.email.clone());
        async move { service.verify_basic(&name, &password, BasicProtocol::Dav, peer).await.map(|_| ()) }
    };
    for (what, password) in [("app password", app_password.clone()), ("account password", user.password.clone())] {
        assert_eq!(verify(password).await, Ok(()), "the twin: {what}");
    }
    delete(&auth, &user).await;
    let mut answers = Vec::new();
    for (what, password) in [("app password", app_password), ("account password", user.password.clone())] {
        answers.push((what, verify(password).await));
    }
    let refused = Err(BasicRefusal::Invalid);
    assert_eq!(answers, [("app password", refused.clone()), ("account password", refused)]);
}

/// R3: the refresh token of a session of a deleted user is `invalid_refresh`. The twin: it refreshed before the
/// delete.
#[tokio::test]
async fn a_deleted_user_cannot_refresh() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let twin = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(twin.status, 200, "the twin: {twin:?}");
    let refresh_token = twin.json()["refreshToken"].as_str().expect("a refresh token").to_string();
    delete(&auth, &user).await;
    let refused = auth.http().post("/api/auth/refresh", &json!({"refreshToken": refresh_token})).await;
    assert_eq!(answer(&refused), (401, "invalid_refresh".to_string()), "{refused:?}");
    assert_eq!(live_sessions(&auth, &user.id), 0);
}

/// The socket `hello` with the access token of a deleted user: the refusal `session_ended` and the close 4003; the hub
/// holds no connection of the session. The twin: the same token opened a socket before the delete.
#[tokio::test]
async fn a_deleted_user_cannot_open_a_socket() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (twin, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "the twin: {ready}");
    drop(twin);
    delete(&auth, &user).await;
    let mut client = Client::connect_raw(auth.port()).await;
    client.send(json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": signed.access_token})).await;
    let refused = client.next_or_close().await.expect("a refusal");
    assert_eq!(refused["code"], "session_ended", "{refused}");
    assert_eq!(client.close_code().await, Some(4003));
    assert_eq!(auth.hub().session_connections(&signed.session), 0);
}
