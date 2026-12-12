//! Email OTP (spec 17; plan Task 27): R22 sends a code of 6 digits to the address of a user, and R23 signs the user in
//! with it. OTP is off by default. A code lives 10 minutes, a user has one live code, 5 wrong codes end it, and it is
//! stored as a keyed hash. No test waits on real time: the server's clock is a `TestClock`.
use std::time::Duration;

use ferrobase_auth::{
    mail::MailKind,
    secrets::MacLabel,
    test_support::{Reply, SettingsPatch, TestAuth, TestUser},
    totp,
};
use ferrobase_data::{Clock as _, test_id};
use serde_json::{Value, json};

/// One minute.
const MINUTE: Duration = Duration::from_secs(60);

/// The settings of a server with OTP on.
fn otp_on() -> SettingsPatch {
    SettingsPatch::default().set("auth.otp.enabled", "true")
}

/// The status and the error code of `reply` (an empty code for an answer with none).
fn answer(reply: &Reply) -> (u16, String) {
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    (reply.status, body["error"]["code"].as_str().unwrap_or_default().to_string())
}

/// R22 for `email`.
async fn request(auth: &TestAuth, email: &str) -> Reply {
    auth.http().post("/api/auth/otp/request", &json!({"email": email})).await
}

/// The `otpId` and `expiresAt` of an R22 answer.
fn issued(reply: &Reply) -> (String, i64) {
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    let id = body["otpId"].as_str().unwrap_or_else(|| panic!("no otpId: {body}")).to_string();
    assert_eq!(id.len(), 22, "{id}");
    (id, body["expiresAt"].as_i64().unwrap_or_else(|| panic!("no expiresAt: {body}")))
}

/// R23 with `otp_id` and `code`.
async fn verify(auth: &TestAuth, otp_id: &str, code: &str) -> Reply {
    auth.http().post("/api/auth/otp/verify", &json!({"otpId": otp_id, "code": code})).await
}

/// The OTP mails to `to`, after each mail task ended.
async fn otp_mails(auth: &TestAuth, to: &str) -> Vec<ferrobase_auth::mail::Mail> {
    auth.auth().mails_settled().await;
    auth.mails().await.into_iter().filter(|mail| mail.to == to && mail.kind == MailKind::Otp).collect()
}

/// The 6 digits of the last OTP mail to `to`.
async fn mailed_code(auth: &TestAuth, to: &str) -> String {
    let mails = otp_mails(auth, to).await;
    let mail = mails.last().unwrap_or_else(|| panic!("no OTP mail to {to}"));
    let digits: Vec<&str> = mail.text.split(|c: char| !c.is_ascii_digit()).filter(|run| run.len() == 6).collect();
    assert_eq!(digits.len(), 1, "one code of 6 digits in the mail: {:?}", mail.text);
    assert_eq!(mail.link, None, "an OTP mail has no link");
    digits[0].to_string()
}

/// A code of 6 digits that is not `code`.
fn other_code(code: &str) -> String {
    let number: u32 = code.parse().expect("digits");
    format!("{:06}", (number + 1) % 1_000_000)
}

/// R22 and the mail for `user`: the `otpId` and the code.
async fn code_for(auth: &TestAuth, user: &TestUser) -> (String, String) {
    let (id, _) = issued(&request(auth, &user.email).await);
    (id, mailed_code(auth, &user.email).await)
}

/// The count of the `_otp` rows of `user`.
fn otp_rows(auth: &TestAuth, user: &str) -> i64 {
    let user = user.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _otp WHERE user = ?1", [user], |row| row.get(0)))
        .expect("a read")
}

/// Spec 17 and 28 `otp_off_by_default`: with the default settings R22 and R23 are `not_found` and R1 has `otp: false`.
/// The positive control: with `auth.otp.enabled`, R1 has `otp: true` and R22 answers.
#[tokio::test]
async fn otp_off_by_default() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    assert_eq!(answer(&request(&auth, &user.email).await), (404, "not_found".to_string()));
    assert_eq!(answer(&verify(&auth, &"A".repeat(22), "123456").await), (404, "not_found".to_string()));
    assert_eq!(auth.http().get("/api/auth/config").await.json()["otp"], false);
    assert!(otp_mails(&auth, &user.email).await.is_empty(), "no mail");

    let on = TestAuth::start(otp_on()).await;
    let user = on.make_user("member").await;
    assert_eq!(on.http().get("/api/auth/config").await.json()["otp"], true);
    issued(&request(&on, &user.email).await);
    assert_eq!(otp_mails(&on, &user.email).await.len(), 1);
}

/// Spec 14.1 and 28 `otp_request_answers_equal`: a known and an unknown address get answers of one form (the same
/// status, fields and expiry); the answer comes before the lookup (a held lookup does not hold the answer); for an
/// unknown address `_otp` has no row with its id. The mail limit does not change the answer, and the 4th request in an
/// hour for one address sends no mail. An odd spelling of the address gets the mail.
#[tokio::test]
async fn otp_request_answers_equal() {
    let auth = TestAuth::start(otp_on()).await;
    let alice =
        auth.make_user_with(ferrobase_auth::test_support::NewTestUser { email: Some("alice@example.com".into()), ..Default::default() });
    let alice = alice.await;
    let (reached, release) = auth.auth().hold_otp_lookup();
    let known = request(&auth, &alice.email).await;
    // The answer is here while the lookup is held.
    let (known_id, known_expires) = issued(&known);
    tokio::task::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the lookup was reached");
    release.send(()).expect("the lookup waits");
    let unknown = request(&auth, "nobody@example.com").await;
    let (unknown_id, unknown_expires) = issued(&unknown);
    assert_eq!(known_expires, unknown_expires, "the same expiry");
    assert_eq!(known_expires, auth.clock().now_ms() + 10 * 60_000, "10 minutes");
    let fields = |reply: &Reply| reply.json().as_object().expect("an object").keys().cloned().collect::<Vec<_>>();
    assert_eq!(fields(&known), fields(&unknown), "the same fields");
    assert_ne!(known_id, unknown_id);
    auth.auth().mails_settled().await;
    let rows: Vec<String> =
        auth.database().auth_read(|conn| conn.prepare("SELECT id FROM _otp")?.query_map([], |row| row.get(0))?.collect()).expect("a read");
    assert_eq!(rows, vec![known_id], "a row for the known address only");
    assert_eq!(otp_mails(&auth, &alice.email).await.len(), 1);
    assert!(auth.mails().await.iter().all(|mail| mail.to != "nobody@example.com"));
    for n in 2..=4 {
        let reply = request(&auth, &alice.email).await;
        assert_eq!(fields(&reply), fields(&known), "request {n}: the same answer");
    }
    assert_eq!(otp_mails(&auth, &alice.email).await.len(), 3, "the 4th request sends no mail");
    auth.clock().advance(61 * MINUTE);
    issued(&request(&auth, " Ａlice@Example.COM ").await);
    assert_eq!(otp_mails(&auth, &alice.email).await.len(), 4, "the odd spelling gets the mail");
}

/// Spec 17 and 28 `otp_sign_in`: the mail holds 6 digits; R23 with the code gives a session with the method `otp`;
/// `email_verified` becomes true; the row is gone, so the code works one time.
#[tokio::test]
async fn otp_sign_in() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth.make_user("member").await;
    let verified = |auth: &TestAuth, user: &str| -> bool {
        let user = user.to_string();
        auth.database()
            .auth_read(move |conn| conn.query_row("SELECT email_verified FROM users WHERE id = ?1", [user], |row| row.get(0)))
            .expect("a read")
    };
    assert!(!verified(&auth, &user.id), "not verified before");
    let (id, code) = code_for(&auth, &user).await;
    let reply = verify(&auth, &id, &code).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    assert!(body["accessToken"].as_str().is_some() && body["refreshToken"].as_str().is_some(), "{body}");
    assert_eq!(body["user"]["id"], user.id.as_str());
    assert_eq!(body["user"]["emailVerified"], true, "{body}");
    assert!(verified(&auth, &user.id), "the code proved the address");
    assert_eq!(otp_rows(&auth, &user.id), 0, "the row is gone");
    let event = auth.events().into_iter().find(|event| event.event == "sign_in" && event.user.as_deref() == Some(&user.id));
    assert!(event.expect("the event sign_in").detail.to_string().contains("otp"), "the method otp");
    assert_eq!(answer(&verify(&auth, &id, &code).await), (401, "invalid_code".to_string()), "one use");
}

/// Spec 17 and 28 `otp_one_live_code`: a second request replaces the row of the first; the first code fails and the
/// second passes.
#[tokio::test]
async fn otp_one_live_code() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth.make_user("member").await;
    let (first_id, first_code) = code_for(&auth, &user).await;
    let (second_id, second_code) = code_for(&auth, &user).await;
    assert_eq!(otp_rows(&auth, &user.id), 1, "one live code");
    assert_eq!(answer(&verify(&auth, &first_id, &first_code).await), (401, "invalid_code".to_string()));
    assert_eq!(verify(&auth, &second_id, &second_code).await.status, 200);
}

/// Spec 17 and 28 `otp_tries`: the 5th wrong code deletes the row; the right code then fails. Each wrong code is the
/// event `sign_in.failed`. The positive control: 4 wrong codes, then the right one passes.
#[tokio::test]
async fn otp_tries() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth.make_user("member").await;
    let (id, code) = code_for(&auth, &user).await;
    for n in 1..=5 {
        assert_eq!(answer(&verify(&auth, &id, &other_code(&code)).await), (401, "invalid_code".to_string()), "wrong code {n}");
    }
    assert_eq!(otp_rows(&auth, &user.id), 0, "the 5th wrong code deleted the row");
    assert_eq!(answer(&verify(&auth, &id, &code).await), (401, "invalid_code".to_string()));
    let failed = auth.events().iter().filter(|event| event.event == "sign_in.failed" && event.user.as_deref() == Some(&user.id)).count();
    assert_eq!(failed, 5, "each wrong code is an event");

    let (id, code) = code_for(&auth, &user).await;
    for _ in 0..4 {
        assert_eq!(answer(&verify(&auth, &id, &other_code(&code)).await), (401, "invalid_code".to_string()));
    }
    assert_eq!(verify(&auth, &id, &code).await.status, 200);
}

/// Spec 17 and 28 `otp_expiry`: a code lives 10 minutes of the clock; the trim then deletes its row. The positive
/// control: a code of 9 minutes passes.
#[tokio::test]
async fn otp_expiry() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth.make_user("member").await;
    let (id, code) = code_for(&auth, &user).await;
    auth.clock().advance(10 * MINUTE);
    assert_eq!(answer(&verify(&auth, &id, &code).await), (401, "invalid_code".to_string()));
    assert_eq!(otp_rows(&auth, &user.id), 1, "the row waits for the trim");
    let report = auth.auth().trim().expect("the trim");
    assert!(report.tokens_deleted >= 1, "{report:?}");
    assert_eq!(otp_rows(&auth, &user.id), 0, "the trim deleted the row");

    let (id, code) = code_for(&auth, &user).await;
    auth.clock().advance(9 * MINUTE);
    assert_eq!(verify(&auth, &id, &code).await.status, 200);
}

/// Spec 17 and 28 `otp_unknown_id`: an unknown `otpId` is `invalid_code`, and class A counts it by the client address:
/// after 30 the next request is `rate_limited`, also with a right code.
#[tokio::test]
async fn otp_unknown_id() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth.make_user("member").await;
    let (id, code) = code_for(&auth, &user).await;
    for n in 1..=30 {
        let unknown = verify(&auth, &format!("{:A>22}", n), "123456").await;
        assert_eq!(answer(&unknown), (401, "invalid_code".to_string()), "unknown id {n}");
    }
    assert_eq!(answer(&verify(&auth, &id, &code).await), (429, "rate_limited".to_string()), "the address is at its limit");
    assert_eq!(otp_rows(&auth, &user.id), 1, "the limit came before the code");
}

/// Spec 17, 19.1 and 28 `mfa_no_bypass` (the OTP part, `otp_with_totp`): a user with TOTP who signs in by OTP gets a
/// pending step `mfa_verify`, never a session; the pending step then takes the TOTP code.
#[tokio::test]
async fn otp_with_totp() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let (id, code) = code_for(&auth, &user).await;
    let reply = verify(&auth, &id, &code).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let body = reply.json();
    assert!(body.get("accessToken").is_none(), "no session: {body}");
    assert_eq!(body["pending"]["purpose"], "mfa_verify", "{body}");
    let pending = body["pending"]["token"].as_str().expect("a pending token");
    auth.clock().advance(Duration::from_secs(30));
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step");
    let code = format!("{:06}", totp::code_at(secret.as_slice(), step));
    let done = auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending, "code": code})).await;
    assert_eq!(done.status, 200, "{done:?}");
    assert_eq!(done.json()["session"]["mfa"], true);
}

/// Spec 17 (D21) and 28 `otp_is_not_a_second_factor`: R24 with an OTP code fails. The positive control: the TOTP code.
#[tokio::test]
async fn otp_is_not_a_second_factor() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let signed = auth.http().post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    let pending = signed.json()["pending"]["token"].as_str().expect("a pending step").to_string();
    let (_, code) = code_for(&auth, &user).await;
    // The TOTP code of a step that is not the OTP code: a step moves the TOTP code, not the OTP code.
    let totp_code = loop {
        auth.clock().advance(Duration::from_secs(30));
        let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step");
        let near: Vec<String> =
            [step - 1, step, step + 1].iter().map(|step| format!("{:06}", totp::code_at(secret.as_slice(), *step))).collect();
        if !near.contains(&code) {
            break near[1].clone();
        }
    };
    let with_otp = auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending, "code": code})).await;
    assert_eq!(answer(&with_otp), (401, "invalid_code".to_string()));
    let with_totp = auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending, "code": totp_code})).await;
    assert_eq!(with_totp.status, 200, "{with_totp:?}");
}

/// Spec 5.2, 17 and 28 `otp_code_is_a_mac`: `code_mac` is HMAC-SHA-256 with the code key over the `otpId` and the code;
/// the row holds no code.
#[tokio::test]
async fn otp_code_is_a_mac() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth.make_user("member").await;
    let (id, code) = code_for(&auth, &user).await;
    let user_id = user.id.clone();
    let (stored_id, stored): (String, Vec<u8>) = auth
        .database()
        .auth_read(move |conn| {
            conn.query_row("SELECT id, code_mac FROM _otp WHERE user = ?1", [user_id], |row| Ok((row.get(0)?, row.get(1)?)))
        })
        .expect("the row");
    assert_eq!(stored_id, id);
    let expected = auth.auth().master().mac_key(MacLabel::Code).mac(&[id.as_bytes(), code.as_bytes()]);
    assert_eq!(stored, expected.to_vec(), "the keyed hash of the id and the code");
    assert!(!stored.windows(6).any(|part| part == code.as_bytes()), "no code in the row");
}

/// Spec 10 and 28 `otp_after_master_rotation`: a live code fails after `key.rotate_master` (its keyed hash used the old
/// sub-key), and a new request works.
#[tokio::test]
async fn otp_after_master_rotation() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth.make_user("member").await;
    let (id, code) = code_for(&auth, &user).await;
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
    assert_eq!(answer(&verify(&auth, &id, &code).await), (401, "invalid_code".to_string()));
    let (id, code) = code_for(&auth, &user).await;
    assert_eq!(verify(&auth, &id, &code).await.status, 200);
}

/// Spec 17: only a user who exists, is not disabled and has accepted the invite gets a code. An invited user and a
/// disabled user get the same answer and no mail; an unknown id of 22 characters stays `invalid_code`.
#[tokio::test]
async fn otp_needs_an_active_user() {
    let auth = TestAuth::start(otp_on()).await;
    let disabled = auth.make_user_with(ferrobase_auth::test_support::NewTestUser { disabled: true, ..Default::default() }).await;
    let invited = auth.make_user_with(ferrobase_auth::test_support::NewTestUser { password: None, ..Default::default() }).await;
    for user in [&disabled, &invited] {
        issued(&request(&auth, &user.email).await);
        assert!(otp_mails(&auth, &user.email).await.is_empty(), "no mail to {}", user.email);
        assert_eq!(otp_rows(&auth, &user.id), 0);
    }
    assert_eq!(answer(&verify(&auth, &test_id("unknown")[..22], "123456").await), (401, "invalid_code".to_string()));
}

/// The ruling after Task 27 (item 1): each change of trust of spec 15.3 also ends the user's live OTP code, in its
/// transaction. After R18 a code that went to the old address does not sign in; after a disable (a trigger, so each
/// path) the code row is gone, and after a re-enable the old code does not sign in. The positive controls: a new code to
/// the new address signs in; a new code after the re-enable signs in.
#[tokio::test]
async fn a_trust_change_ends_the_live_otp_code() {
    let auth = TestAuth::start(otp_on()).await;
    let user = auth
        .make_user_with(ferrobase_auth::test_support::NewTestUser { email: Some("before.move@example.com".into()), ..Default::default() })
        .await;
    let (old_id, old_code) = code_for(&auth, &user).await;
    let signed = auth.sign_in(&user).await;
    let bearer = auth.http().with_bearer(&signed.access_token);
    assert_eq!(bearer.post("/api/auth/email/change/request", &json!({"email": "after.move@example.com"})).await.status, 202);
    auth.auth().mails_settled().await;
    let change = auth
        .mails()
        .await
        .into_iter()
        .rev()
        .find(|mail| mail.to == "after.move@example.com" && mail.kind == MailKind::EmailChange)
        .expect("the change mail");
    let start = change.text.find("fb_email_").expect("a token in the mail");
    let token: String = change.text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    assert_eq!(auth.http().post("/api/auth/email/change/confirm", &json!({"token": token})).await.status, 204);
    assert_eq!(otp_rows(&auth, &user.id), 0, "R18 ended the live code");
    assert_eq!(answer(&verify(&auth, &old_id, &old_code).await), (401, "invalid_code".to_string()), "the old address's code");
    let (new_id, _) = issued(&request(&auth, "after.move@example.com").await);
    let new_code = mailed_code(&auth, "after.move@example.com").await;
    assert_eq!(verify(&auth, &new_id, &new_code).await.status, 200, "the positive control");

    let admin = auth.make_superuser().await;
    let admin = auth.sign_in(&admin).await;
    let other = auth.make_user("member").await;
    let (held_id, held_code) = code_for(&auth, &other).await;
    let patch = |disabled: bool| {
        let body = serde_json::to_vec(&json!({"disabled": disabled})).expect("json");
        let path = format!("/api/auth/admin/users/{}", other.id);
        let http = auth.http().with_bearer(&admin.access_token);
        async move { http.send("PATCH", &path, Some("application/json"), body).await }
    };
    assert_eq!(patch(true).await.status, 200);
    assert_eq!(otp_rows(&auth, &other.id), 0, "a disable ended the live code");
    assert_eq!(patch(false).await.status, 200);
    assert_eq!(answer(&verify(&auth, &held_id, &held_code).await), (401, "invalid_code".to_string()), "the code before the disable");
    let (again_id, again_code) = code_for(&auth, &other).await;
    assert_eq!(verify(&auth, &again_id, &again_code).await.status, 200, "the positive control");
}
