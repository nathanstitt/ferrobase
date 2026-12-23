//! The mail flows (spec 15; plan Task 22): the URL templates of `auth.urls.*`, the password change (R12), the reset
//! (R13, R14, R45), the email verification (R15, R16) and the email change (R17, R18). A mail goes after the commit, in
//! a task of its own; a test waits for it with `TestAuth::mails`, which waits until each such task ended. No test waits
//! on real time: the server's clock is a `TestClock`.
use std::time::Duration;

use ferrobase_auth::{
    Actor,
    links::Template,
    mail::{DropReason, DroppedMail, MAIL_QUEUE, MAIL_WORKERS, Mail, MailKind},
    test_support::{NewTestUser, Reply, SettingsPatch, Signed, TestAuth, TestUser},
};
use ferrobase_data::{Clock as _, WriteError, test_id};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

use crate::log_lines::test_log;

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
    ferrobase_spawn::spawn_blocking(move || {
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
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the lookup was reached");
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

/// A reset (R14) deletes the push devices of the user, and no other user's: a phone that an intruder registered gets no
/// more titles after the owner takes the account back.
#[tokio::test]
async fn reset_deletes_the_push_devices() {
    let auth = TestAuth::start(tinycld()).await;
    let (user, other) = (auth.make_user("member").await, auth.make_user("member").await);
    for (person, token) in [(&user, "tok-user"), (&other, "tok-other")] {
        let device = ferrobase_auth::push_devices::NewPushDevice {
            platform: "android".into(),
            token: token.into(),
            bundle: "org.example.app".into(),
            environment: "production".into(),
        };
        auth.auth().push_device_register(&person.id, device, None).expect("a device");
    }
    let devices = |id: &str| auth.auth().push_devices(id).expect("the devices").len();
    assert_eq!((devices(&user.id), devices(&other.id)), (1, 1));
    assert_eq!(reset_request(&auth, &user.email).await.status, 202);
    let token = mailed_token(&auth, &user.email, MailKind::Reset, "fb_reset_").await;
    assert_eq!(reset_confirm(&auth, &token, NEW_PASSWORD).await.status, 204);
    assert_eq!((devices(&user.id), devices(&other.id)), (0, 1));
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
    // The rows above are an enrolment, so a step route of s1 needs a proof of both factors (review 26, item 1): s1
    // gets one, as R8 with a TOTP code would make it.
    let session = s1.session.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE _sessions SET mfa_at = proved_at WHERE id = ?1", [session])?;
            Ok::<(), WriteError>(())
        })
        .expect("the proof of s1");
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

/// A row of `_auth_tokens`: the hash, kind, user, `sent_to`, `new_email`, `created_by`, `created_at`, `expires_at`.
type RawToken = (Vec<u8>, String, String, String, Option<String>, Option<String>, i64, i64);

/// The rows of `_auth_tokens` of `user` of the kind `kind`.
fn token_rows(auth: &TestAuth, user: &str, kind: &str) -> Vec<RawToken> {
    let (user, kind) = (user.to_string(), kind.to_string());
    auth.database()
        .auth_read(move |conn| {
            conn.prepare(
                "SELECT hash, kind, user, sent_to, new_email, created_by, created_at, expires_at FROM _auth_tokens \
                 WHERE user = ?1 AND kind = ?2",
            )?
            .query_map([user, kind], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("a read")
}

/// Writes `rows` back into `_auth_tokens`: it stands for a token that a change deleted after a route read it, and
/// before the route's own write (a race that no request can force).
async fn put_token_rows(auth: &TestAuth, rows: Vec<RawToken>) {
    assert!(!rows.is_empty(), "rows to put back");
    let database = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            for (hash, kind, user, sent_to, new_email, created_by, created_at, expires_at) in &rows {
                tx.execute(
                    "INSERT INTO _auth_tokens (hash, kind, user, sent_to, new_email, created_by, created_at, expires_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    rusqlite::params![hash, kind, user, sent_to, new_email, created_by, created_at, expires_at],
                )?;
            }
            Ok::<(), WriteError>(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the rows");
}

/// R43 `disabled` of `user` by the bearer `token`.
async fn set_disabled(auth: &TestAuth, token: &str, user: &str, disabled: bool) {
    let body = serde_json::to_vec(&json!({"disabled": disabled})).expect("JSON");
    let reply =
        auth.http().with_bearer(token).send("PATCH", &format!("/api/auth/admin/users/{user}"), Some("application/json"), body).await;
    assert_eq!(reply.status, 200, "{reply:?}");
}

/// The open mail tokens of `user`.
fn open_tokens(auth: &TestAuth, user: &str) -> i64 {
    count(auth, "SELECT count(*) FROM _auth_tokens WHERE user = ?1", user)
}

/// Spec 15.4 and 29a, R14 (the rulings after Task 22 and of review 22, item 1): a disable deletes the reset token. When
/// the token is still there (a disable after R14 read it), R14 refuses the disabled user with `user_disabled` in its
/// transaction before any write: the password stays, the token stays unused, and no event is written. The positive
/// control: after the user is enabled again, the same token works.
#[tokio::test]
async fn reset_confirm_refuses_a_disabled_user() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    let member = auth.make_user("member").await;
    let reply = reset_link(&auth, &token, &member.id, &json!({})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let reset = reply.json()["reset"]["token"].as_str().expect("a token").to_string();
    let rows = token_rows(&auth, &member.id, "reset");
    set_disabled(&auth, &token, &member.id, true).await;
    assert_eq!(open_tokens(&auth, &member.id), 0, "the disable deletes the token");
    let gone = reset_confirm(&auth, &reset, NEW_PASSWORD).await;
    assert_eq!((gone.status, code(&gone).as_str()), (400, "invalid_token"), "{gone:?}");
    put_token_rows(&auth, rows.clone()).await;
    let before = user_text(&auth, "SELECT password FROM _credentials WHERE user = ?1", &member.id);
    let refused = reset_confirm(&auth, &reset, NEW_PASSWORD).await;
    assert_eq!(refused.status, 403, "{refused:?}");
    assert_eq!(code(&refused), "user_disabled");
    assert_eq!(user_text(&auth, "SELECT password FROM _credentials WHERE user = ?1", &member.id), before, "the password stays");
    assert_eq!(count(&auth, "SELECT count(*) FROM _auth_tokens WHERE user = ?1 AND kind = 'reset'", &member.id), 1, "the token stays");
    assert!(!auth.events().iter().any(|event| event.event == "password.reset"), "no event");
    assert!(mails_to(&auth, &member.email, MailKind::PasswordChanged).await.is_empty(), "no notice");
    set_disabled(&auth, &token, &member.id, false).await;
    assert_eq!(reset_confirm(&auth, &reset, NEW_PASSWORD).await.status, 204, "the positive control");
}

/// Review 22, item 1: R18 refuses a disabled user in its transaction (`user_disabled`), with no change. The positive
/// control: after the user is enabled again, the same token works.
#[tokio::test]
async fn email_change_confirm_refuses_a_disabled_user() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    let member = user_with_email(&auth, "member", "before@example.test").await;
    let signed = auth.sign_in(&member).await;
    let bearer = auth.http().with_bearer(&signed.access_token);
    assert_eq!(bearer.post("/api/auth/email/change/request", &json!({"email": "after@example.test"})).await.status, 202);
    let change = mailed_token(&auth, "after@example.test", MailKind::EmailChange, "fb_email_").await;
    let rows = token_rows(&auth, &member.id, "email_change");
    set_disabled(&auth, &token, &member.id, true).await;
    assert_eq!(open_tokens(&auth, &member.id), 0, "the disable deletes the token");
    put_token_rows(&auth, rows).await;
    let confirm = |token: String| {
        let http = auth.http();
        async move { http.post("/api/auth/email/change/confirm", &json!({"token": token})).await }
    };
    let refused = confirm(change.clone()).await;
    assert_eq!(refused.status, 403, "{refused:?}");
    assert_eq!(code(&refused), "user_disabled");
    assert_eq!(user_text(&auth, "SELECT email FROM users WHERE id = ?1", &member.id).as_deref(), Some("before@example.test"));
    assert_eq!(open_tokens(&auth, &member.id), 1, "the token stays");
    set_disabled(&auth, &token, &member.id, false).await;
    assert_eq!(confirm(change).await.status, 204, "the positive control");
}

/// Review 22, item 1 (the reviewer's probe P7): a thief with a session starts an email change; the owner resets the
/// password; the thief's R18 is then `invalid_token`, and the address stays the owner's.
#[tokio::test]
async fn email_change_dies_at_a_password_reset() {
    let auth = TestAuth::start(tinycld()).await;
    let user = user_with_email(&auth, "member", "victim@example.test").await;
    let thief = auth.sign_in(&user).await;
    let bearer = auth.http().with_bearer(&thief.access_token);
    assert_eq!(bearer.post("/api/auth/email/change/request", &json!({"email": "thief@example.test"})).await.status, 202);
    let change = mailed_token(&auth, "thief@example.test", MailKind::EmailChange, "fb_email_").await;
    assert_eq!(reset_request(&auth, &user.email).await.status, 202);
    let reset = mailed_token(&auth, &user.email, MailKind::Reset, "fb_reset_").await;
    assert_eq!(reset_confirm(&auth, &reset, NEW_PASSWORD).await.status, 204);
    let refused = auth.http().post("/api/auth/email/change/confirm", &json!({"token": change})).await;
    assert_eq!(refused.status, 400, "{refused:?}");
    assert_eq!(code(&refused), "invalid_token");
    assert_eq!(user_text(&auth, "SELECT email FROM users WHERE id = ?1", &user.id).as_deref(), Some("victim@example.test"));
}

/// Review 22, item 1: each event that changes the trust in an account deletes each open mail token of the user (reset,
/// verify, email change, invite): R12, R14, a disable, R5, the CLI's password set, R45 (which keeps only its own new
/// token), R18, (review 23, item 1) R47, the CLI's end-sessions, an R43 role change, a superuser removal and R10, and
/// (plan Correction 29) the MFA reset: R46 and the CLI's reset-mfa.
/// The positive control: the three tokens are there before each event.
#[tokio::test]
async fn trust_changes_end_open_mail_tokens() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    // Another superuser, so that the superuser removal is not refused as the last one. It also removes `superuser` by
    // R43 (review 24, item 5).
    let root = auth.make_superuser().await;
    let cli = Actor::Cli { uid: 0 };
    let events = [
        "R12",
        "R14",
        "disable",
        "R5",
        "set-password",
        "R45",
        "R18",
        "R47",
        "end-sessions",
        "role",
        "set-role",
        "superuser-off",
        "R43-superuser-off",
        "R10",
        "R46",
        "reset-mfa",
    ];
    for (n, event) in events.iter().enumerate() {
        // Class M counts 30 requests of one client address in 15 minutes: each round starts in a new window, with a new
        // access token of the owner.
        auth.clock().advance(Duration::from_secs(16 * 60));
        let owner_token = auth.sign_in(&owner).await.access_token;
        let user = user_with_email(&auth, "member", &format!("trust{n}@example.test")).await;
        if *event == "superuser-off" || *event == "R43-superuser-off" {
            let granted = ferrobase_auth::ops::user_set_superuser(auth.auth(), &cli, &user.id, true);
            assert!(granted.is_ok(), "{granted:?}");
        }
        let signed = auth.sign_in(&user).await;
        let bearer = auth.http().with_bearer(&signed.access_token);
        assert_eq!(bearer.post("/api/auth/email/verify/request", &json!({})).await.status, 202);
        assert_eq!(bearer.post("/api/auth/email/change/request", &json!({"email": format!("moved{n}@example.test")})).await.status, 202);
        assert_eq!(reset_request(&auth, &user.email).await.status, 202);
        let reset = mailed_token(&auth, &user.email, MailKind::Reset, "fb_reset_").await;
        let change = mailed_token(&auth, &format!("moved{n}@example.test"), MailKind::EmailChange, "fb_email_").await;
        assert_eq!(open_tokens(&auth, &user.id), 3, "{event}: the three tokens");
        let left = match *event {
            "R12" => {
                assert_eq!(bearer.post("/api/auth/password/change", &json!({"password": NEW_PASSWORD})).await.status, 204);
                0
            }
            "R14" => {
                assert_eq!(reset_confirm(&auth, &reset, NEW_PASSWORD).await.status, 204);
                0
            }
            "disable" => {
                set_disabled(&auth, &owner_token, &user.id, true).await;
                0
            }
            "R5" => {
                assert_eq!(bearer.post("/api/auth/sign-out-all", &json!({})).await.status, 204);
                0
            }
            "set-password" => {
                let ended = ferrobase_auth::ops::user_set_password(auth.auth(), &Actor::Cli { uid: 0 }, &user.id, NEW_PASSWORD).await;
                assert!(ended.is_ok(), "{ended:?}");
                0
            }
            "R45" => {
                assert_eq!(reset_link(&auth, &owner_token, &user.id, &json!({})).await.status, 200);
                assert_eq!(token_rows(&auth, &user.id, "reset").len(), 1, "R45's own token");
                // Review 23, item 0: R45 is an admin act for a user who may have lost the account, so a pending email
                // change of a thief goes.
                assert_eq!(token_rows(&auth, &user.id, "email_change").len(), 0, "R45 deletes the email change");
                1
            }
            "R18" => {
                assert_eq!(auth.http().post("/api/auth/email/change/confirm", &json!({"token": change})).await.status, 204);
                0
            }
            "R47" => {
                let ended =
                    auth.http().with_bearer(&owner_token).post(&format!("/api/auth/admin/users/{}/sign-out", user.id), &json!({})).await;
                assert_eq!(ended.status, 204, "{ended:?}");
                0
            }
            "end-sessions" => {
                let ended = ferrobase_auth::ops::user_end_sessions(auth.auth(), &cli, &user.id);
                assert!(ended.is_ok(), "{ended:?}");
                0
            }
            "role" => {
                let body = serde_json::to_vec(&json!({"role": "guest"})).expect("JSON");
                let path = format!("/api/auth/admin/users/{}", user.id);
                let changed = auth.http().with_bearer(&owner_token).send("PATCH", &path, Some("application/json"), body).await;
                assert_eq!(changed.status, 200, "{changed:?}");
                0
            }
            "set-role" => {
                let changed = ferrobase_auth::ops::user_set_role(auth.auth(), &cli, &user.id, "guest");
                assert!(changed.is_ok(), "{changed:?}");
                0
            }
            "superuser-off" => {
                let removed = ferrobase_auth::ops::user_set_superuser(auth.auth(), &cli, &user.id, false);
                assert!(removed.is_ok(), "{removed:?}");
                0
            }
            "R43-superuser-off" => {
                let root_token = auth.sign_in(&root).await.access_token;
                let body = serde_json::to_vec(&json!({"superuser": false})).expect("JSON");
                let path = format!("/api/auth/admin/users/{}", user.id);
                let changed = auth.http().with_bearer(&root_token).send("PATCH", &path, Some("application/json"), body).await;
                assert_eq!(changed.status, 200, "{changed:?}");
                0
            }
            "R46" => {
                let path = format!("/api/auth/admin/users/{}/mfa-reset", user.id);
                let reset = auth.http().with_bearer(&owner_token).post(&path, &json!({})).await;
                assert_eq!(reset.status, 204, "{reset:?}");
                0
            }
            "reset-mfa" => {
                let ended = ferrobase_auth::ops::user_reset_mfa(auth.auth(), &cli, &user.id);
                assert!(ended.is_ok(), "{ended:?}");
                0
            }
            _ => {
                let path = format!("/api/auth/sessions/{}", signed.session);
                let ended = bearer.send("DELETE", &path, Some("application/json"), b"{}".to_vec()).await;
                assert_eq!(ended.status, 204, "{ended:?}");
                0
            }
        };
        // A change of role or the loss of `superuser` deletes the tokens in its commit (its trigger).
        assert_eq!(open_tokens(&auth, &user.id), left, "{event}: the open tokens after it");
    }
    // An invite token goes with a disable too.
    let owner_token = auth.sign_in(&owner).await.access_token;
    let id = test_id("trustinvited");
    let body = json!({"id": id, "email": "trust.invited@example.test", "role": "member"});
    let invited = auth.http().with_bearer(&owner_token).post("/api/auth/admin/users", &body).await;
    assert_eq!(invited.status, 200, "{invited:?}");
    assert_eq!(open_tokens(&auth, &id), 1, "the invite token");
    set_disabled(&auth, &owner_token, &id, true).await;
    assert_eq!(open_tokens(&auth, &id), 0, "the disable deletes the invite token");
}

/// Follow-up of item 5 of the final review of 1c: R43 and set-role delete the mail tokens and the OTP code in their own
/// transaction, so there is no window on the route path. The worker's effect of the change fails one time here (a test
/// hook): a reset token sent right after the change is still refused, and the OTP code is gone.
#[tokio::test]
async fn a_token_after_a_role_change_by_r43_or_set_role_is_refused_before_the_worker() {
    let auth = TestAuth::start(tinycld().set("auth.otp.enabled", "true")).await;
    let owner = auth.make_user("owner").await;
    let owner_token = auth.sign_in(&owner).await.access_token;
    let cli = Actor::Cli { uid: 0 };
    for (n, path) in ["R43", "set-role"].into_iter().enumerate() {
        let user = user_with_email(&auth, "member", &format!("window{n}@example.test")).await;
        assert_eq!(reset_request(&auth, &user.email).await.status, 202, "{path}");
        let reset = mailed_token(&auth, &user.email, MailKind::Reset, "fb_reset_").await;
        let otp = auth.http().post("/api/auth/otp/request", &json!({"email": user.email})).await;
        assert_eq!(otp.status, 200, "{path}: {otp:?}");
        assert_eq!(mails_to(&auth, &user.email, MailKind::Otp).await.len(), 1, "{path}: the OTP mail");
        auth.auth().fail_next_user_change();
        if path == "R43" {
            let body = serde_json::to_vec(&json!({"role": "guest"})).expect("JSON");
            let route = format!("/api/auth/admin/users/{}", user.id);
            let changed = auth.http().with_bearer(&owner_token).send("PATCH", &route, Some("application/json"), body).await;
            assert_eq!(changed.status, 200, "{changed:?}");
        } else {
            let changed = ferrobase_auth::ops::user_set_role(auth.auth(), &cli, &user.id, "guest");
            assert!(changed.is_ok(), "{changed:?}");
        }
        auth.user_changes_settled().await;
        let refused = reset_confirm(&auth, &reset, NEW_PASSWORD).await;
        let found =
            serde_json::from_slice::<Value>(&refused.body).unwrap_or(Value::Null)["error"]["code"].as_str().unwrap_or_default().to_string();
        assert_eq!((refused.status, found.as_str()), (400, "invalid_token"), "{path}: a reset token right after the role change");
        assert_eq!(count(&auth, "SELECT count(*) FROM _otp WHERE user = ?1", &user.id), 0, "{path}: the OTP code");
    }
}

/// Final review of 1c, item 5: a change of role on each path (R43, the CLI's set-role, a system write with no auth
/// function, raw SQL of server code) deletes the open mail tokens and the live OTP code of the user in the commit of the
/// change: the trigger of the role does it, so a caller reads the effect after its own write. The test reads them while
/// the user-change worker is held at the effect of the change. The positive control: the reset token and the OTP code
/// are there before each change.
#[tokio::test]
async fn each_role_change_path_ends_mail_tokens_and_the_otp_code() {
    let auth = TestAuth::start(tinycld().set("auth.otp.enabled", "true")).await;
    let owner = auth.make_user("owner").await;
    let owner_token = auth.sign_in(&owner).await.access_token;
    let cli = Actor::Cli { uid: 0 };
    let left = |user: &TestUser| (open_tokens(&auth, &user.id), count(&auth, "SELECT count(*) FROM _otp WHERE user = ?1", &user.id));
    for (n, path) in ["R43", "set-role", "system write", "raw SQL"].into_iter().enumerate() {
        let user = user_with_email(&auth, "member", &format!("role{n}@example.test")).await;
        let link = auth.auth().password_reset_link(&cli, &user.id, ferrobase_auth::invite::SendMail::default());
        assert!(link.is_ok(), "{path}: {link:?}");
        let otp = auth.http().post("/api/auth/otp/request", &json!({"email": user.email})).await;
        assert_eq!(otp.status, 200, "{path}: {otp:?}");
        // The code is stored by a task after the answer, which ends before its mail goes.
        assert_eq!(mails_to(&auth, &user.email, MailKind::Otp).await.len(), 1, "{path}: the OTP mail");
        assert_eq!(left(&user), (1, 1), "{path}: the reset token and the OTP code");
        let (reached, release) = auth.auth().hold_user_change_end();
        match path {
            "R43" => {
                let body = serde_json::to_vec(&json!({"role": "guest"})).expect("JSON");
                let path = format!("/api/auth/admin/users/{}", user.id);
                let changed = auth.http().with_bearer(&owner_token).send("PATCH", &path, Some("application/json"), body).await;
                assert_eq!(changed.status, 200, "{changed:?}");
            }
            "set-role" => {
                let changed = ferrobase_auth::ops::user_set_role(auth.auth(), &cli, &user.id, "guest");
                assert!(changed.is_ok(), "{changed:?}");
            }
            "system write" => {
                let (database, id) = (auth.database().clone(), user.id.clone());
                ferrobase_spawn::spawn_blocking(move || {
                    database.system_write(Vec::new(), move |tx| {
                        tx.execute("UPDATE users SET role = 'guest' WHERE id = ?1", [&id])?;
                        Ok::<(), WriteError>(())
                    })
                })
                .await
                .expect("the write ends")
                .expect("the system write");
            }
            _ => {
                let (database, id) = (auth.database().clone(), user.id.clone());
                let origin = ferrobase_data::Origin::new(String::new(), None);
                let params = [ferrobase_data::SqlValue::Text(id)];
                ferrobase_spawn::spawn_blocking(move || database.sql(origin, "UPDATE users SET role = 'guest' WHERE id = ?", &params))
                    .await
                    .expect("the statement ends")
                    .expect("the raw statement");
            }
        }
        let held = ferrobase_spawn::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends");
        assert!(held.is_ok(), "{path}: the worker reached the hold");
        assert_eq!(left(&user), (0, 0), "{path} left the mail tokens or the OTP code of a user whose role changed");
        release.send(()).expect("the release");
        auth.user_changes_settled().await;
    }
}

/// The loss of `superuser` by a system write with no auth function deletes the open mail tokens and the live OTP code
/// of the user in the commit of the write (the trigger of the flag), read while the user-change worker is held at the
/// effect of the change. The positive control: they are there before the write.
#[tokio::test]
async fn a_superuser_removal_by_a_system_write_ends_mail_tokens_and_the_otp_code_in_its_commit() {
    let auth = TestAuth::start(tinycld().set("auth.otp.enabled", "true")).await;
    auth.make_superuser().await;
    let new =
        NewTestUser { role: "member".into(), email: Some("super.lost@example.test".into()), superuser: true, ..NewTestUser::default() };
    let user = auth.make_user_with(new).await;
    let cli = Actor::Cli { uid: 0 };
    let link = auth.auth().password_reset_link(&cli, &user.id, ferrobase_auth::invite::SendMail::default());
    assert!(link.is_ok(), "{link:?}");
    let otp = auth.http().post("/api/auth/otp/request", &json!({"email": user.email})).await;
    assert_eq!(otp.status, 200, "{otp:?}");
    assert_eq!(mails_to(&auth, &user.email, MailKind::Otp).await.len(), 1, "the OTP mail");
    let left = || (open_tokens(&auth, &user.id), count(&auth, "SELECT count(*) FROM _otp WHERE user = ?1", &user.id));
    assert_eq!(left(), (1, 1), "the reset token and the OTP code");
    let (reached, release) = auth.auth().hold_user_change_end();
    let (database, id) = (auth.database().clone(), user.id.clone());
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET superuser = 0 WHERE id = ?1", [&id])?;
            Ok::<(), WriteError>(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the system write");
    let held = ferrobase_spawn::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends");
    assert!(held.is_ok(), "the worker reached the hold");
    assert_eq!(left(), (0, 0), "the loss of superuser left the mail tokens or the OTP code");
    release.send(()).expect("the release");
    auth.user_changes_settled().await;
}

/// Review 23, item 1 (probe P8a): a thief starts an email change (R17); the owner's manager ends the user's sessions
/// (R47); the thief's R18 is then `invalid_token` and the address stays. The control: an R17 after R47 confirms.
#[tokio::test]
async fn email_change_dies_at_an_admin_sign_out() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let owner_token = auth.sign_in(&owner).await.access_token;
    let user = user_with_email(&auth, "member", "held@example.test").await;
    let thief = auth.http().with_bearer(&auth.sign_in(&user).await.access_token);
    assert_eq!(thief.post("/api/auth/email/change/request", &json!({"email": "thief@example.test"})).await.status, 202);
    let change = mailed_token(&auth, "thief@example.test", MailKind::EmailChange, "fb_email_").await;
    let ended = auth.http().with_bearer(&owner_token).post(&format!("/api/auth/admin/users/{}/sign-out", user.id), &json!({})).await;
    assert_eq!(ended.status, 204, "{ended:?}");
    let refused = auth.http().post("/api/auth/email/change/confirm", &json!({"token": change})).await;
    assert_eq!((refused.status, code(&refused).as_str()), (400, "invalid_token"), "{refused:?}");
    assert_eq!(user_text(&auth, "SELECT email FROM users WHERE id = ?1", &user.id).as_deref(), Some("held@example.test"));
    let owner_again = auth.http().with_bearer(&auth.sign_in(&user).await.access_token);
    assert_eq!(owner_again.post("/api/auth/email/change/request", &json!({"email": "moved.held@example.test"})).await.status, 202);
    let fresh = mailed_token(&auth, "moved.held@example.test", MailKind::EmailChange, "fb_email_").await;
    assert_eq!(auth.http().post("/api/auth/email/change/confirm", &json!({"token": fresh})).await.status, 204, "the control");
}

/// Review 22, item 2: R14 compares the address of an R13 token with the user's address now, as R16 does: a reset token
/// of an old address fails after an email change. The positive control: a token of the new address works.
#[tokio::test]
async fn reset_token_of_an_old_address_fails() {
    let auth = TestAuth::start(tinycld()).await;
    let user = user_with_email(&auth, "member", "old.address@example.test").await;
    assert_eq!(reset_request(&auth, &user.email).await.status, 202);
    let old_reset = mailed_token(&auth, &user.email, MailKind::Reset, "fb_reset_").await;
    let rows = token_rows(&auth, &user.id, "reset");
    let signed = auth.sign_in(&user).await;
    let bearer = auth.http().with_bearer(&signed.access_token);
    assert_eq!(bearer.post("/api/auth/email/change/request", &json!({"email": "new.address@example.test"})).await.status, 202);
    let change = mailed_token(&auth, "new.address@example.test", MailKind::EmailChange, "fb_email_").await;
    assert_eq!(auth.http().post("/api/auth/email/change/confirm", &json!({"token": change})).await.status, 204);
    // R18 deleted the open tokens; the row comes back to prove the address check of R14 alone.
    if token_rows(&auth, &user.id, "reset").is_empty() {
        put_token_rows(&auth, rows).await;
    }
    let refused = reset_confirm(&auth, &old_reset, NEW_PASSWORD).await;
    assert_eq!(refused.status, 400, "{refused:?}");
    assert_eq!(code(&refused), "invalid_token");
    assert_eq!(reset_request(&auth, "new.address@example.test").await.status, 202);
    let new_reset = mailed_token(&auth, "new.address@example.test", MailKind::Reset, "fb_reset_").await;
    assert_eq!(reset_confirm(&auth, &new_reset, NEW_PASSWORD).await.status, 204, "the positive control");
}

/// Review 22, item 4: the mails go through a queue with a fixed number of workers and a cap. With each worker held by a
/// mailer that hangs and the queue full, one more mail is dropped with the event `mail.dropped` (its kind, no address),
/// and the caller does not wait. After the release, each queued mail goes.
#[tokio::test]
async fn a_hanging_mailer_fills_a_capped_queue() {
    let auth = TestAuth::start(tinycld()).await;
    let hold = auth.hold_mails();
    for n in 0..MAIL_WORKERS {
        auth.auth().send_test_mail(&format!("worker{n}@example.test"));
    }
    let reached = hold.reached;
    let reached = ferrobase_spawn::spawn_blocking(move || {
        for _ in 0..MAIL_WORKERS {
            reached.recv().expect("a worker reached the mailer");
        }
        reached
    })
    .await
    .expect("the wait ends");
    for n in 0..MAIL_QUEUE {
        auth.auth().send_test_mail(&format!("queued{n}@example.test"));
    }
    assert!(!auth.events().iter().any(|event| event.event == "mail.dropped"), "no drop below the cap");
    auth.auth().send_test_mail("over@example.test");
    // The event of a drop is written on the blocking pool, not on the caller's thread (review 23, item 2).
    auth.mail_events_settled().await;
    let dropped: Vec<_> = auth.events().into_iter().filter(|event| event.event == "mail.dropped").collect();
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0].detail["kind"], "password_changed");
    assert!(!format!("{dropped:?}").contains("over@example.test"), "no address in the event");
    drop(hold.release);
    drop(reached);
    auth.mails().await;
    // The capture file has each mail (the memory keeps the last 100 only).
    let captured = std::fs::read_to_string(auth.data_dir().join(ferrobase_auth::mail::CAPTURE_FILE)).expect("the capture file");
    assert_eq!(captured.lines().count(), MAIL_WORKERS + MAIL_QUEUE, "each queued mail went");
    assert!(!captured.contains("over@example.test"), "the dropped mail did not go");
}

/// Plan test-e2e, Task 5c (fix round 1, item 1): with the queue full, the mailer gets a note of each mail that the queue
/// refused, with its target and kind and the reason `queue_full`: a mail of `send_mail` and the job of R13. Below the
/// cap there is no note (the control).
#[tokio::test]
async fn a_full_queue_notes_each_refused_mail_with_its_target() {
    let auth = TestAuth::start(tinycld()).await;
    let hold = auth.hold_mails();
    for n in 0..MAIL_WORKERS {
        auth.auth().send_test_mail(&format!("worker{n}@example.test"));
    }
    let reached = hold.reached;
    let reached = ferrobase_spawn::spawn_blocking(move || {
        for _ in 0..MAIL_WORKERS {
            reached.recv().expect("a worker reached the mailer");
        }
        reached
    })
    .await
    .expect("the wait ends");
    for n in 0..MAIL_QUEUE {
        auth.auth().send_test_mail(&format!("queued{n}@example.test"));
    }
    assert_eq!(auth.dropped_mails(), Vec::new(), "no note below the cap");
    // The note has the normal form of the address (fix round 2, item 6).
    auth.auth().send_test_mail("Over@Example.test");
    assert_eq!(reset_request(&auth, "Full@Example.test").await.status, 202);
    let full = |to: &str, kind| DroppedMail { to: Some(to.to_string()), kind, reason: DropReason::QueueFull };
    assert_eq!(
        auth.dropped_mails(),
        vec![full("over@example.test", MailKind::PasswordChanged), full("full@example.test", MailKind::Reset)]
    );
    drop(hold.release);
    drop(reached);
    auth.mails().await;
    auth.mail_events_settled().await;
}

/// Plan test-e2e, Task 5c (fix round 1, item 3): R13 for text that is no address, and R15 of a user with no address,
/// send no mail; each gives a note with no target and the reason `unknown_target`. The control: R15 of a user with an
/// address sends its mail and gives no note.
#[tokio::test]
async fn a_request_with_no_valid_target_notes_a_dropped_mail() {
    let auth = TestAuth::start(tinycld()).await;
    assert_eq!(reset_request(&auth, "not an address").await.status, 202);
    auth.mails().await;
    let none = |kind| DroppedMail { to: None, kind, reason: DropReason::UnknownTarget };
    assert_eq!(auth.dropped_mails(), vec![none(MailKind::Reset)]);
    let user = auth.make_user("member").await;
    let token = auth.sign_in(&user).await.access_token;
    let verify = |token: String| {
        let auth = &auth;
        async move { auth.http().with_bearer(&token).post("/api/auth/email/verify/request", &json!({})).await.status }
    };
    assert_eq!(verify(token.clone()).await, 202);
    assert_eq!(mails_to(&auth, &user.email, MailKind::Verify).await.len(), 1, "the control: the mail went");
    assert_eq!(auth.dropped_mails(), vec![none(MailKind::Reset)], "the control: no note");
    remove_address(&auth, &user.id);
    assert_eq!(verify(token).await, 202);
    auth.mails().await;
    assert_eq!(auth.dropped_mails(), vec![none(MailKind::Reset), none(MailKind::Verify)]);
}

/// Sets the address of the user `id` to NULL, with a write of the test.
fn remove_address(auth: &TestAuth, id: &str) {
    let id = id.to_string();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET email = NULL WHERE id = ?1", [&id])?;
            Ok::<(), WriteError>(())
        })
        .expect("the address is gone");
}

/// Plan test-e2e, Task 5c (fix round 2, item 1): R45 with `sendMail` and no `sendTo` for a user with no address sends
/// no mail and gives a note with no target and the reason `unknown_target`. The controls: with `sendTo` the mail goes,
/// and with no `sendMail` there is no note.
#[tokio::test]
async fn a_manager_reset_for_a_user_with_no_address_notes_a_dropped_mail() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    let member = auth.make_user("member").await;
    remove_address(&auth, &member.id);
    let reply = reset_link(&auth, &token, &member.id, &json!({"sendMail": true, "sendTo": "elsewhere@example.test"})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(mails_to(&auth, "elsewhere@example.test", MailKind::Reset).await.len(), 1, "the control: the mail went");
    assert_eq!(reset_link(&auth, &token, &member.id, &json!({})).await.status, 200);
    auth.mails().await;
    assert_eq!(auth.dropped_mails(), Vec::new(), "the controls: no note");
    let reply = reset_link(&auth, &token, &member.id, &json!({"sendMail": true})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    auth.mails().await;
    assert_eq!(auth.dropped_mails(), vec![DroppedMail { to: None, kind: MailKind::Reset, reason: DropReason::UnknownTarget }]);
}

/// Plan test-e2e, Task 5c (fix round 2, item 4): a storage error in the job of R13 sends no mail and gives a note with
/// the target and the reason `failed`. The control: before the fault the mail goes and there is no note.
#[tokio::test]
async fn a_reset_that_fails_in_its_job_notes_a_failed_mail() {
    let auth = TestAuth::start(tinycld()).await;
    let user = auth.make_user("member").await;
    assert_eq!(reset_request(&auth, &user.email).await.status, 202);
    assert_eq!(mails_to(&auth, &user.email, MailKind::Reset).await.len(), 1, "the control: the mail went");
    assert_eq!(auth.dropped_mails(), Vec::new(), "the control: no note");
    auth.database()
        .system_write(Vec::new(), |tx| {
            tx.execute_batch("CREATE TRIGGER test_no_token BEFORE INSERT ON _auth_tokens BEGIN SELECT RAISE(ABORT, 'test'); END")
                .map_err(WriteError::from)
        })
        .expect("the trigger");
    assert_eq!(reset_request(&auth, &user.email).await.status, 202);
    assert_eq!(mails_to(&auth, &user.email, MailKind::Reset).await.len(), 1, "no second mail");
    assert_eq!(auth.dropped_mails(), vec![DroppedMail { to: Some(user.email.clone()), kind: MailKind::Reset, reason: DropReason::Failed }]);
}

/// Review 22, item 4: at shutdown each queued mail is logged as dropped, and a mail after it is dropped. The mails that
/// the workers hold still go.
#[tokio::test]
async fn queued_mails_are_dropped_at_shutdown() {
    let log = test_log("mail_flows::queued_mails_are_dropped_at_shutdown");
    let auth = TestAuth::start(tinycld()).await;
    let hold = auth.hold_mails();
    for n in 0..MAIL_WORKERS {
        auth.auth().send_test_mail(&format!("held{n}@example.test"));
    }
    let reached = hold.reached;
    let reached = ferrobase_spawn::spawn_blocking(move || {
        for _ in 0..MAIL_WORKERS {
            reached.recv().expect("a worker reached the mailer");
        }
        reached
    })
    .await
    .expect("the wait ends");
    for n in 0..3 {
        auth.auth().send_test_mail(&format!("waiting{n}@example.test"));
    }
    let lines = || {
        let text = log.text();
        text.lines().filter(|line| line.contains("a mail was dropped at shutdown")).count()
    };
    let before = lines();
    assert_eq!(auth.auth().close_mail(), 3, "the three queued mails");
    assert!(lines() >= before + 3, "a line for each");
    auth.auth().send_test_mail("late@example.test");
    drop(hold.release);
    drop(reached);
    let mails = auth.mails().await;
    assert_eq!(mails.len(), MAIL_WORKERS, "the held mails went: {mails:?}");
}

/// Review 23, item 2 (probe P9): R13 checks class M before it queues its job, so a flood of throttled requests takes no
/// place in the queue: with each worker held, 150 requests for one address (3 pass class M) drop no job, and a mail
/// after them is queued, not dropped. The control: the requests still answer 202.
#[tokio::test]
async fn throttled_resets_take_no_queue_place() {
    let auth = TestAuth::start(tinycld()).await;
    let hold = auth.hold_mails();
    for n in 0..MAIL_WORKERS {
        auth.auth().send_test_mail(&format!("worker{n}@example.test"));
    }
    let reached = hold.reached;
    let reached = ferrobase_spawn::spawn_blocking(move || {
        for _ in 0..MAIL_WORKERS {
            reached.recv().expect("a worker reached the mailer");
        }
        reached
    })
    .await
    .expect("the wait ends");
    for _ in 0..(MAIL_QUEUE + 50) {
        assert_eq!(reset_request(&auth, "nobody@example.test").await.status, 202);
    }
    auth.auth().send_test_mail("legit@example.test");
    auth.mail_events_settled().await;
    let dropped: Vec<_> = auth.events().into_iter().filter(|event| event.event == "mail.dropped").collect();
    assert!(dropped.is_empty(), "{} jobs were dropped", dropped.len());
    drop(hold.release);
    drop(reached);
    let mails = auth.mails().await;
    assert!(mails.iter().any(|mail| mail.to == "legit@example.test"), "the mail after the flood went");
}

/// Review 23, item 3: a mail job that panics writes the event `mail.failed` with its kind. The worker goes on: a mail
/// after it goes (the control).
#[tokio::test]
async fn a_panicking_mail_job_is_a_failure() {
    let auth = TestAuth::start(tinycld()).await;
    auth.auth().queue_panicking_mail_job();
    auth.auth().send_test_mail("after.panic@example.test");
    let mails = auth.mails().await;
    let failed: Vec<_> = auth.events().into_iter().filter(|event| event.event == "mail.failed").collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].detail["kind"], "password_changed");
    assert!(mails.iter().any(|mail| mail.to == "after.panic@example.test"), "the worker goes on");
}

/// Spec 15.1 (the ruling after Task 22): a mail that the mailer refuses is one warning line with the kind of the mail,
/// and no address, token or text; the caller gets the normal answer and the flow's rows commit. The positive control:
/// the same flow with a working mailer writes no such line.
#[tokio::test]
async fn a_failed_mail_is_one_warning() {
    let log = test_log("mail_flows::a_failed_mail_is_one_warning");
    let auth = TestAuth::start(tinycld()).await;
    let user = user_with_email(&auth, "member", "failing.mail@example.test").await;
    let signed = auth.sign_in(&user).await;
    let bearer = auth.http().with_bearer(&signed.access_token);
    let lines = || {
        let text = log.text();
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
    assert!(warned[0].contains("WARN") && warned[0].contains("verify"), "the level and the kind: {}", warned[0]);
    assert!(warned[0].contains("transport=\"capture\""), "the transport: {}", warned[0]);
    assert!(!warned[0].contains(&user.email) && !warned[0].contains("fb_verify_"), "no address and no token: {}", warned[0]);
    // Review 22, item 4: the failure is also the event `mail.failed`, with the kind and no address.
    let failed: Vec<_> = auth.events().into_iter().filter(|event| event.event == "mail.failed").collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].detail["kind"], "verify");
    assert!(!format!("{failed:?}").contains(&user.email), "no address in the event");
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
    let sender_refuses = request(signed.access_token.clone(), "josé@example.test").await;
    assert_eq!((sender_refuses.status, code(&sender_refuses).as_str()), (422, "invalid_email"), "{sender_refuses:?}");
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
    // Review 22, item 8: the old address gets a notice that the change is done, with no token.
    let done = mails_to(&auth, &user.email, MailKind::EmailChanged).await;
    assert_eq!(done.len(), 1, "the notice of the change to the old address");
    assert!(!done[0].text.contains("fb_"), "the notice has no token");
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
    let invite = |name: &str, send_mail: bool| {
        let email = format!("{name}@example.test");
        json!({"id": test_id(name), "email": email, "role": "member", "sendMail": send_mail})
    };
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

/// Spec 28 `no_secret_in_logs`, the mail part: the marked passwords and each mail token are in no log line, no row of
/// `_auth_events` and no answer body (but the answer of R45, which holds its token).
#[tokio::test]
async fn no_secret_in_logs_of_the_mail_flows() {
    let log = test_log("mail_flows::no_secret_in_logs_of_the_mail_flows");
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
    let logged = log.text();
    assert!(!logged.is_empty(), "the log output was captured");
    let all = log.all_text();
    for secret in &secrets {
        assert!(secret.len() > 10, "{secret}");
        assert!(!all.contains(secret.as_str()), "a secret in the log");
        for row in &rows {
            assert!(!row.contains(secret.as_str()), "a secret in an event row: {row}");
        }
        for body in &bodies {
            assert!(!String::from_utf8_lossy(body).contains(secret.as_str()), "a secret in an answer body");
        }
    }
}
