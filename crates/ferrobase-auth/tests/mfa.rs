//! The pending step and the MFA policy (spec 19; plan Task 25): R24 to R28, R49 and R50. A correct first factor gives a
//! pending step, not a session, when the user has TOTP or when "require MFA" is on; the pending token works only on R24
//! to R26 and only for its purpose; 5 wrong codes end it; a sign-out everywhere, a password change and a disable end it.
//! No test waits on real time: the TOTP codes and the limits read the server's `TestClock`.
use std::time::Duration;

use data_encoding::BASE32_NOPAD;
use ferrobase_auth::{
    http::{ROUTES, RouteAuth},
    mail::MailKind,
    recovery,
    test_provider::{TEST_OAUTH_RETURN, TestProvider},
    test_support::{Reply, SettingsPatch, TestAuth, TestUser},
    totp,
};
use ferrobase_data::{Clock as _, UserId, WriteError, test_id};
use serde_json::{Value, json};

/// The length of a TOTP step.
const STEP: Duration = Duration::from_secs(30);

/// One minute.
const MINUTE: Duration = Duration::from_secs(60);

fn code_of(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

/// The status and the error code of `reply`.
fn refused(reply: &Reply) -> (u16, String) {
    (reply.status, code_of(reply))
}

/// The six digits of the code of `secret` at the server's time now. The clock first moves one step, so that the code
/// is of a step that no check used yet (one use for each step, spec 18).
fn fresh_code(auth: &TestAuth, secret: &[u8]) -> String {
    auth.clock().advance(STEP);
    code_now(auth, secret)
}

/// The six digits of the code of `secret` at the server's time now, with no move of the clock.
fn code_now(auth: &TestAuth, secret: &[u8]) -> String {
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step after 1970");
    format!("{:06}", totp::code_at(secret, step))
}

/// A code that is not the code of the steps -1, 0 and +1 of `secret` now.
fn wrong_code(auth: &TestAuth, secret: &[u8]) -> String {
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step after 1970");
    let near: Vec<u32> = [step - 1, step, step + 1].iter().map(|step| totp::code_at(secret, *step)).collect();
    let wrong = (0..1_000_000).find(|code| !near.contains(code)).expect("a wrong code");
    format!("{wrong:06}")
}

/// R2 for `user`, as a native app.
async fn sign_in(auth: &TestAuth, user: &TestUser) -> Reply {
    auth.http().post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await
}

/// The pending step of an answer: its token and its purpose. The answer has no session.
fn pending_of(reply: &Reply) -> (String, String) {
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    assert!(body.get("accessToken").is_none() && body.get("refreshToken").is_none(), "no session: {body}");
    let pending = &body["pending"];
    let token = pending["token"].as_str().unwrap_or_else(|| panic!("no pending token: {body}")).to_string();
    assert!(token.starts_with("fb_mfa_"), "{token}");
    assert!(pending["expiresAt"].as_i64().is_some(), "{body}");
    (token, pending["purpose"].as_str().expect("a purpose").to_string())
}

/// R24 with `body`.
async fn verify(auth: &TestAuth, body: &Value) -> Reply {
    auth.http().post("/api/auth/mfa/verify", body).await
}

/// The access token of a session answer.
fn access_of(reply: &Reply) -> String {
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()["accessToken"].as_str().unwrap_or_else(|| panic!("no session: {reply:?}")).to_string()
}

/// A user with a complete TOTP enrolment, and its secret.
async fn enrolled(auth: &TestAuth) -> (TestUser, zeroize::Zeroizing<[u8; 20]>) {
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    (user, secret)
}

/// A new access token of the session of `refresh` (R3): a refresh does not renew the proof of step-up (spec 19.3).
async fn refreshed(auth: &TestAuth, refresh: &str) -> String {
    access_of(&auth.http().post("/api/auth/refresh", &json!({"refreshToken": refresh})).await)
}

/// A session of an enrolled `user`: R2, then R24 with a fresh code. Returns the refresh token.
async fn refresh_with_totp(auth: &TestAuth, user: &TestUser, secret: &[u8]) -> String {
    let (pending, purpose) = pending_of(&sign_in(auth, user).await);
    assert_eq!(purpose, "mfa_verify");
    let reply = verify(auth, &json!({"pending": pending, "code": fresh_code(auth, secret)})).await;
    access_of(&reply);
    reply.json()["refreshToken"].as_str().expect("a refresh token").to_string()
}

/// A session of an enrolled `user`: R2, then R24 with a fresh code. Returns the access token.
async fn session_with_totp(auth: &TestAuth, user: &TestUser, secret: &[u8]) -> String {
    let (pending, purpose) = pending_of(&sign_in(auth, user).await);
    assert_eq!(purpose, "mfa_verify");
    access_of(&verify(auth, &json!({"pending": pending, "code": fresh_code(auth, secret)})).await)
}

/// Sets the org setting `requireMfa` through the control socket.
async fn require_mfa(auth: &TestAuth, on: bool) {
    let set = auth.control(&json!({"v": 1, "op": "settings.set", "args": {"key": "requireMfa", "value": on}})).await;
    assert_eq!(set["ok"], true, "{set}");
}

/// A count of the rows of `sql` for `user`.
fn count(auth: &TestAuth, sql: &'static str, user: &str) -> i64 {
    let user = user.to_string();
    auth.database().auth_read(move |conn| conn.query_row(sql, [user], |row| row.get(0))).expect("a read")
}

/// The secret of an R25 answer, as bytes, after a check of the `otpauth://` URL.
fn secret_of(reply: &Reply) -> Vec<u8> {
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    let secret = body["secret"].as_str().unwrap_or_else(|| panic!("no secret: {body}"));
    let url = body["otpauthUrl"].as_str().expect("otpauthUrl");
    assert!(url.starts_with("otpauth://totp/") && url.contains(&format!("secret={secret}")), "{url}");
    BASE32_NOPAD.decode(secret.as_bytes()).expect("base32")
}

/// The 10 recovery codes of an answer.
fn recovery_codes_of(body: &Value) -> Vec<String> {
    let codes: Vec<String> = body["recoveryCodes"]
        .as_array()
        .unwrap_or_else(|| panic!("no recoveryCodes: {body}"))
        .iter()
        .map(|code| code.as_str().expect("a code").to_string())
        .collect();
    assert_eq!(codes.len(), 10, "{body}");
    codes
}

/// Plan decision P12: `Grant::FirstFactorDone` is built in `mfa.rs` only. The test reads each source file of the crate up
/// to its `#[cfg(test)]` unit-test module: a unit test (the grant check in `sessions.rs`) may name the variant, as it builds
/// no session. The enum's definition names the variant with no `Grant::` before it.
#[test]
fn first_factor_grant_has_one_caller() {
    fn files(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("a source directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                files(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    files(&src, &mut found);
    assert!(found.len() > 10, "the source files: {found:?}");
    let naming: Vec<String> = found
        .iter()
        .filter(|path| {
            let text = std::fs::read_to_string(path).expect("a source file");
            let production = text.split("\n#[cfg(test)]\nmod tests").next().unwrap_or_default();
            production.contains("Grant::FirstFactorDone")
        })
        .map(|path| path.strip_prefix(&src).expect("below src").display().to_string())
        .collect();
    assert_eq!(naming, ["mfa.rs"], "the files that name Grant::FirstFactorDone");
}

/// Spec 19.1 and 28 `pending_is_not_a_session`: a pending token as a bearer on each route of `ROUTES` with a caller
/// check, and in a `hello`, is refused; a `mfa_verify` token on R25 and R26 is `pending_expired`. The positive control:
/// the same token on R24 with the right code gives a session.
#[tokio::test]
async fn pending_is_not_a_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, secret) = enrolled(&auth).await;
    let (pending, purpose) = pending_of(&sign_in(&auth, &user).await);
    assert_eq!(purpose, "mfa_verify");
    let checked: Vec<_> = ROUTES.iter().filter(|route| route.auth != RouteAuth::None).collect();
    assert!(checked.len() >= 25, "the routes with a caller check: {} of {}", checked.len(), ROUTES.len());
    for route in checked {
        let path = format!("/api/auth{}", route.path.replace("{id}", &test_id("nobody")));
        let body = if route.method == axum::http::Method::GET { Vec::new() } else { b"{}".to_vec() };
        let reply = auth.http().with_bearer(&pending).send(route.method.as_str(), &path, Some("application/json"), body).await;
        assert!((400..500).contains(&reply.status), "{} {path}: {reply:?}", route.id);
        assert!(reply.json().get("accessToken").is_none(), "{}: {reply:?}", route.id);
    }
    let bodies = [
        ("/api/auth/mfa/enrol/start", json!({"pending": pending})),
        ("/api/auth/mfa/enrol/confirm", json!({"pending": pending, "code": code_now(&auth, secret.as_slice())})),
    ];
    for (path, body) in bodies {
        let reply = auth.http().post(path, &body).await;
        assert_eq!(refused(&reply), (401, "pending_expired".to_string()), "{path}: {reply:?}");
    }
    let (_client, answer) = auth.socket(&pending).await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_token")), "{answer}");
    access_of(&verify(&auth, &json!({"pending": pending, "code": fresh_code(&auth, secret.as_slice())})).await);
}

/// Spec 19.1 and 28 `mfa_no_bypass`: a user with TOTP gets a pending step from the password, OTP, provider and invite
/// paths, never a session; R3 with no session is refused; the reset flow gives no session and keeps the enrolment.
#[tokio::test]
async fn mfa_no_bypass() {
    let patch = SettingsPatch::default().set("auth.otp.enabled", "true").set("auth.urls.oauthReturn", TEST_OAUTH_RETURN);
    let auth = TestAuth::start(patch).await;
    let root = auth.make_superuser().await;
    let root_token = auth.sign_in(&root).await.access_token;
    let (user, _secret) = enrolled(&auth).await;
    let (_, purpose) = pending_of(&sign_in(&auth, &user).await);
    assert_eq!(purpose, "mfa_verify", "the password path");
    let provider = TestProvider::start().await;
    auth.use_test_provider(&provider);
    auth.oidc_provider(&provider, "test").await;
    let (issuer, owner) = (provider.issuer(), user.id.clone());
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute(
                "INSERT INTO _oauth_identities (issuer, subject, provider, user, created_at) VALUES (?1, 'mfa-subject', 'test', ?2, 0)",
                [issuer, owner],
            )?;
            Ok::<(), WriteError>(())
        })
        .expect("the link");
    provider.set_person("mfa-subject", json!({}));
    let (_, purpose) = pending_of(&auth.oauth_run("test", "sign_in", None, json!({}), json!({})).await);
    assert_eq!(purpose, "mfa_verify", "the provider path");
    let requested = auth.http().post("/api/auth/otp/request", &json!({"email": user.email})).await;
    assert_eq!(requested.status, 200, "{requested:?}");
    let otp_id = requested.json()["otpId"].as_str().expect("an otpId").to_string();
    auth.auth().mails_settled().await;
    let mails = auth.mails().await;
    let text = &mails.iter().rev().find(|mail| mail.to == user.email && mail.kind == MailKind::Otp).expect("the OTP mail").text;
    let code = text.split(|c: char| !c.is_ascii_digit()).find(|run| run.len() == 6).expect("the code").to_string();
    let by_otp = auth.http().post("/api/auth/otp/verify", &json!({"otpId": otp_id, "code": code})).await;
    let (_, purpose) = pending_of(&by_otp);
    assert_eq!(purpose, "mfa_verify", "the OTP path");
    let refresh = auth.http().post("/api/auth/refresh", &json!({})).await;
    assert_eq!(refused(&refresh), (401, "invalid_refresh".to_string()));

    let invited = test_id("invited");
    let made = auth
        .http()
        .with_bearer(&root_token)
        .post("/api/auth/admin/users", &json!({"id": invited, "email": "invited@example.test", "role": "member"}))
        .await;
    assert_eq!(made.status, 200, "{made:?}");
    let invite = made.json()["invite"]["token"].as_str().expect("the invite token").to_string();
    auth.enrol_totp(&invited).await;
    let accepted = auth
        .http()
        .post("/api/auth/invite/accept", &json!({"token": invite, "name": "Invited", "password": "a long password of the invitee"}))
        .await;
    let (_, purpose) = pending_of(&accepted);
    assert_eq!(purpose, "mfa_verify", "the invite path");

    assert_eq!(auth.http().post("/api/auth/password/reset/request", &json!({"email": user.email})).await.status, 202);
    auth.auth().mails_settled().await;
    let mails = auth.mails().await;
    let text = &mails.iter().rev().find(|mail| mail.to == user.email && mail.kind == MailKind::Reset).expect("the reset mail").text;
    let start = text.find("fb_reset_").expect("the token");
    let token: String = text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    let password = "a new long password after the reset";
    let reset = auth.http().post("/api/auth/password/reset/confirm", &json!({"token": token, "password": password})).await;
    assert_eq!(reset.status, 204, "{reset:?}");
    assert!(reset.body.is_empty(), "no session from a reset");
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1 AND confirmed_at IS NOT NULL", &user.id), 1);
    let again = TestUser { password: password.to_string(), ..user.clone() };
    let (_, purpose) = pending_of(&sign_in(&auth, &again).await);
    assert_eq!(purpose, "mfa_verify", "after the reset");
}

/// Spec 14.2 class P and 28 `pending_tries`: the 5th wrong code ends the step; the right code then fails. The positive
/// control: a new step with 4 wrong codes still takes the right code.
#[tokio::test]
async fn pending_tries() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, secret) = enrolled(&auth).await;
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    for n in 1..=5 {
        let reply = verify(&auth, &json!({"pending": pending, "code": wrong_code(&auth, secret.as_slice())})).await;
        assert_eq!(reply.status, 401, "wrong code {n}: {reply:?}");
    }
    let late = verify(&auth, &json!({"pending": pending, "code": fresh_code(&auth, secret.as_slice())})).await;
    assert_eq!(refused(&late), (401, "pending_expired".to_string()), "{late:?}");
    assert_eq!(count(&auth, "SELECT count(*) FROM _pending WHERE user = ?1", &user.id), 0);

    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    for _ in 0..4 {
        let reply = verify(&auth, &json!({"pending": pending, "code": wrong_code(&auth, secret.as_slice())})).await;
        assert_eq!(refused(&reply), (401, "invalid_code".to_string()));
    }
    access_of(&verify(&auth, &json!({"pending": pending, "code": fresh_code(&auth, secret.as_slice())})).await);
    let failed = auth.events().iter().filter(|event| event.event == "sign_in.failed" && event.user.as_deref() == Some(&user.id)).count();
    assert_eq!(failed, 9, "each wrong code is an event");
}

/// Spec 7 and 28 `pending_expiry`: a `mfa_verify` step lives 5 minutes and a `mfa_enrol` step 15 minutes of the clock.
#[tokio::test]
async fn pending_expiry() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, secret) = enrolled(&auth).await;
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    auth.clock().advance(5 * MINUTE);
    let late = verify(&auth, &json!({"pending": pending, "code": code_now(&auth, secret.as_slice())})).await;
    assert_eq!(refused(&late), (401, "pending_expired".to_string()));
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    auth.clock().advance(5 * MINUTE - Duration::from_millis(1));
    access_of(&verify(&auth, &json!({"pending": pending, "code": code_now(&auth, secret.as_slice())})).await);

    require_mfa(&auth, true).await;
    let plain = auth.make_user("member").await;
    let (pending, purpose) = pending_of(&sign_in(&auth, &plain).await);
    assert_eq!(purpose, "mfa_enrol");
    auth.clock().advance(15 * MINUTE);
    let late = auth.http().post("/api/auth/mfa/enrol/start", &json!({"pending": pending})).await;
    assert_eq!(refused(&late), (401, "pending_expired".to_string()));
    let (pending, _) = pending_of(&sign_in(&auth, &plain).await);
    auth.clock().advance(15 * MINUTE - Duration::from_millis(1));
    let started = auth.http().post("/api/auth/mfa/enrol/start", &json!({"pending": pending})).await;
    secret_of(&started);
}

/// Spec 19.1 and 29a `pending_ends_with_sign_out_all`: a sign-out everywhere (R5), a password change (R12) and a disable
/// (R43) end each pending step of the user. The positive control: the pending step of another user stays.
#[tokio::test]
async fn pending_ends_with_sign_out_all() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let root_token = auth.sign_in(&root).await.access_token;
    let (other, other_secret) = enrolled(&auth).await;
    let (kept, _) = pending_of(&sign_in(&auth, &other).await);
    for act in ["R5", "R12", "R43"] {
        let (user, secret) = enrolled(&auth).await;
        let session = session_with_totp(&auth, &user, secret.as_slice()).await;
        let (pending, _) = pending_of(&sign_in(&auth, &user).await);
        let reply = match act {
            "R5" => auth.http().with_bearer(&session).post("/api/auth/sign-out-all", &json!({})).await,
            "R12" => {
                auth.http().with_bearer(&session).post("/api/auth/password/change", &json!({"password": "another long password"})).await
            }
            _ => {
                let path = format!("/api/auth/admin/users/{}", user.id);
                auth.http().with_bearer(&root_token).send("PATCH", &path, Some("application/json"), b"{\"disabled\":true}".to_vec()).await
            }
        };
        assert!(reply.status == 200 || reply.status == 204, "{act}: {reply:?}");
        auth.user_changes_settled().await;
        let late = verify(&auth, &json!({"pending": pending, "code": fresh_code(&auth, secret.as_slice())})).await;
        assert_eq!(refused(&late), (401, "pending_expired".to_string()), "{act}: {late:?}");
    }
    access_of(&verify(&auth, &json!({"pending": kept, "code": fresh_code(&auth, other_secret.as_slice())})).await);
}

/// Spec 18 and 12.4 `enrol_in_a_session`: R25 with a bearer and step-up gives a secret; R26 with a bearer and a code
/// completes the enrolment and gives 10 recovery codes; R25 then is `already_enrolled`. R25 with an old proof is
/// `reauth_required`; R26 with a wrong code is `invalid_code`.
#[tokio::test]
async fn enrol_in_a_session() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let bearer = auth.http().with_bearer(&signed.access_token);
    let secret = secret_of(&bearer.post("/api/auth/mfa/enrol/start", &json!({})).await);
    let wrong = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": wrong_code(&auth, &secret)})).await;
    assert_eq!(refused(&wrong), (401, "invalid_code".to_string()));
    let me = bearer.get("/api/auth/me").await.json();
    assert_eq!(me["mfa"]["enrolled"], false, "an enrolment that is not complete: {me}");
    let done = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": code_now(&auth, &secret)})).await;
    assert_eq!(done.status, 200, "{done:?}");
    recovery_codes_of(&done.json());
    let me = bearer.get("/api/auth/me").await.json();
    assert_eq!((me["mfa"]["enrolled"].as_bool(), me["mfa"]["recoveryCodesLeft"].as_i64()), (Some(true), Some(10)), "{me}");
    assert_eq!(me["session"]["mfa"], true, "the acting session's mfa_at: {me}");
    let again = bearer.post("/api/auth/mfa/enrol/start", &json!({})).await;
    assert_eq!(refused(&again), (409, "already_enrolled".to_string()));
    assert!(auth.events().iter().any(|event| event.event == "mfa.enabled" && event.user.as_deref() == Some(&user.id)));

    let late = auth.make_user("member").await;
    let late_refresh = auth.sign_in(&late).await.refresh_token;
    auth.clock().advance(11 * MINUTE);
    let late_token = refreshed(&auth, &late_refresh).await;
    let old = auth.http().with_bearer(&late_token).post("/api/auth/mfa/enrol/start", &json!({})).await;
    assert_eq!(refused(&old), (403, "reauth_required".to_string()));
}

/// Spec 12.4 R27 `mfa_disable`: with step-up, the enrolment and the recovery codes go, with the event `mfa.disabled`;
/// with an old proof it is `reauth_required`.
#[tokio::test]
async fn mfa_disable() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, secret) = enrolled(&auth).await;
    recovery::make_set(auth.auth(), &UserId::from(user.id.clone())).await.expect("a set");
    let refresh = refresh_with_totp(&auth, &user, secret.as_slice()).await;
    auth.clock().advance(11 * MINUTE);
    let token = refreshed(&auth, &refresh).await;
    let old = auth.http().with_bearer(&token).post("/api/auth/mfa/disable", &json!({})).await;
    assert_eq!(refused(&old), (403, "reauth_required".to_string()));
    let token = session_with_totp(&auth, &user, secret.as_slice()).await;
    let off = auth.http().with_bearer(&token).post("/api/auth/mfa/disable", &json!({})).await;
    assert_eq!(off.status, 204, "{off:?}");
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1", &user.id), 0);
    assert_eq!(count(&auth, "SELECT count(*) FROM _recovery_codes WHERE user = ?1", &user.id), 0);
    assert!(auth.events().iter().any(|event| event.event == "mfa.disabled" && event.user.as_deref() == Some(&user.id)));
    access_of(&sign_in(&auth, &user).await);
}

/// Spec 19.1 rule 2 and 28 `enrol_forced`: with `requireMfa`, the sign-in of a user with no enrolment answers
/// `mfa_enrol`; R25 with the pending token gives a secret; R26 with it gives the session (with `mfa`) and 10 codes.
#[tokio::test]
async fn enrol_forced() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    require_mfa(&auth, true).await;
    let user = auth.make_user("member").await;
    let (pending, purpose) = pending_of(&sign_in(&auth, &user).await);
    assert_eq!(purpose, "mfa_enrol");
    let verify_with_it = verify(&auth, &json!({"pending": pending, "code": "123456"})).await;
    assert_eq!(refused(&verify_with_it), (401, "pending_expired".to_string()), "an enrol step is not a verify step");
    let secret = secret_of(&auth.http().post("/api/auth/mfa/enrol/start", &json!({"pending": pending})).await);
    let wrong = auth.http().post("/api/auth/mfa/enrol/confirm", &json!({"pending": pending, "code": wrong_code(&auth, &secret)})).await;
    assert_eq!(refused(&wrong), (401, "invalid_code".to_string()));
    let done = auth.http().post("/api/auth/mfa/enrol/confirm", &json!({"pending": pending, "code": code_now(&auth, &secret)})).await;
    assert_eq!(done.status, 200, "{done:?}");
    let body = done.json();
    assert!(body["accessToken"].as_str().is_some() && body["refreshToken"].as_str().is_some(), "{body}");
    assert_eq!(body["session"]["mfa"], true, "{body}");
    recovery_codes_of(&body);
    let again = auth.http().post("/api/auth/mfa/enrol/confirm", &json!({"pending": pending, "code": code_now(&auth, &secret)})).await;
    assert_eq!(refused(&again), (401, "pending_expired".to_string()), "the step is used");
    assert!(auth.events().iter().any(|event| event.event == "mfa.enabled" && event.user.as_deref() == Some(&user.id)));
    let (_, purpose) = pending_of(&sign_in(&auth, &user).await);
    assert_eq!(purpose, "mfa_verify", "the next sign-in needs the code");
}

/// Spec 18 and 28 `recovery_one_use` (the route part): R24 with a recovery code gives a session, writes the event
/// `mfa.recovery_used` with the codes left, and sends the notice mail; a second use fails.
#[tokio::test]
async fn recovery_one_use() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, _secret) = enrolled(&auth).await;
    let codes = recovery::make_set(auth.auth(), &UserId::from(user.id.clone())).await.expect("a set");
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    let reply = verify(&auth, &json!({"pending": pending, "recoveryCode": codes[3]})).await;
    let body = reply.json();
    access_of(&reply);
    assert_eq!(body["session"]["mfa"], true, "{body}");
    let event = auth.events().into_iter().rev().find(|event| event.event == "mfa.recovery_used").expect("the event");
    assert_eq!((event.user.as_deref(), &event.detail["codesLeft"]), (Some(user.id.as_str()), &json!(9)), "{event:?}");
    auth.auth().mails_settled().await;
    let notices = auth.mails().await.into_iter().filter(|mail| mail.kind == MailKind::RecoveryUsed && mail.to == user.email).count();
    assert_eq!(notices, 1, "the notice mail");
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    let again = verify(&auth, &json!({"pending": pending, "recoveryCode": codes[3]})).await;
    assert_eq!(refused(&again), (401, "invalid_code".to_string()));
    access_of(&verify(&auth, &json!({"pending": pending, "recoveryCode": codes[4]})).await);
}

/// Spec 18 and 28 `recovery_answers_equal_at_the_route`: R24 with a wrong code, an index with no row and a used code
/// gives byte-equal bodies and the same status.
#[tokio::test]
async fn recovery_answers_equal_at_the_route() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, _secret) = enrolled(&auth).await;
    let codes = recovery::make_set(auth.auth(), &UserId::from(user.id.clone())).await.expect("a set");
    let (database, id) = (auth.database().clone(), user.id.clone());
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute("DELETE FROM _recovery_codes WHERE user = ?1 AND idx = 5", [id])?;
            Ok::<(), WriteError>(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the delete");
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    access_of(&verify(&auth, &json!({"pending": pending, "recoveryCode": codes[0]})).await);
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    let wrong = format!("1-{}", "ZZZZZ-ZZZZZ");
    let mut answers = Vec::new();
    for input in [wrong.as_str(), codes[5].as_str(), codes[0].as_str()] {
        let reply = verify(&auth, &json!({"pending": pending, "recoveryCode": input})).await;
        answers.push((reply.status, reply.body.clone()));
    }
    assert_eq!(answers[0].0, 401, "{answers:?}");
    assert!(answers.iter().all(|answer| *answer == answers[0]), "{answers:?}");
}

/// Spec 12.4 R28 `new_recovery_codes`: with step-up, a new set of 10; the old codes fail and the new ones work; the
/// event `mfa.recovery_regenerated`. A user with no enrolment gets `not_found`.
#[tokio::test]
async fn new_recovery_codes() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let plain = auth.make_user("member").await;
    let plain_token = auth.sign_in(&plain).await.access_token;
    let none = auth.http().with_bearer(&plain_token).post("/api/auth/mfa/recovery-codes", &json!({})).await;
    assert_eq!(refused(&none), (404, "not_found".to_string()));
    let (user, secret) = enrolled(&auth).await;
    let old = recovery::make_set(auth.auth(), &UserId::from(user.id.clone())).await.expect("a set");
    let token = session_with_totp(&auth, &user, secret.as_slice()).await;
    let made = auth.http().with_bearer(&token).post("/api/auth/mfa/recovery-codes", &json!({})).await;
    assert_eq!(made.status, 200, "{made:?}");
    let new = recovery_codes_of(&made.json());
    assert!(auth.events().iter().any(|event| event.event == "mfa.recovery_regenerated" && event.user.as_deref() == Some(&user.id)));
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    let refused_old = verify(&auth, &json!({"pending": pending, "recoveryCode": old[2]})).await;
    assert_eq!(refused(&refused_old), (401, "invalid_code".to_string()));
    access_of(&verify(&auth, &json!({"pending": pending, "recoveryCode": new[2]})).await);
}

/// Spec 19.2 and 28 `require_mfa`: with the setting on, a user with no enrolment gets `mfa_enrol`, and R27 is
/// `mfa_required`. The positive control: with it off, R27 passes.
#[tokio::test]
async fn require_mfa_setting() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, secret) = enrolled(&auth).await;
    let plain = auth.make_user("member").await;
    require_mfa(&auth, true).await;
    let (_, purpose) = pending_of(&sign_in(&auth, &plain).await);
    assert_eq!(purpose, "mfa_enrol");
    let token = session_with_totp(&auth, &user, secret.as_slice()).await;
    let off = auth.http().with_bearer(&token).post("/api/auth/mfa/disable", &json!({})).await;
    assert_eq!(refused(&off), (403, "mfa_required".to_string()));
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1", &user.id), 1, "the enrolment stays");
    require_mfa(&auth, false).await;
    let off = auth.http().with_bearer(&token).post("/api/auth/mfa/disable", &json!({})).await;
    assert_eq!(off.status, 204, "{off:?}");
}

/// Spec 12.7 R49 and R50 `org_settings_routes`: a superuser reads and sets `requireMfa`; R50 needs step-up and writes
/// the event `mfa.required_changed` with the actor; a manager who is no superuser and a member get `forbidden`.
#[tokio::test]
async fn org_settings_routes() {
    let auth = TestAuth::start(
        SettingsPatch::default()
            .set("auth.roles", "owner,admin,member")
            .set("auth.managerRoles", "owner,admin")
            .set("auth.firstRole", "owner"),
    )
    .await;
    let root = auth.make_superuser().await;
    let root_signed = auth.sign_in(&root).await;
    let root_token = root_signed.access_token.clone();
    let owner = auth.make_user("owner").await;
    let owner_token = auth.sign_in(&owner).await.access_token;
    let member = auth.make_user("member").await;
    let member_token = auth.sign_in(&member).await.access_token;
    let patch = |token: &str, body: &'static [u8]| {
        let client = auth.http().with_bearer(token);
        async move { client.send("PATCH", "/api/auth/admin/settings", Some("application/json"), body.to_vec()).await }
    };
    for token in [&owner_token, &member_token] {
        assert_eq!(refused(&auth.http().with_bearer(token).get("/api/auth/admin/settings").await), (403, "forbidden".to_string()));
        assert_eq!(refused(&patch(token, b"{\"requireMfa\":true}").await), (403, "forbidden".to_string()));
    }
    let read = auth.http().with_bearer(&root_token).get("/api/auth/admin/settings").await;
    assert_eq!((read.status, read.json()), (200, json!({"requireMfa": false})));
    let set = patch(&root_token, b"{\"requireMfa\":true}").await;
    assert_eq!((set.status, set.json()), (200, json!({"requireMfa": true})), "{set:?}");
    let read = auth.http().with_bearer(&root_token).get("/api/auth/admin/settings").await;
    assert_eq!(read.json(), json!({"requireMfa": true}));
    let event = auth.events().into_iter().rev().find(|event| event.event == "mfa.required_changed").expect("the event");
    assert_eq!((event.actor.as_deref(), &event.detail["value"]), (Some(root.id.as_str()), &json!(true)), "{event:?}");
    let (_, purpose) = pending_of(&sign_in(&auth, &member).await);
    assert_eq!(purpose, "mfa_enrol", "the setting has effect at once");
    auth.clock().advance(11 * MINUTE);
    let root_token = refreshed(&auth, &root_signed.refresh_token).await;
    assert_eq!(refused(&patch(&root_token, b"{\"requireMfa\":false}").await), (403, "reauth_required".to_string()));
    let read = auth.http().with_bearer(&root_token).get("/api/auth/admin/settings").await;
    assert_eq!(read.json(), json!({"requireMfa": true}), "R49 needs no step-up, and the refused R50 changed nothing");
}

/// Spec 19.2: a superuser who has an enrolment always passes rule 1: the sign-in answers `mfa_verify`.
#[tokio::test]
async fn superuser_always_verifies() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let root = auth.make_superuser().await;
    let secret = auth.enrol_totp(&root.id).await;
    let (pending, purpose) = pending_of(&sign_in(&auth, &root).await);
    assert_eq!(purpose, "mfa_verify");
    let reply = verify(&auth, &json!({"pending": pending, "code": fresh_code(&auth, secret.as_slice())})).await;
    assert_eq!(reply.json()["user"]["superuser"], true, "{reply:?}");
}

/// Review 24, item 2: a session whose last proof had no second factor cannot remove or replace MFA. A session that
/// signed in with the password before another session enrolled gets `reauth_required` on R27 and R28; R8 with the
/// password only (Task 26) is `invalid_code` and makes no proof; the enrolment stays. The positive control: the session
/// that proved the second factor passes.
#[tokio::test]
async fn a_password_only_session_cannot_turn_mfa_off() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let old = auth.sign_in(&user).await.access_token;
    let enrolling = auth.sign_in(&user).await.access_token;
    let bearer = auth.http().with_bearer(&enrolling);
    let secret = secret_of(&bearer.post("/api/auth/mfa/enrol/start", &json!({})).await);
    assert_eq!(bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": code_now(&auth, &secret)})).await.status, 200);
    let proved = session_with_totp(&auth, &user, &secret).await;
    auth.clock().advance(MINUTE);
    for token in [&old, &proved] {
        let reauth = auth.http().with_bearer(token).post("/api/auth/reauth", &json!({"password": user.password})).await;
        assert_eq!(refused(&reauth), (401, "invalid_code".to_string()), "{reauth:?}");
    }
    for path in ["/api/auth/mfa/disable", "/api/auth/mfa/recovery-codes"] {
        let reply = auth.http().with_bearer(&old).post(path, &json!({})).await;
        assert_eq!(refused(&reply), (403, "reauth_required".to_string()), "{path}: {reply:?}");
    }
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1 AND confirmed_at IS NOT NULL", &user.id), 1);
    let off = auth.http().with_bearer(&enrolling).post("/api/auth/mfa/disable", &json!({})).await;
    assert_eq!(off.status, 204, "{off:?}");
}

/// Review 24, item 3: class P on the bearer path of R26: the 5th wrong code ends the enrolment step, and the right code
/// then fails; a new R25 starts a new step.
#[tokio::test]
async fn enrol_confirm_with_a_bearer_has_five_tries() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let bearer = auth.http().with_bearer(&auth.sign_in(&user).await.access_token);
    let secret = secret_of(&bearer.post("/api/auth/mfa/enrol/start", &json!({})).await);
    for n in 1..=5 {
        let reply = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": wrong_code(&auth, &secret)})).await;
        assert_eq!(reply.status, 401, "wrong code {n}: {reply:?}");
    }
    let late = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": code_now(&auth, &secret)})).await;
    assert_eq!(refused(&late), (401, "pending_expired".to_string()), "{late:?}");
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1", &user.id), 0, "the step ended");
    let secret = secret_of(&bearer.post("/api/auth/mfa/enrol/start", &json!({})).await);
    let done = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": code_now(&auth, &secret)})).await;
    assert_eq!(done.status, 200, "{done:?}");
}

/// Review 24, item 4: the sealed secret of an enrolment step is bound to its row: the hash, the user and the purpose. A
/// master key rotation seals it again, and the step then completes.
#[tokio::test]
async fn the_pending_secret_is_bound_to_its_step() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    require_mfa(&auth, true).await;
    let user = auth.make_user("member").await;
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    let secret = secret_of(&auth.http().post("/api/auth/mfa/enrol/start", &json!({"pending": pending})).await);
    let read = || {
        auth.database()
            .auth_read(|conn| {
                conn.query_row("SELECT hash, user, purpose, secret FROM _pending", [], |row| {
                    Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, Vec<u8>>(3)?))
                })
            })
            .expect("the pending row")
    };
    let (hash, owner, purpose, sealed) = read();
    let master = auth.auth().master();
    let key = master.wrap_key(ferrobase_auth::secrets::WrapLabel::Totp);
    let bound = ferrobase_auth::secrets::row_parts(&[&hash, owner.as_bytes(), purpose.as_bytes()]);
    assert_eq!(key.open("_pending", &bound, &sealed).expect("it opens for its step").as_slice(), secret.as_slice());
    assert!(key.open("_pending", &hash, &sealed).is_err(), "the hash alone");
    let other = ferrobase_auth::secrets::row_parts(&[&hash, owner.as_bytes(), b"mfa_verify"]);
    assert!(key.open("_pending", &other, &sealed).is_err(), "another purpose");
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
    let done = auth.http().post("/api/auth/mfa/enrol/confirm", &json!({"pending": pending, "code": code_now(&auth, &secret)})).await;
    assert_eq!(done.status, 200, "{done:?}");
}

/// Review 25, item 1 (probe P1): the wrong second-factor codes of a user count in a counter in the database that a
/// correct password never clears. Each R2 with the right password opens a new step of 5 tries, but over the account
/// limit of class A (10 in 15 minutes) R2 answers `rate_limited` until the window ends, and a step that is still open
/// takes no more codes. The positive control: after the window, the right code passes, and it clears the counter.
#[tokio::test]
async fn wrong_second_factor_codes_lock_the_sign_in() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, secret) = enrolled(&auth).await;
    let kept = pending_of(&sign_in(&auth, &user).await).0;
    let mut wrong = 0;
    let mut locked = None;
    for round in 0..8 {
        let reply = sign_in(&auth, &user).await;
        if reply.status == 429 {
            locked = Some(round);
            break;
        }
        let (pending, _) = pending_of(&reply);
        for _ in 0..5 {
            let reply = verify(&auth, &json!({"pending": pending, "code": wrong_code(&auth, secret.as_slice())})).await;
            if refused(&reply) == (401, "invalid_code".to_string()) {
                wrong += 1;
            }
        }
    }
    assert_eq!((locked, wrong), (Some(2), 10), "the sign-in locks after 10 wrong codes, not after 40");
    let limited = sign_in(&auth, &user).await;
    assert_eq!(refused(&limited), (429, "rate_limited".to_string()));
    assert!(limited.json()["error"]["retryAfter"].as_u64().is_some_and(|seconds| seconds > 0), "{limited:?}");
    // The ruling after Task 27 (item 2): while locked, R2 does not show whether a password is right.
    let wrong_password =
        auth.http().post("/api/auth/sign-in", &json!({"name": user.email, "password": "not the password of the user"})).await;
    assert_eq!((wrong_password.status, wrong_password.json()), (limited.status, limited.json()), "a wrong password gets the same answer");
    let open = verify(&auth, &json!({"pending": kept, "code": fresh_code(&auth, secret.as_slice())})).await;
    assert_eq!(refused(&open), (429, "rate_limited".to_string()), "a step from before the lock takes no code");
    let restarted = auth.restart().await;
    assert_eq!(refused(&sign_in(&restarted, &user).await).0, 429, "a restart keeps the counter");
    restarted.clock().advance(15 * MINUTE);
    session_with_totp(&restarted, &user, secret.as_slice()).await;
    let counter = count(&restarted, "SELECT tries FROM _totp WHERE user = ?1", &user.id);
    assert_eq!(counter, 0, "a right second factor clears the counter");
}

/// Review 27, item 3 (probe Q3): while the user is locked, a wrong recovery code still counts: in `_pending.tries` on
/// R24 (the 5th ends the step), and in class A on R8. So the lock bounds the recovery-code guesses too. The positive
/// control of R24: before the 5th wrong code, the right recovery code would pass (`a_recovery_code_opens_the_second_factor_lock`).
#[tokio::test]
async fn wrong_recovery_codes_count_while_locked() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (user, secret) = enrolled(&auth).await;
    let codes = recovery::make_set(auth.auth(), &UserId::from(user.id.clone())).await.expect("a set");
    let access = session_with_totp(&auth, &user, secret.as_slice()).await;
    let kept = pending_of(&sign_in(&auth, &user).await).0;
    for _ in 0..2 {
        let (pending, _) = pending_of(&sign_in(&auth, &user).await);
        for _ in 0..5 {
            verify(&auth, &json!({"pending": pending, "code": wrong_code(&auth, secret.as_slice())})).await;
        }
    }
    assert_eq!(refused(&sign_in(&auth, &user).await).0, 429, "locked");
    let index = &codes[0][..1];
    for n in 0..5 {
        let guess = format!("{index}-AAAAA-{n:05}");
        assert_eq!(refused(&verify(&auth, &json!({"pending": kept, "recoveryCode": guess})).await).0, 429, "guess {n}");
    }
    let right = verify(&auth, &json!({"pending": kept, "recoveryCode": codes[0]})).await;
    assert_eq!(refused(&right), (401, "pending_expired".to_string()), "5 wrong recovery codes ended the step");

    let bearer = auth.http().with_bearer(&access);
    for n in 0..10 {
        let guess = format!("{index}-BBBBB-{n:05}");
        let reply = bearer.post("/api/auth/reauth", &json!({"password": user.password, "recoveryCode": guess})).await;
        assert_eq!(reply.status, 429, "R8 guess {n}: {reply:?}");
    }
    let right = bearer.post("/api/auth/reauth", &json!({"password": user.password, "recoveryCode": codes[1]})).await;
    assert_eq!(refused(&right).0, 429, "class A counted the wrong recovery codes of R8: {right:?}");
}

/// Review 25, item 2 (probe P2): the wrong codes of R26 with a bearer are in `_totp.tries`, so a restart does not reset
/// them: 4 wrong codes, a restart, and the 5th wrong code end the enrolment. R26 with a bearer needs step-up, as R25.
#[tokio::test]
async fn bearer_enrol_tries_survive_a_restart() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (token, mut refresh) = (signed.access_token, signed.refresh_token);
    let secret = secret_of(&auth.http().with_bearer(&token).post("/api/auth/mfa/enrol/start", &json!({})).await);
    for n in 1..=4 {
        let reply = auth.http().with_bearer(&token).post("/api/auth/mfa/enrol/confirm", &json!({"code": wrong_code(&auth, &secret)})).await;
        assert_eq!(refused(&reply), (401, "invalid_code".to_string()), "wrong code {n}");
    }
    assert_eq!(count(&auth, "SELECT tries FROM _totp WHERE user = ?1", &user.id), 4);
    let auth = auth.restart().await;
    let bearer = auth.http().with_bearer(&token);
    let fifth = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": wrong_code(&auth, &secret)})).await;
    assert_eq!(refused(&fifth), (401, "invalid_code".to_string()));
    let late = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": code_now(&auth, &secret)})).await;
    assert_eq!(refused(&late), (401, "pending_expired".to_string()), "the 5th wrong code ended the enrolment");
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1", &user.id), 0);

    // Step-up: an old proof cannot confirm an enrolment; the positive control is a new proof.
    let secret = secret_of(&bearer.post("/api/auth/mfa/enrol/start", &json!({})).await);
    auth.clock().advance(11 * MINUTE);
    let bearer = renewed(&auth, &mut refresh).await;
    let old = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": code_now(&auth, &secret)})).await;
    assert_eq!(refused(&old), (403, "reauth_required".to_string()));
    let reauth = bearer.post("/api/auth/reauth", &json!({"password": user.password})).await;
    assert_eq!(reauth.status, 200, "{reauth:?}");
    let secret = secret_of(&bearer.post("/api/auth/mfa/enrol/start", &json!({})).await);
    let done = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": code_now(&auth, &secret)})).await;
    assert_eq!(done.status, 200, "{done:?}");
}

/// Review 25, item 2: an enrolment of R25 with a bearer that is not complete ends after `auth.mfa.enrolMinutes`, and the
/// trim deletes its row. The positive control: one millisecond before the end, the right code completes it.
#[tokio::test]
async fn an_unconfirmed_enrolment_ends_after_the_enrol_time() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let mut refresh = auth.sign_in(&user).await.refresh_token;
    let secret = secret_of(&renewed(&auth, &mut refresh).await.post("/api/auth/mfa/enrol/start", &json!({})).await);
    auth.clock().advance(5 * MINUTE);
    let reauth = renewed(&auth, &mut refresh).await.post("/api/auth/reauth", &json!({"password": user.password})).await;
    assert_eq!(reauth.status, 200, "{reauth:?}");
    auth.clock().advance(10 * MINUTE);
    let late = renewed(&auth, &mut refresh).await.post("/api/auth/mfa/enrol/confirm", &json!({"code": code_now(&auth, &secret)})).await;
    assert_eq!(refused(&late), (401, "pending_expired".to_string()));
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1", &user.id), 1, "the row waits for the trim");
    auth.auth().trim().expect("a trim");
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1", &user.id), 0, "the trim deleted the row");

    let secret = secret_of(&renewed(&auth, &mut refresh).await.post("/api/auth/mfa/enrol/start", &json!({})).await);
    auth.clock().advance(15 * MINUTE - Duration::from_millis(1));
    let bearer = renewed(&auth, &mut refresh).await;
    let reauth = bearer.post("/api/auth/reauth", &json!({"password": user.password})).await;
    assert_eq!(reauth.status, 200, "{reauth:?}");
    let done = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": code_now(&auth, &secret)})).await;
    assert_eq!(done.status, 200, "{done:?}");
}

/// A client with a new access token of the session of `refresh` (R3); `refresh` becomes the new refresh token. The
/// access token lives 10 minutes, so a test that moves the clock further takes a new one before each use.
async fn renewed(auth: &TestAuth, refresh: &mut String) -> ferrobase_auth::test_support::HttpClient {
    let reply = auth.http().post("/api/auth/refresh", &json!({"refreshToken": *refresh})).await;
    *refresh = reply.json()["refreshToken"].as_str().unwrap_or_else(|| panic!("no refresh token: {reply:?}")).to_string();
    auth.http().with_bearer(&access_of(&reply))
}

/// The roles of TinyCld: owner and admin manage users.
fn tinycld() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
}

/// R46 of `token` on the user `id`.
async fn mfa_reset_of(auth: &TestAuth, token: &str, id: &str) -> Reply {
    auth.http().with_bearer(token).post(&format!("/api/auth/admin/users/{id}/mfa-reset"), &json!({})).await
}

/// The MFA rows of `user`: the TOTP row and the recovery codes.
fn mfa_rows(auth: &TestAuth, user: &str) -> (i64, i64) {
    (
        count(auth, "SELECT count(*) FROM _totp WHERE user = ?1", user),
        count(auth, "SELECT count(*) FROM _recovery_codes WHERE user = ?1", user),
    )
}

/// An enrolled user of `role` (`superuser` too when asked), with recovery codes, signed in through R24: its refresh
/// token.
async fn enrolled_with_codes(auth: &TestAuth, role: &str, superuser: bool) -> (TestUser, zeroize::Zeroizing<[u8; 20]>, String) {
    let user = auth
        .make_user_with(ferrobase_auth::test_support::NewTestUser {
            role: role.into(),
            superuser,
            password: Some(format!("a long password of {role} {superuser}")),
            ..ferrobase_auth::test_support::NewTestUser::default()
        })
        .await;
    let secret = auth.enrol_totp(&user.id).await;
    recovery::make_set(auth.auth(), &UserId::from(user.id.clone())).await.expect("the codes");
    let refresh = refresh_with_totp(auth, &user, secret.as_slice()).await;
    (user, secret, refresh)
}

/// Spec 19.4 and 28 `mfa_reset`: a manager resets the MFA of a user below the own role with R46 and step-up. The TOTP
/// row and the recovery codes go, each session of the target ends, the event `mfa.reset` holds the actor, the target
/// gets the notice mail `MfaReset`, and the next sign-in of the target gives a session with no pending step. An old
/// proof is `reauth_required`, and nothing changes then.
#[tokio::test]
async fn mfa_reset() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let (target, _, refresh) = enrolled_with_codes(&auth, "member", false).await;
    assert_eq!(mfa_rows(&auth, &target.id), (1, 10));
    let mut owner_refresh = auth.sign_in(&owner).await.refresh_token;
    auth.clock().advance(11 * MINUTE);
    let old = renewed(&auth, &mut owner_refresh).await;
    let late = old.post(&format!("/api/auth/admin/users/{}/mfa-reset", target.id), &json!({})).await;
    assert_eq!(refused(&late), (403, "reauth_required".to_string()));
    assert_eq!(mfa_rows(&auth, &target.id), (1, 10), "no change with an old proof");
    let fresh = auth.sign_in(&owner).await.access_token;
    let done = mfa_reset_of(&auth, &fresh, &target.id).await;
    assert_eq!(done.status, 204, "{done:?}");
    assert_eq!(mfa_rows(&auth, &target.id), (0, 0));
    assert_eq!(count(&auth, "SELECT count(*) FROM _sessions WHERE user = ?1 AND ended_at IS NULL", &target.id), 0);
    let dead = auth.http().post("/api/auth/refresh", &json!({"refreshToken": refresh})).await;
    assert_eq!(dead.status, 401, "the target's session ended: {dead:?}");
    let event = auth.events().into_iter().find(|event| event.event == "mfa.reset").expect("the event mfa.reset");
    assert_eq!((event.user.as_deref(), event.actor.as_deref()), (Some(target.id.as_str()), Some(owner.id.as_str())));
    auth.mail_events_settled().await;
    assert!(auth.mails().await.iter().any(|mail| mail.kind == MailKind::MfaReset && mail.to == target.email), "the notice mail");
    access_of(&sign_in(&auth, &target).await);
}

/// Spec 19.4 and 28 `mfa_reset_of_a_superuser`: a manager who is no superuser gets `forbidden` for a superuser target; a
/// superuser with a proof of 11 minutes gets `reauth_required`; a superuser with step-up passes: the TOTP row and the
/// recovery codes of the target go, each session of the target ends and its socket closes with 4003, the event
/// `mfa.reset` holds the actor, and the target gets the notice mail. R46 on the own id is `forbidden`.
#[tokio::test]
async fn mfa_reset_of_a_superuser() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let root = auth.make_superuser().await;
    let (target, secret, _) = enrolled_with_codes(&auth, "guest", true).await;
    let token = session_with_totp(&auth, &target, secret.as_slice()).await;
    let (mut socket, ready) = auth.socket(&token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let manager = auth.sign_in(&owner).await.access_token;
    assert_eq!(refused(&mfa_reset_of(&auth, &manager, &target.id).await), (403, "forbidden".to_string()));
    let mut root_refresh = auth.sign_in(&root).await.refresh_token;
    auth.clock().advance(11 * MINUTE);
    let old = renewed(&auth, &mut root_refresh).await;
    let late = old.post(&format!("/api/auth/admin/users/{}/mfa-reset", target.id), &json!({})).await;
    assert_eq!(refused(&late), (403, "reauth_required".to_string()));
    assert_eq!(mfa_rows(&auth, &target.id), (1, 10), "no change before the pass");
    let root_token = auth.sign_in(&root).await.access_token;
    let own = mfa_reset_of(&auth, &root_token, &root.id).await;
    assert_eq!(refused(&own), (403, "forbidden".to_string()), "R46 on the own id");
    // A second session of the target: each session ends, and each socket closes.
    let token = session_with_totp(&auth, &target, secret.as_slice()).await;
    let (mut second, ready) = auth.socket(&token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let done = mfa_reset_of(&auth, &root_token, &target.id).await;
    assert_eq!(done.status, 204, "{done:?}");
    assert_eq!(socket.close_before_pong().await, Some(4003));
    assert_eq!(second.close_before_pong().await, Some(4003));
    assert_eq!(mfa_rows(&auth, &target.id), (0, 0));
    assert_eq!(count(&auth, "SELECT count(*) FROM _sessions WHERE user = ?1 AND ended_at IS NULL", &target.id), 0);
    let event = auth.events().into_iter().find(|event| event.event == "mfa.reset").expect("the event mfa.reset");
    assert_eq!((event.user.as_deref(), event.actor.as_deref()), (Some(target.id.as_str()), Some(root.id.as_str())));
    auth.mail_events_settled().await;
    assert!(auth.mails().await.iter().any(|mail| mail.kind == MailKind::MfaReset && mail.to == target.email), "the notice mail");
}

/// Spec 26.2 `user.reset_mfa` and 28 `control_reset_mfa`: through the control socket, with the actor `cli`, also for a
/// superuser: the rows go, the sessions end (`sessionsEnded`), and the event `mfa.reset` has the actor `cli`. An unknown
/// user is `not_found`.
#[tokio::test]
async fn control_reset_mfa() {
    let auth = TestAuth::start(tinycld()).await;
    for superuser in [false, true] {
        let (target, _, _) = enrolled_with_codes(&auth, "member", superuser).await;
        let reset = auth.control(&json!({"v": 1, "op": "user.reset_mfa", "args": {"user": target.email}})).await;
        assert_eq!(reset["ok"], true, "{reset}");
        assert_eq!(reset["result"], json!({"sessionsEnded": 1}), "{reset}");
        assert_eq!(mfa_rows(&auth, &target.id), (0, 0), "superuser {superuser}");
        let event = auth
            .events()
            .into_iter()
            .find(|event| event.event == "mfa.reset" && event.user.as_deref() == Some(&target.id))
            .expect("the event mfa.reset");
        assert_eq!(event.actor.as_deref(), Some("cli"));
    }
    let unknown = auth.control(&json!({"v": 1, "op": "user.reset_mfa", "args": {"user": test_id("nobody")}})).await;
    assert_eq!(unknown["error"]["code"], "not_found", "{unknown}");
}

/// The ruling after Task 26, item 1 (the pending part of Task 26 concern 2): R26 with a pending step reads the count of
/// its step, matches the code and counts a wrong one in one write, as R26 with a bearer does. So requests at once can
/// test at most 5 codes of one step. 8 requests with wrong codes are held after their reads, before their write, and
/// then go on: 5 are `invalid_code` and 3 are `pending_expired`; the right code then fails.
#[tokio::test]
async fn pending_enrol_tries_hold_for_requests_at_once() {
    const HELD: usize = 8;
    let auth = TestAuth::start(SettingsPatch::default()).await;
    require_mfa(&auth, true).await;
    let user = auth.make_user("member").await;
    let (pending, _) = pending_of(&sign_in(&auth, &user).await);
    let secret = secret_of(&auth.http().post("/api/auth/mfa/enrol/start", &json!({"pending": pending})).await);
    let (reached, releases) = auth.auth().hold_pending_write(HELD);
    let wrong = wrong_code(&auth, &secret);
    let requests: Vec<_> = (0..HELD)
        .map(|_| {
            let (http, body) = (auth.http(), json!({"pending": pending, "code": wrong}));
            ferrobase_spawn::spawn(async move { http.post("/api/auth/mfa/enrol/confirm", &body).await })
        })
        .collect();
    ferrobase_spawn::spawn_blocking(move || {
        for n in 0..HELD {
            reached.recv().unwrap_or_else(|_| panic!("request {n} did not reach its write"));
        }
    })
    .await
    .expect("the wait ends");
    for release in releases {
        release.send(()).expect("a request waits");
    }
    let mut answers = Vec::new();
    for request in requests {
        answers.push(refused(&request.await.expect("the request ends")));
    }
    let tested = answers.iter().filter(|answer| answer.1 == "invalid_code").count();
    let ended = answers.iter().filter(|answer| answer.1 == "pending_expired").count();
    assert_eq!((tested, ended), (5, HELD - 5), "the codes tested: {answers:?}");
    let late = auth.http().post("/api/auth/mfa/enrol/confirm", &json!({"pending": pending, "code": code_now(&auth, &secret)})).await;
    assert_eq!(refused(&late), (401, "pending_expired".to_string()), "{late:?}");
}

/// Review 26, item 2: a right R26 code whose step or enrolment ended between its match and its last write gets the
/// answer of a code after the end (`pending_expired`), so the answers do not show which code matched. The right code is
/// held before its last write; 5 wrong codes then end the step (or the enrolment); the right code then goes on. Both
/// paths: a pending step and a bearer.
#[tokio::test]
async fn a_right_code_that_lost_its_step_shows_nothing() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let bearer = auth.http().with_bearer(&auth.sign_in(&user).await.access_token);
    require_mfa(&auth, true).await;
    let enrol_user = auth.make_user("member").await;
    let (pending, _) = pending_of(&sign_in(&auth, &enrol_user).await);
    for path in ["bearer", "pending"] {
        let (client, extra) = match path {
            "bearer" => (bearer.clone(), json!({})),
            _ => (auth.http(), json!({"pending": pending})),
        };
        let started = client.post("/api/auth/mfa/enrol/start", &extra).await;
        let secret = secret_of(&started);
        let body = |code: String| {
            let mut body = extra.clone();
            body["code"] = Value::from(code);
            body
        };
        let (reached, release) = auth.auth().hold_enrol_finish();
        let right = {
            let (client, body) = (client.clone(), body(code_now(&auth, &secret)));
            ferrobase_spawn::spawn(async move { client.post("/api/auth/mfa/enrol/confirm", &body).await })
        };
        ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the right code was matched");
        for n in 1..=5 {
            let wrong = client.post("/api/auth/mfa/enrol/confirm", &body(wrong_code(&auth, &secret))).await;
            assert_eq!(refused(&wrong), (401, "invalid_code".to_string()), "{path}: wrong code {n}");
        }
        release.send(()).expect("the right code waits");
        let late = right.await.expect("the request ends");
        assert_eq!(refused(&late), (401, "pending_expired".to_string()), "{path}: {late:?}");
    }
}

/// The ruling after Task 26, item 2: R46 takes no body, as spec 12 shows (as R47). A request with an empty body passes;
/// `mfa_reset` is the positive control of the route with `{}`.
#[tokio::test]
async fn mfa_reset_takes_no_body() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let (target, _, _) = enrolled_with_codes(&auth, "member", false).await;
    let token = auth.sign_in(&owner).await.access_token;
    let path = format!("/api/auth/admin/users/{}/mfa-reset", target.id);
    let done = auth.http().with_bearer(&token).send("POST", &path, Some("application/json"), Vec::new()).await;
    assert_eq!(done.status, 204, "{done:?}");
    assert_eq!(mfa_rows(&auth, &target.id), (0, 0));
}
