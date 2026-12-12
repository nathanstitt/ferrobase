//! The mail flows (spec 15; plan Task 22): the URL templates of `auth.urls.*`, the password change (R12), the reset
//! (R13, R14, R45), the email verification (R15, R16) and the email change (R17, R18). A mail goes after the commit, in
//! a task of its own; a test waits for it with `TestAuth::mails`, which waits until each such task ended. No test waits
//! on real time: the server's clock is a `TestClock`.
use std::{
    io::Write,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use ferrobase_auth::{
    links::Template,
    mail::{Mail, MailKind},
    test_support::{NewTestUser, Reply, SettingsPatch, Signed, TestAuth, TestUser},
};
use ferrobase_data::{Clock as _, WriteError, test_id};
use serde_json::{Value, json};

const PUBLIC: &str = "https://app.example.test";

fn tinycld() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
}

/// TinyCld's settings with a URL template for each mail kind.
fn with_templates() -> SettingsPatch {
    tinycld()
        .set("auth.urls.reset", "https://app.example.test/reset#token={token}")
        .set("auth.urls.verify", "https://app.example.test/verify#token={token}")
        .set("auth.urls.emailChange", "https://app.example.test/email#token={token}")
        .set("auth.urls.invite", "https://app.example.test/invite#token={token}")
}

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

const NEW_PASSWORD: &str = "a new long password of the user";

/// The token with `prefix` in `text`: the prefix and the base64url characters after it.
fn token_in(text: &str, prefix: &str) -> String {
    let start = text.find(prefix).unwrap_or_else(|| panic!("no {prefix} token in {text:?}"));
    text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect()
}

/// The mails of `kind` to `to`, after each mail task ended.
async fn mails_to(auth: &TestAuth, to: &str, kind: MailKind) -> Vec<Mail> {
    auth.mails().await.into_iter().filter(|mail| mail.to == to && mail.kind == kind).collect()
}

/// The token of the last mail of `kind` to `to`.
async fn mailed_token(auth: &TestAuth, to: &str, kind: MailKind, prefix: &str) -> String {
    let mails = mails_to(auth, to, kind).await;
    let mail = mails.last().unwrap_or_else(|| panic!("no {kind:?} mail to {to}"));
    token_in(&mail.text, prefix)
}

async fn user_with_email(auth: &TestAuth, role: &str, email: &str) -> TestUser {
    auth.make_user_with(NewTestUser { role: role.into(), email: Some(email.into()), ..NewTestUser::default() }).await
}

async fn reset_request(auth: &TestAuth, email: &str) -> Reply {
    auth.http().post("/api/auth/password/reset/request", &json!({"email": email})).await
}

async fn reset_confirm(auth: &TestAuth, token: &str, password: &str) -> Reply {
    auth.http().post("/api/auth/password/reset/confirm", &json!({"token": token, "password": password})).await
}

async fn reset_link(auth: &TestAuth, bearer: &str, id: &str, body: &Value) -> Reply {
    auth.http().with_bearer(bearer).post(&format!("/api/auth/admin/users/{id}/password-reset"), body).await
}

async fn sign_in(auth: &TestAuth, name: &str, password: &str) -> Reply {
    auth.http().post("/api/auth/sign-in", &json!({"name": name, "password": password})).await
}

async fn refresh(auth: &TestAuth, signed: &Signed) -> Reply {
    auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await
}

async fn me(auth: &TestAuth, access: &str) -> Reply {
    auth.http().with_bearer(access).get("/api/auth/me").await
}

/// A new access token of `signed`'s session: the proof of the session does not change (spec 19.3).
async fn renewed(auth: &TestAuth, signed: &Signed) -> String {
    let reply = refresh(auth, signed).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()["accessToken"].as_str().expect("an access token").to_string()
}

fn count(auth: &TestAuth, sql: &'static str, user: &str) -> i64 {
    let user = user.to_string();
    auth.database().auth_read(move |conn| conn.query_row(sql, [user], |row| row.get(0))).expect("a read")
}

fn user_text(auth: &TestAuth, sql: &'static str, user: &str) -> Option<String> {
    let user = user.to_string();
    auth.database().auth_read(move |conn| conn.query_row(sql, [user], |row| row.get(0))).expect("a read")
}

/// A TOTP enrolment, a recovery code and a pending step of `user`, written in the auth scope.
async fn second_factor_rows(auth: &TestAuth, user: &str) {
    let (database, user, now) = (auth.database().clone(), user.to_string(), auth.clock().now_ms());
    tokio::task::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute(
                "INSERT INTO _totp (user, secret, last_step, confirmed_at) VALUES (?1, x'00', 0, ?2)",
                rusqlite::params![user, now],
            )?;
            tx.execute("INSERT INTO _recovery_codes (user, idx, hash, used_at) VALUES (?1, 0, 'phc', NULL)", [&user])?;
            tx.execute(
                "INSERT INTO _pending (hash, user, purpose, method, tries, secret, created_at, expires_at) \
                 VALUES (x'01', ?1, 'mfa_verify', 'password', 0, NULL, ?2, ?3)",
                rusqlite::params![user, now, now + 60_000],
            )?;
            Ok::<(), WriteError>(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the rows");
}

/// Spec 15.2: `{token}` after `#`; a mail template has the origin of the public URL; a native template has a
/// private-use scheme with a period. With a template the mail and the admin answer have the link; with none the mail
/// has the bare token and the admin answer has `link: null`.
#[tokio::test]
async fn templates() {
    let public = url::Url::parse(PUBLIC).expect("a URL");
    let template = Template::parse("https://app.example.test/reset#token={token}", &public, false).expect("a template");
    assert_eq!(template.fill("fb_reset_abc"), "https://app.example.test/reset#token=fb_reset_abc");
    for bad in [
        "https://app.example.test/reset?t={token}#x",
        "https://app.example.test/reset/{token}",
        "https://app.example.test/reset",
        "https://app.example.test/reset#a={token}&b={token}",
        "https://evil.example.test/reset#token={token}",
        "http://app.example.test/reset#token={token}",
        "https://app.example.test:8443/reset#token={token}",
        "com.example.app:/oauth#code={token}",
    ] {
        assert!(Template::parse(bad, &public, false).is_err(), "{bad} is refused");
    }
    let native = Template::parse("com.example.app:/oauth#code={token}", &public, true).expect("a native template");
    assert_eq!(native.fill("fb_code_x"), "com.example.app:/oauth#code=fb_code_x");
    for bad in ["myapp:/oauth#code={token}", "com.example.app:/oauth?c={token}"] {
        assert!(Template::parse(bad, &public, true).is_err(), "{bad} is refused");
    }
    // With the templates: the admin answer and the mail have the link.
    let auth = TestAuth::start(with_templates()).await;
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let member = auth.make_user("member").await;
    let reply = reset_link(&auth, &token, &member.id, &json!({"sendMail": true})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let reset = reply.json()["reset"].clone();
    let sent = reset["token"].as_str().expect("a token").to_string();
    assert!(sent.starts_with("fb_reset_"), "{reset}");
    let link = format!("{PUBLIC}/reset#token={sent}");
    assert_eq!(reset["link"], link.as_str());
    let mails = mails_to(&auth, &member.email, MailKind::Reset).await;
    assert_eq!(mails.len(), 1, "{mails:?}");
    assert_eq!(mails[0].link.as_deref(), Some(link.as_str()));
    assert!(mails[0].text.contains(&link), "the text has the link");
    // With no template: the bare token, and `link: null`.
    let plain = TestAuth::start(tinycld()).await;
    let root = plain.make_superuser().await;
    let token = plain.sign_in(&root).await.access_token;
    let member = plain.make_user("member").await;
    let reply = reset_link(&plain, &token, &member.id, &json!({"sendMail": true})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.json()["reset"]["link"], Value::Null);
    let sent = reply.json()["reset"]["token"].as_str().expect("a token").to_string();
    let mails = mails_to(&plain, &member.email, MailKind::Reset).await;
    assert_eq!(mails.len(), 1, "{mails:?}");
    assert_eq!(mails[0].link, None);
    assert!(mails[0].text.contains(&sent), "the text has the bare token");
}

/// Spec 28 `reset_request_answers_equal`: a known and an unknown address get equal answers; the answer comes before
/// the lookup (a held lookup does not hold the answer); the mail limit does not change the answer, and the 4th request
/// in an hour for one address sends no mail. Review Focus 2: an odd spelling of the address gets the mail.
#[tokio::test]
async fn reset_request_answers_equal() {
    let auth = TestAuth::start(tinycld()).await;
    let alice = user_with_email(&auth, "member", "alice@example.com").await;
    let bob = user_with_email(&auth, "member", "bob@example.com").await;
    let (reached, release) = auth.auth().hold_reset_lookup();
    let known = reset_request(&auth, &alice.email).await;
    // The answer is here while the lookup is held.
    assert_eq!(known.status, 202, "{known:?}");
    assert_eq!(known.json(), json!({}));
    tokio::task::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the lookup was reached");
    release.send(()).expect("the lookup waits");
    let unknown = reset_request(&auth, "nobody@example.com").await;
    assert_eq!((unknown.status, &unknown.body), (known.status, &known.body), "equal answers");
    assert_eq!(mails_to(&auth, &alice.email, MailKind::Reset).await.len(), 1);
    assert!(auth.mails().await.iter().all(|mail| mail.to != "nobody@example.com"));
    for n in 2..=4 {
        let reply = reset_request(&auth, &alice.email).await;
        assert_eq!((reply.status, &reply.body), (known.status, &known.body), "request {n}: the same answer");
    }
    assert_eq!(mails_to(&auth, &alice.email, MailKind::Reset).await.len(), 3, "the 4th request sends no mail");
    let odd = reset_request(&auth, " Ｂob@Example.COM ").await;
    assert_eq!((odd.status, &odd.body), (known.status, &known.body));
    let mails = mails_to(&auth, &bob.email, MailKind::Reset).await;
    assert_eq!(mails.len(), 1, "the odd spelling gets the mail");
    assert!(mails[0].text.contains("fb_reset_"));
}

/// Spec 28 `reset_effects` and 29a: R14 ends each session of the user (each socket closes with 4003) and each pending
/// step, keeps the TOTP enrolment and the recovery codes, signs nobody in, and sends a notice. No old session comes
/// back. The token works one time.
#[tokio::test]
async fn reset_effects() {
    let auth = TestAuth::start(tinycld()).await;
    let user = auth.make_user("member").await;
    let (a1, a2) = (auth.sign_in(&user).await, auth.sign_in(&user).await);
    let (mut c1, ready) = auth.socket(&a1.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let (mut c2, ready) = auth.socket(&a2.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    second_factor_rows(&auth, &user.id).await;
    assert_eq!(reset_request(&auth, &user.email).await.status, 202);
    let token = mailed_token(&auth, &user.email, MailKind::Reset, "fb_reset_").await;
    let reply = reset_confirm(&auth, &token, NEW_PASSWORD).await;
    assert_eq!(reply.status, 204, "{reply:?}");
    assert!(reply.body.is_empty(), "no session answer");
    auth.user_changes_settled().await;
    assert_eq!(c1.close_before_pong().await, Some(4003));
    assert_eq!(c2.close_before_pong().await, Some(4003));
    assert_eq!(count(&auth, "SELECT count(*) FROM _sessions WHERE user = ?1 AND ended_at IS NULL", &user.id), 0, "no live session");
    for signed in [&a1, &a2] {
        let again = refresh(&auth, signed).await;
        assert_eq!((again.status, code(&again).as_str()), (401, "invalid_refresh"), "{again:?}");
        let old = me(&auth, &signed.access_token).await;
        assert_eq!((old.status, code(&old).as_str()), (401, "session_ended"), "{old:?}");
    }
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1", &user.id), 1, "TOTP stays");
    assert_eq!(count(&auth, "SELECT count(*) FROM _recovery_codes WHERE user = ?1", &user.id), 1, "the codes stay");
    assert_eq!(count(&auth, "SELECT count(*) FROM _pending WHERE user = ?1", &user.id), 0, "the pending steps end");
    assert_eq!(mails_to(&auth, &user.email, MailKind::PasswordChanged).await.len(), 1, "the notice");
    assert!(auth.events().iter().any(|event| event.event == "password.reset" && event.user.as_deref() == Some(user.id.as_str())));
    assert_eq!(code(&sign_in(&auth, &user.email, &user.password).await), "invalid_credentials");
    assert_eq!(sign_in(&auth, &user.email, NEW_PASSWORD).await.status, 200);
    let used = reset_confirm(&auth, &token, "another new long password").await;
    assert_eq!((used.status, code(&used).as_str()), (400, "invalid_token"), "{used:?}");
}

/// Spec 15.4: R13 makes a token only for a user who exists, is not disabled, and has accepted the invite. The positive
/// control: an active user gets the mail.
#[tokio::test]
async fn reset_for_invited_or_disabled_user_sends_nothing() {
    let auth = TestAuth::start(tinycld()).await;
    let invited = auth
        .make_user_with(NewTestUser {
            role: "member".into(),
            email: Some("invited@example.test".into()),
            password: None,
            ..NewTestUser::default()
        })
        .await;
    let disabled = auth
        .make_user_with(NewTestUser {
            role: "member".into(),
            email: Some("disabled@example.test".into()),
            disabled: true,
            ..NewTestUser::default()
        })
        .await;
    let active = user_with_email(&auth, "member", "active@example.test").await;
    for user in [&invited, &disabled, &active] {
        assert_eq!(reset_request(&auth, &user.email).await.status, 202);
    }
    let mails = auth.mails().await;
    assert!(!mails.iter().any(|mail| mail.to == invited.email || mail.to == disabled.email), "{mails:?}");
    assert_eq!(mails_to(&auth, &active.email, MailKind::Reset).await.len(), 1);
    for user in [&invited, &disabled] {
        assert_eq!(count(&auth, "SELECT count(*) FROM _auth_tokens WHERE user = ?1 AND kind = 'reset'", &user.id), 0);
    }
}

/// Spec 13 and 29a, R12: it needs step-up; each other session of the user and each pending step ends, this session
/// stays; the user gets a notice. A weak password is refused.
#[tokio::test]
async fn password_change() {
    let auth = TestAuth::start(tinycld()).await;
    let user = auth.make_user("member").await;
    let (s1, s2) = (auth.sign_in(&user).await, auth.sign_in(&user).await);
    second_factor_rows(&auth, &user.id).await;
    let change = |access: String, password: &'static str| {
        let http = auth.http().with_bearer(&access);
        async move { http.post("/api/auth/password/change", &json!({"password": password})).await }
    };
    let weak = change(s1.access_token.clone(), "short").await;
    assert_eq!((weak.status, code(&weak).as_str()), (422, "weak_password"), "{weak:?}");
    let reply = change(s1.access_token.clone(), NEW_PASSWORD).await;
    assert_eq!(reply.status, 204, "{reply:?}");
    assert_eq!(me(&auth, &s1.access_token).await.status, 200, "this session stays");
    let other = me(&auth, &s2.access_token).await;
    assert_eq!((other.status, code(&other).as_str()), (401, "session_ended"), "{other:?}");
    assert_eq!(code(&refresh(&auth, &s2).await), "invalid_refresh");
    assert_eq!(count(&auth, "SELECT count(*) FROM _pending WHERE user = ?1", &user.id), 0, "the pending steps end");
    assert_eq!(mails_to(&auth, &user.email, MailKind::PasswordChanged).await.len(), 1, "the notice");
    assert!(auth.events().iter().any(|event| event.event == "password.changed" && event.user.as_deref() == Some(user.id.as_str())));
    assert_eq!(sign_in(&auth, &user.email, NEW_PASSWORD).await.status, 200);
    // Step-up: a proof older than 10 minutes is refused.
    auth.clock().advance(Duration::from_secs(11 * 60));
    let access = renewed(&auth, &s1).await;
    let late = change(access, "a third long password of the user").await;
    assert_eq!((late.status, code(&late).as_str()), (403, "reauth_required"), "{late:?}");
}

/// Spec 15.4 and 28, R45: a manager makes a reset link for a user below the own role, with step-up; a superuser target
/// needs a superuser; `sendTo` sends the mail elsewhere; the event `password.reset_link` names the actor.
#[tokio::test]
async fn manager_reset_link() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let root_token = auth.sign_in(&root).await.access_token;
    let other_root = auth.make_superuser().await;
    let owner = auth.make_user("owner").await;
    let owner_signed = auth.sign_in(&owner).await;
    let member = auth.make_user("member").await;
    let other_member = auth.make_user("member").await;
    let member_token = auth.sign_in(&other_member).await.access_token;
    let now = auth.clock().now_ms();
    let reply = reset_link(&auth, &owner_signed.access_token, &member.id, &json!({})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let reset = reply.json()["reset"].clone();
    assert_eq!(reset["expiresAt"], now + 30 * 60 * 1000);
    assert_eq!(reset["link"], Value::Null);
    assert!(mails_to(&auth, &member.email, MailKind::Reset).await.is_empty(), "no mail without sendMail");
    let reply =
        reset_link(&auth, &owner_signed.access_token, &member.id, &json!({"sendMail": true, "sendTo": "elsewhere@example.test"})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let sent = reply.json()["reset"]["token"].as_str().expect("a token").to_string();
    assert_eq!(mailed_token(&auth, "elsewhere@example.test", MailKind::Reset, "fb_reset_").await, sent);
    let events: Vec<_> = auth.events().into_iter().filter(|event| event.event == "password.reset_link").collect();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!((events[1].user.as_deref(), events[1].actor.as_deref()), (Some(member.id.as_str()), Some(owner.id.as_str())));
    assert_eq!(events[1].detail["sendTo"], "elsewhere@example.test");
    assert!(!format!("{events:?}").contains(&sent), "no token in the event");
    // The first token was replaced; the second works.
    let first = reset["token"].as_str().expect("a token");
    assert_eq!(code(&reset_confirm(&auth, first, NEW_PASSWORD).await), "invalid_token");
    assert_eq!(reset_confirm(&auth, &sent, NEW_PASSWORD).await.status, 204);
    // A superuser target needs a superuser; a member is no manager.
    let refused = reset_link(&auth, &owner_signed.access_token, &other_root.id, &json!({})).await;
    assert_eq!((refused.status, code(&refused).as_str()), (403, "forbidden"), "{refused:?}");
    assert_eq!(reset_link(&auth, &root_token, &other_root.id, &json!({})).await.status, 200);
    let refused = reset_link(&auth, &member_token, &owner.id, &json!({})).await;
    assert_eq!((refused.status, code(&refused).as_str()), (403, "forbidden"), "{refused:?}");
    // Step-up.
    auth.clock().advance(Duration::from_secs(11 * 60));
    let access = renewed(&auth, &owner_signed).await;
    let late = reset_link(&auth, &access, &member.id, &json!({})).await;
    assert_eq!((late.status, code(&late).as_str()), (403, "reauth_required"), "{late:?}");
}

/// Spec 15.4, R45 (the ruling after Task 22): only R20 makes an invited user active, so R45 refuses an invited user
/// with `conflict`, makes no token and sends no mail. The positive control: an active member gets the link.
#[tokio::test]
async fn manager_reset_link_refuses_an_invited_user() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    let invited = auth
        .make_user_with(NewTestUser {
            role: "member".into(),
            email: Some("invited@example.test".into()),
            password: None,
            ..NewTestUser::default()
        })
        .await;
    let refused = reset_link(&auth, &token, &invited.id, &json!({"sendMail": true})).await;
    assert_eq!(refused.status, 409, "{refused:?}");
    assert_eq!(code(&refused), "conflict");
    assert_eq!(count(&auth, "SELECT count(*) FROM _auth_tokens WHERE user = ?1 AND kind = 'reset'", &invited.id), 0, "no token");
    assert!(mails_to(&auth, &invited.email, MailKind::Reset).await.is_empty(), "no mail");
    assert!(!auth.events().iter().any(|event| event.event == "password.reset_link"), "no event");
    let member = auth.make_user("member").await;
    assert_eq!(reset_link(&auth, &token, &member.id, &json!({})).await.status, 200, "the positive control");
}

/// Spec 15.4 and 29a, R14 (the ruling after Task 22): a user who became disabled after the token was made gets
/// `user_disabled`. The check runs in the transaction before any write: the password stays, the token stays unused,
/// and no event is written. The positive control: after the user is enabled again, the same token works.
#[tokio::test]
async fn reset_confirm_refuses_a_disabled_user() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    let member = auth.make_user("member").await;
    let reply = reset_link(&auth, &token, &member.id, &json!({})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let reset = reply.json()["reset"]["token"].as_str().expect("a token").to_string();
    let patch = |disabled: bool| {
        let (http, path) = (auth.http().with_bearer(&token), format!("/api/auth/admin/users/{}", member.id));
        let body = serde_json::to_vec(&json!({"disabled": disabled})).expect("JSON");
        async move { http.send("PATCH", &path, Some("application/json"), body).await }
    };
    let disable = patch(true).await;
    assert_eq!(disable.status, 200, "{disable:?}");
    let before = user_text(&auth, "SELECT password FROM _credentials WHERE user = ?1", &member.id);
    let refused = reset_confirm(&auth, &reset, NEW_PASSWORD).await;
    assert_eq!(refused.status, 403, "{refused:?}");
    assert_eq!(code(&refused), "user_disabled");
    assert_eq!(user_text(&auth, "SELECT password FROM _credentials WHERE user = ?1", &member.id), before, "the password stays");
    assert_eq!(count(&auth, "SELECT count(*) FROM _auth_tokens WHERE user = ?1 AND kind = 'reset'", &member.id), 1, "the token stays");
    assert!(!auth.events().iter().any(|event| event.event == "password.reset"), "no event");
    assert!(mails_to(&auth, &member.email, MailKind::PasswordChanged).await.is_empty(), "no notice");
    let enable = patch(false).await;
    assert_eq!(enable.status, 200, "{enable:?}");
    assert_eq!(reset_confirm(&auth, &reset, NEW_PASSWORD).await.status, 204, "the positive control");
}

/// Spec 15.1 (the ruling after Task 22): a mail that the mailer refuses is one warning line with the kind of the mail,
/// and no address, token or text; the caller gets the normal answer and the flow's rows commit. The positive control:
/// the same flow with a working mailer writes no such line.
#[tokio::test]
async fn a_failed_mail_is_one_warning() {
    let log = log();
    let auth = TestAuth::start(tinycld()).await;
    let user = user_with_email(&auth, "member", "failing.mail@example.test").await;
    let signed = auth.sign_in(&user).await;
    let bearer = auth.http().with_bearer(&signed.access_token);
    let lines = || {
        let text = String::from_utf8_lossy(&log.lock().unwrap_or_else(std::sync::PoisonError::into_inner)).to_string();
        text.lines().filter(|line| line.contains("a mail was not sent")).map(str::to_string).collect::<Vec<_>>()
    };
    assert_eq!(bearer.post("/api/auth/email/verify/request", &json!({})).await.status, 202);
    assert_eq!(mails_to(&auth, &user.email, MailKind::Verify).await.len(), 1, "the mailer works");
    assert!(lines().is_empty(), "no warning while the mailer works: {:?}", lines());
    auth.fail_mails(true);
    let reply = bearer.post("/api/auth/email/verify/request", &json!({})).await;
    assert_eq!((reply.status, reply.json()), (202, json!({})), "no error for the caller: {reply:?}");
    assert_eq!(mails_to(&auth, &user.email, MailKind::Verify).await.len(), 1, "the mail did not go");
    assert_eq!(count(&auth, "SELECT count(*) FROM _auth_tokens WHERE user = ?1 AND kind = 'verify'", &user.id), 1, "the token commits");
    let warned = lines();
    assert_eq!(warned.len(), 1, "one warning: {warned:?}");
    assert!(warned[0].contains("WARN") && warned[0].contains("Verify"), "the level and the kind: {}", warned[0]);
    assert!(!warned[0].contains(&user.email) && !warned[0].contains("fb_verify_"), "no address and no token: {}", warned[0]);
}

/// Spec 15.4, R15 and R16: the token goes to the user's address; R16 sets `email_verified`, one time.
#[tokio::test]
async fn email_verify() {
    let auth = TestAuth::start(tinycld()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let reply = auth.http().with_bearer(&signed.access_token).post("/api/auth/email/verify/request", &json!({})).await;
    assert_eq!((reply.status, reply.json()), (202, json!({})), "{reply:?}");
    let token = mailed_token(&auth, &user.email, MailKind::Verify, "fb_verify_").await;
    let wrong = auth.http().post("/api/auth/email/verify/confirm", &json!({"token": "fb_verify_wrong"})).await;
    assert_eq!((wrong.status, code(&wrong).as_str()), (400, "invalid_token"), "{wrong:?}");
    let reply = auth.http().post("/api/auth/email/verify/confirm", &json!({"token": token})).await;
    assert_eq!(reply.status, 204, "{reply:?}");
    assert_eq!(me(&auth, &signed.access_token).await.json()["user"]["emailVerified"], true);
    assert!(auth.events().iter().any(|event| event.event == "email.verified" && event.user.as_deref() == Some(user.id.as_str())));
    let again = auth.http().post("/api/auth/email/verify/confirm", &json!({"token": token})).await;
    assert_eq!((again.status, code(&again).as_str()), (400, "invalid_token"), "{again:?}");
}

/// Spec 15.4, R17 and R18: step-up; the link goes to the new address and a notice to the old one at once; the old
/// address signs in until R18; R18 changes `_credentials` and `users` and keeps the sessions; an address that was taken
/// in the meantime is `invalid_token`; R17 for a taken address is 202, with a mail that says that an account exists.
#[tokio::test]
async fn email_change() {
    let auth = TestAuth::start(tinycld()).await;
    let user = user_with_email(&auth, "member", "alice@example.test").await;
    let taken = user_with_email(&auth, "member", "taken@example.test").await;
    let signed = auth.sign_in(&user).await;
    let request = |access: String, email: &'static str| {
        let http = auth.http().with_bearer(&access);
        async move { http.post("/api/auth/email/change/request", &json!({"email": email})).await }
    };
    let confirm = |token: String| {
        let http = auth.http();
        async move { http.post("/api/auth/email/change/confirm", &json!({"token": token})).await }
    };
    let bad = request(signed.access_token.clone(), "not an address").await;
    assert_eq!((bad.status, code(&bad).as_str()), (422, "invalid_email"), "{bad:?}");
    let reply = request(signed.access_token.clone(), "new@example.test").await;
    assert_eq!((reply.status, reply.json()), (202, json!({})), "{reply:?}");
    let token = mailed_token(&auth, "new@example.test", MailKind::EmailChange, "fb_email_").await;
    let notices = mails_to(&auth, &user.email, MailKind::EmailChangeNotice).await;
    assert_eq!(notices.len(), 1, "the notice to the old address");
    assert!(!notices[0].text.contains("fb_email_"), "the notice has no token");
    let requested = auth.events().into_iter().find(|event| event.event == "email.change_requested").expect("the event");
    assert_eq!(
        (requested.detail["old"].as_str(), requested.detail["new"].as_str()),
        (Some("alice@example.test"), Some("new@example.test"))
    );
    // Until R18 the old address signs in.
    assert_eq!(sign_in(&auth, &user.email, &user.password).await.status, 200);
    assert_eq!(code(&sign_in(&auth, "new@example.test", &user.password).await), "invalid_credentials");
    let reply = confirm(token.clone()).await;
    assert_eq!(reply.status, 204, "{reply:?}");
    assert_eq!(user_text(&auth, "SELECT email FROM users WHERE id = ?1", &user.id).as_deref(), Some("new@example.test"));
    assert_eq!(user_text(&auth, "SELECT email FROM _credentials WHERE user = ?1", &user.id).as_deref(), Some("new@example.test"));
    let now = me(&auth, &signed.access_token).await;
    assert_eq!(now.status, 200, "the sessions stay: {now:?}");
    assert_eq!(now.json()["user"]["emailVerified"], true);
    assert_eq!(sign_in(&auth, "new@example.test", &user.password).await.status, 200);
    assert_eq!(code(&sign_in(&auth, &user.email, &user.password).await), "invalid_credentials");
    assert!(auth.events().iter().any(|event| event.event == "email.changed"));
    assert_eq!(code(&confirm(token).await), "invalid_token", "one use");
    // An address that was taken in the meantime.
    assert_eq!(request(signed.access_token.clone(), "later@example.test").await.status, 202);
    let token = mailed_token(&auth, "later@example.test", MailKind::EmailChange, "fb_email_").await;
    user_with_email(&auth, "member", "later@example.test").await;
    let refused = confirm(token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (400, "invalid_token"), "{refused:?}");
    assert_eq!(user_text(&auth, "SELECT email FROM users WHERE id = ?1", &user.id).as_deref(), Some("new@example.test"));
    // A taken address: 202, and the mail to it says that an account exists, with no token.
    let reply = request(signed.access_token.clone(), "taken@example.test").await;
    assert_eq!((reply.status, reply.json()), (202, json!({})), "{reply:?}");
    let to_taken = auth.mails().await.into_iter().filter(|mail| mail.to == taken.email).collect::<Vec<_>>();
    assert_eq!(to_taken.len(), 1, "{to_taken:?}");
    assert_eq!(to_taken[0].kind, MailKind::EmailInUse);
    assert!(!to_taken[0].text.contains("fb_email_"));
    // Step-up.
    auth.clock().advance(Duration::from_secs(11 * 60));
    let access = renewed(&auth, &signed).await;
    let late = request(access, "late@example.test").await;
    assert_eq!((late.status, code(&late).as_str()), (403, "reauth_required"), "{late:?}");
}

/// Spec 16.1 and question 5: R20 sets `email_verified` only when the invite was mailed to the user's own address. The
/// mail of a template has the link.
#[tokio::test]
async fn invite_by_mail_proves_the_address() {
    let auth = TestAuth::start(with_templates()).await;
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    let admin = auth.http().with_bearer(&token);
    let invite = |name: &str, send_mail: bool| json!({"id": test_id(name), "email": format!("{name}@example.test"), "role": "member", "sendMail": send_mail});
    let accept = |invite_token: String| {
        let http = auth.http();
        async move {
            let reply = http
                .post("/api/auth/invite/accept", &json!({"token": invite_token, "name": "N", "password": "a long password of a user"}))
                .await;
            assert_eq!(reply.status, 200, "{reply:?}");
            reply.json()["user"]["emailVerified"].clone()
        }
    };
    let reply = admin.post("/api/auth/admin/users", &invite("mailed", true)).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let answer = reply.json()["invite"].clone();
    let link = format!("{PUBLIC}/invite#token={}", answer["token"].as_str().expect("a token"));
    assert_eq!(answer["link"], link.as_str());
    let mails = mails_to(&auth, "mailed@example.test", MailKind::Invite).await;
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].link.as_deref(), Some(link.as_str()));
    assert_eq!(accept(answer["token"].as_str().expect("a token").to_string()).await, true);
    let reply = admin.post("/api/auth/admin/users", &invite("silent", false)).await;
    assert_eq!(accept(reply.json()["invite"]["token"].as_str().expect("a token").to_string()).await, false);
    for (name, body, verified) in
        [("elsewhere", json!({"sendMail": true, "sendTo": "other@example.test"}), false), ("again", json!({"sendMail": true}), true)]
    {
        assert_eq!(admin.post("/api/auth/admin/users", &invite(name, false)).await.status, 200);
        let reply = admin.post(&format!("/api/auth/admin/users/{}/invite", test_id(name)), &body).await;
        assert_eq!(reply.status, 200, "{reply:?}");
        let invite_token = reply.json()["invite"]["token"].as_str().expect("a token").to_string();
        assert_eq!(accept(invite_token).await, verified, "{name}");
    }
}

/// Spec 14.2 class M on R15, R17, R40, R41 and R45: the 4th request in an hour for one address is 429. The positive
/// controls: another address passes. Each group starts a new window of the client address (30 in 15 minutes).
#[tokio::test]
async fn mail_class_m() {
    let auth = TestAuth::start(tinycld()).await;
    let next_window = || auth.clock().advance(Duration::from_secs(15 * 60));
    let limited = |reply: &Reply, what: &str| assert_eq!((reply.status, code(reply).as_str()), (429, "rate_limited"), "{what}: {reply:?}");
    // R15: the user's address.
    let user = auth.make_user("member").await;
    let other = auth.make_user("member").await;
    let token = auth.sign_in(&user).await.access_token;
    for _ in 0..3 {
        assert_eq!(auth.http().with_bearer(&token).post("/api/auth/email/verify/request", &json!({})).await.status, 202);
    }
    limited(&auth.http().with_bearer(&token).post("/api/auth/email/verify/request", &json!({})).await, "R15");
    let other_token = auth.sign_in(&other).await.access_token;
    assert_eq!(auth.http().with_bearer(&other_token).post("/api/auth/email/verify/request", &json!({})).await.status, 202);
    // R17: the new address.
    next_window();
    let token = auth.sign_in(&user).await.access_token;
    let change = |email: &'static str| {
        let http = auth.http().with_bearer(&token);
        async move { http.post("/api/auth/email/change/request", &json!({"email": email})).await }
    };
    for _ in 0..3 {
        assert_eq!(change("same@example.test").await.status, 202);
    }
    limited(&change("same@example.test").await, "R17");
    assert_eq!(change("fresh@example.test").await.status, 202);
    // R40 and R41: the address of the invited user.
    next_window();
    let owner = auth.make_user("owner").await;
    let admin = auth.http().with_bearer(&auth.sign_in(&owner).await.access_token);
    let create = |id: &str, email: &str| json!({"id": test_id(id), "email": email, "role": "member"});
    assert_eq!(admin.post("/api/auth/admin/users", &create("m40a", "m40@example.test")).await.status, 200);
    for id in ["m40b", "m40c"] {
        assert_eq!(admin.post("/api/auth/admin/users", &create(id, "m40@example.test")).await.status, 409);
    }
    limited(&admin.post("/api/auth/admin/users", &create("m40d", "m40@example.test")).await, "R40");
    assert_eq!(admin.post("/api/auth/admin/users", &create("m41", "m41@example.test")).await.status, 200);
    let again = format!("/api/auth/admin/users/{}/invite", test_id("m41"));
    for _ in 0..2 {
        assert_eq!(admin.post(&again, &json!({})).await.status, 200);
    }
    limited(&admin.post(&again, &json!({})).await, "R41");
    // R45: `sendTo`, else the user's address.
    next_window();
    let admin = auth.http().with_bearer(&auth.sign_in(&owner).await.access_token);
    let target = auth.make_user("member").await;
    let path = format!("/api/auth/admin/users/{}/password-reset", target.id);
    for _ in 0..3 {
        assert_eq!(admin.post(&path, &json!({})).await.status, 200);
    }
    limited(&admin.post(&path, &json!({})).await, "R45");
    assert_eq!(admin.post(&path, &json!({"sendMail": true, "sendTo": "else@example.test"})).await.status, 200);
}

/// The log output of this test process: a `tracing` subscriber that keeps each line, set once for the process.
fn log() -> Arc<Mutex<Vec<u8>>> {
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let kept: Arc<Mutex<Vec<u8>>> = Arc::default();
        let writer = kept.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Kept(writer.clone()))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one subscriber for the process");
        kept
    })
    .clone()
}

/// A writer into the kept log.
struct Kept(Arc<Mutex<Vec<u8>>>);

impl Write for Kept {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Spec 28 `no_secret_in_logs`, the mail part: the marked passwords and each mail token are in no log line, no row of
/// `_auth_events` and no answer body (but the answer of R45, which holds its token).
#[tokio::test]
async fn no_secret_in_logs_of_the_mail_flows() {
    let log = log();
    let auth = TestAuth::start(tinycld()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let bearer = auth.http().with_bearer(&signed.access_token);
    let (marked_change, marked_reset) = ("MARKpw-change-7c6b5a4d3e2f", "MARKpw-reset-1a2b3c4d5e6f");
    let mut bodies: Vec<Vec<u8>> = Vec::new();
    let mut secrets = vec![marked_change.to_string(), marked_reset.to_string(), signed.access_token.clone(), signed.refresh_token.clone()];
    bodies.push(bearer.post("/api/auth/email/verify/request", &json!({})).await.body);
    let verify = mailed_token(&auth, &user.email, MailKind::Verify, "fb_verify_").await;
    bodies.push(auth.http().post("/api/auth/email/verify/confirm", &json!({"token": verify})).await.body);
    bodies.push(bearer.post("/api/auth/email/change/request", &json!({"email": "marked.new@example.test"})).await.body);
    let change = mailed_token(&auth, "marked.new@example.test", MailKind::EmailChange, "fb_email_").await;
    bodies.push(auth.http().post("/api/auth/email/change/confirm", &json!({"token": change})).await.body);
    bodies.push(bearer.post("/api/auth/password/change", &json!({"password": marked_change})).await.body);
    bodies.push(reset_request(&auth, "marked.new@example.test").await.body);
    let reset = mailed_token(&auth, "marked.new@example.test", MailKind::Reset, "fb_reset_").await;
    bodies.push(reset_confirm(&auth, &reset, marked_reset).await.body);
    bodies.push(reset_confirm(&auth, &reset, marked_reset).await.body);
    let root = auth.make_superuser().await;
    let root_token = auth.sign_in(&root).await.access_token;
    let link = reset_link(&auth, &root_token, &user.id, &json!({})).await;
    secrets.extend([verify, change, reset, link.json()["reset"]["token"].as_str().expect("a token").to_string()]);
    let rows: Vec<String> = auth.events().iter().map(|event| format!("{event:?}")).collect();
    assert!(rows.iter().any(|row| row.contains("password.reset")), "the flows wrote their events");
    let logged = String::from_utf8_lossy(&log.lock().unwrap_or_else(std::sync::PoisonError::into_inner)).to_string();
    assert!(!logged.is_empty(), "the log output was captured");
    for secret in &secrets {
        assert!(secret.len() > 10, "{secret}");
        assert!(!logged.contains(secret.as_str()), "a secret in the log");
        for row in &rows {
            assert!(!row.contains(secret.as_str()), "a secret in an event row: {row}");
        }
        for body in &bodies {
            assert!(!String::from_utf8_lossy(body).contains(secret.as_str()), "a secret in an answer body");
        }
    }
}
