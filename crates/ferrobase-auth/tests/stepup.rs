//! Step-up (spec 19.3; plan Task 26): each `step` route needs a proof of the last `auth.stepUpMinutes`; R8 makes a new
//! proof, and for a user with TOTP it needs the second factor too; a refresh does not renew the proof. No test waits on
//! real time: the server's clock is a `TestClock`.
use std::time::Duration;

use data_encoding::BASE32_NOPAD;
use ferrobase_auth::{
    http::{ROUTES, StepUp},
    mail::MailKind,
    test_provider::TEST_OAUTH_RETURN,
    test_support::{HttpClient, Reply, SettingsPatch, TestAuth, TestUser},
    totp,
};
use ferrobase_data::{Clock as _, UserId};
use serde_json::{Value, json};

/// One minute.
const MINUTE: Duration = Duration::from_secs(60);

/// The status and the error code of `reply` (an empty code for an answer with none).
fn answer(reply: &Reply) -> (u16, String) {
    let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    (reply.status, body["error"]["code"].as_str().unwrap_or_default().to_string())
}

/// A session of `user` that is renewed by its refresh token (R3) before each use: an access token lives 10 minutes, and
/// a test of step-up moves the clock past that.
struct Session {
    refresh: String,
}

impl Session {
    async fn of(auth: &TestAuth, user: &TestUser) -> Session {
        Session { refresh: auth.sign_in(user).await.refresh_token }
    }

    /// A client with a new access token of the session. The refresh does not renew the proof (spec 19.3).
    async fn client(&mut self, auth: &TestAuth) -> HttpClient {
        let reply = auth.http().post("/api/auth/refresh", &json!({"refreshToken": self.refresh})).await;
        assert_eq!(reply.status, 200, "{reply:?}");
        let body = reply.json();
        self.refresh = body["refreshToken"].as_str().expect("a refresh token").to_string();
        auth.http().with_bearer(body["accessToken"].as_str().expect("an access token"))
    }
}

/// The request of the `step` route `id` with the client `client`, on its own target `target` where the route has one.
async fn call(client: &HttpClient, id: &str, target: &str, password: &str) -> Reply {
    let user = format!("/api/auth/admin/users/{target}");
    let send = |method: &'static str, path: String, body: Value| async move {
        client.send(method, &path, Some("application/json"), serde_json::to_vec(&body).expect("JSON")).await
    };
    match id {
        "R12" => send("POST", "/api/auth/password/change".into(), json!({"password": password})).await,
        "R17" => send("POST", "/api/auth/email/change/request".into(), json!({"email": format!("moved.{target}@example.test")})).await,
        "R25" => send("POST", "/api/auth/mfa/enrol/start".into(), json!({})).await,
        "R26" => send("POST", "/api/auth/mfa/enrol/confirm".into(), json!({"code": "000000"})).await,
        "R27" => send("POST", "/api/auth/mfa/disable".into(), json!({})).await,
        "R28" => send("POST", "/api/auth/mfa/recovery-codes".into(), json!({})).await,
        "R30" => send("POST", "/api/auth/tokens".into(), json!({"name": "a script", "scopes": ["read"], "expiresInDays": 30})).await,
        "R43" => send("PATCH", user, json!({"superuser": true})).await,
        "R44" => send("DELETE", user, json!({})).await,
        "R45" => send("POST", format!("{user}/password-reset"), json!({})).await,
        "R46" => send("POST", format!("{user}/mfa-reset"), json!({})).await,
        "R50" => send("PATCH", "/api/auth/admin/settings".into(), json!({"requireMfa": false})).await,
        "R33" => send("POST", "/api/auth/impersonate".into(), json!({"user": target})).await,
        // A `github` provider: no discovery document to read.
        "R52" => {
            let body = json!({"kind": "github", "name": "GitHub", "clientId": "c1", "clientSecret": "s1", "enabled": true});
            send("PUT", "/api/auth/admin/providers/gh".into(), body).await
        }
        "R53" => send("DELETE", "/api/auth/admin/providers/gh".into(), json!({})).await,
        // R34 needs step-up for the purpose `link` only; it reads no provider document.
        "R34" => {
            let (_, challenge) = ferrobase_auth::test_provider::pkce();
            send("POST", "/api/auth/oauth/start".into(), json!({"provider": "gh", "purpose": "link", "clientChallenge": challenge})).await
        }
        "R38" => send("DELETE", format!("/api/auth/identities/{}", "A".repeat(22)), json!({})).await,
        "R54" => send("POST", "/api/auth/app-passwords".into(), json!({"name": "a phone"})).await,
        // A dry run: the step-up check runs, and the root stays.
        "R57" => send("DELETE", "/api/auth/me?dryRun=true".into(), json!({})).await,
        other => panic!("the test has no request for the step route {other}"),
    }
}

/// Spec 19.3 and 28 `step_up_each_route`: each route of `ROUTES` whose `step_up` is not `No` answers `reauth_required`
/// with a proof of 11 minutes, and passes the check with a new proof of R8. The actor is a superuser with no TOTP, so
/// each manager and superuser check passes, and R8 takes the password alone.
#[tokio::test]
async fn step_up_each_route() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.urls.oauthReturn", TEST_OAUTH_RETURN)).await;
    let root = auth.make_superuser().await;
    // A second superuser: the dry run of R57 by the root passes the last-superuser check whatever the other routes did.
    auth.make_superuser().await;
    let mut session = Session::of(&auth, &root).await;
    let mut password = root.password.clone();
    let mut found = Vec::new();
    // The provider of R34 (R52 changes it, and R53 removes it).
    let args = json!({"id": "gh", "kind": "github", "clientId": "c0", "clientSecret": "s0"});
    assert_eq!(auth.control(&json!({"v": 1, "op": "provider.set", "args": args})).await["ok"], true);
    for route in ROUTES.iter().filter(|route| route.step_up != StepUp::No) {
        found.push(route.id);
        let target = auth.make_user("member").await;
        auth.clock().advance(11 * MINUTE);
        let old = session.client(&auth).await;
        let refused = call(&old, route.id, &target.id, "a new long password of the root").await;
        assert_eq!(answer(&refused), (403, "reauth_required".to_string()), "{}: a proof of 11 minutes: {refused:?}", route.id);
        let fresh = session.client(&auth).await;
        let proved = fresh.post("/api/auth/reauth", &json!({"password": password})).await;
        assert_eq!(proved.status, 200, "{}: {proved:?}", route.id);
        let passed = call(&fresh, route.id, &target.id, "a new long password of the root").await;
        assert_ne!(answer(&passed).1, "reauth_required", "{}: a new proof: {passed:?}", route.id);
        assert!(passed.status < 500, "{}: {passed:?}", route.id);
        if route.id == "R12" {
            assert_eq!(passed.status, 204, "{passed:?}");
            "a new long password of the root".clone_into(&mut password);
        }
        match route.id {
            "R52" => assert_eq!(passed.status, 200, "{passed:?}"),
            "R53" => assert_eq!(passed.status, 204, "the row of R52 is deleted: {passed:?}"),
            "R34" => assert_eq!(passed.status, 200, "{passed:?}"),
            "R38" => assert_eq!(answer(&passed), (404, "not_found".to_string()), "no such identity: {passed:?}"),
            "R54" => assert_eq!(passed.status, 200, "{passed:?}"),
            // The second superuser of the test lets the last-superuser check pass; the dry run deletes nothing.
            "R57" => assert_eq!((passed.status, &passed.json()["dryRun"]), (200, &json!(true)), "{passed:?}"),
            _ => {}
        }
    }
    let sign_in = ROUTES.iter().find(|route| route.id == "R34").expect("R34");
    assert_eq!(sign_in.step_up, StepUp::FieldIs("purpose", "link"), "R34 needs step-up for a link only");
    for id in [
        "R12", "R17", "R25", "R26", "R27", "R28", "R30", "R33", "R34", "R38", "R43", "R44", "R45", "R46", "R50", "R52", "R53", "R54", "R57",
    ] {
        assert!(found.contains(&id), "{id} is a step route: {found:?}");
    }
}

/// The six digits of the TOTP code of `secret` at the server's time, one step later than the last use.
fn fresh_code(auth: &TestAuth, secret: &[u8]) -> String {
    auth.clock().advance(Duration::from_secs(30));
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step");
    format!("{:06}", totp::code_at(secret, step))
}

/// A code that is not the code of the steps -1, 0 and +1 of `secret` now.
fn wrong_code(auth: &TestAuth, secret: &[u8]) -> String {
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step");
    let near: Vec<u32> = [step - 1, step, step + 1].iter().map(|step| totp::code_at(secret, *step)).collect();
    format!("{:06}", (0..1_000_000).find(|code| !near.contains(code)).expect("a wrong code"))
}

/// A session of an enrolled user, through R2 and R24.
async fn session_with_totp(auth: &TestAuth, user: &TestUser, secret: &[u8]) -> Session {
    let reply = auth.http().post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    let pending = reply.json()["pending"]["token"].as_str().unwrap_or_else(|| panic!("a pending step: {reply:?}")).to_string();
    let verified = auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending, "code": fresh_code(auth, secret)})).await;
    assert_eq!(verified.status, 200, "{verified:?}");
    Session { refresh: verified.json()["refreshToken"].as_str().expect("a refresh token").to_string() }
}

/// Spec 19.3 and 28 `step_up_needs_the_second_factor`: R8 with the password only, for a user with TOTP, is
/// `invalid_code`, and so is a wrong TOTP code; neither makes a proof. A recovery code passes and is used (the event
/// `mfa.recovery_used` and the notice mail); a TOTP code passes. After either, R27 and R28 take the session (a proof of
/// both factors). A user with no TOTP passes with the password alone (the positive control of the password path).
#[tokio::test]
async fn step_up_needs_the_second_factor() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let id = UserId::from(user.id.clone());
    let codes = ferrobase_auth::recovery::make_set(auth.auth(), &id).await.expect("the codes");
    let mut session = session_with_totp(&auth, &user, secret.as_slice()).await;
    auth.clock().advance(11 * MINUTE);
    let client = session.client(&auth).await;
    let reauth = |body: Value| {
        let client = client.clone();
        async move { client.post("/api/auth/reauth", &body).await }
    };
    for (what, body) in [
        ("the password only", json!({"password": user.password})),
        ("a wrong TOTP code", json!({"password": user.password, "totp": wrong_code(&auth, secret.as_slice())})),
        ("a wrong recovery code", json!({"password": user.password, "recoveryCode": "0-AAAAA-AAAAA"})),
    ] {
        assert_eq!(answer(&reauth(body).await), (401, "invalid_code".to_string()), "{what}");
        let step = client.post("/api/auth/mfa/recovery-codes", &json!({})).await;
        assert_eq!(answer(&step), (403, "reauth_required".to_string()), "{what} made no proof");
    }
    let wrong_password = reauth(json!({"password": "not the password", "totp": fresh_code(&auth, secret.as_slice())})).await;
    assert_eq!(answer(&wrong_password), (401, "invalid_credentials".to_string()));

    let recovered = reauth(json!({"password": user.password, "recoveryCode": codes[3]})).await;
    assert_eq!(recovered.status, 200, "{recovered:?}");
    assert_eq!(ferrobase_auth::recovery::left(auth.auth(), &id).expect("left"), 9, "the code is used");
    assert!(auth.events().iter().any(|event| event.event == "mfa.recovery_used" && event.user.as_deref() == Some(&user.id)));
    auth.mail_events_settled().await;
    assert!(auth.mails().await.iter().any(|mail| mail.kind == MailKind::RecoveryUsed && mail.to == user.email), "the notice mail");
    let again = reauth(json!({"password": user.password, "recoveryCode": codes[3]})).await;
    assert_eq!(answer(&again), (401, "invalid_code".to_string()), "a recovery code works one time");
    let codes_reply = client.post("/api/auth/mfa/recovery-codes", &json!({})).await;
    assert_eq!(codes_reply.status, 200, "R28 takes a proof of both factors: {codes_reply:?}");

    auth.clock().advance(11 * MINUTE);
    let client = session.client(&auth).await;
    let totp = client.post("/api/auth/reauth", &json!({"password": user.password, "totp": fresh_code(&auth, secret.as_slice())})).await;
    assert_eq!(totp.status, 200, "{totp:?}");
    let off = client.post("/api/auth/mfa/disable", &json!({})).await;
    assert_eq!(off.status, 204, "R27 takes a proof of both factors: {off:?}");

    let plain = auth.make_user("member").await;
    let mut plain_session = Session::of(&auth, &plain).await;
    auth.clock().advance(11 * MINUTE);
    let client = plain_session.client(&auth).await;
    assert_eq!(client.post("/api/auth/reauth", &json!({"password": plain.password})).await.status, 200, "no TOTP: the password");
}

/// Review 25, item 1, on R8: the wrong second-factor codes of R8 count in the user's counter in the database. At the
/// account limit, R8 and R2 answer `rate_limited`, also with the right code. The positive control: after the window,
/// the right code passes.
#[tokio::test]
async fn step_up_codes_count_in_the_lock() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let mut session = session_with_totp(&auth, &user, secret.as_slice()).await;
    let client = session.client(&auth).await;
    for n in 1..=10 {
        let wrong =
            client.post("/api/auth/reauth", &json!({"password": user.password, "totp": wrong_code(&auth, secret.as_slice())})).await;
        assert_eq!(answer(&wrong), (401, "invalid_code".to_string()), "wrong code {n}");
    }
    let right = client.post("/api/auth/reauth", &json!({"password": user.password, "totp": fresh_code(&auth, secret.as_slice())})).await;
    assert_eq!(answer(&right), (429, "rate_limited".to_string()), "{right:?}");
    let sign_in = auth.http().post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    assert_eq!(answer(&sign_in), (429, "rate_limited".to_string()));
    auth.clock().advance(15 * MINUTE);
    let client = session.client(&auth).await;
    let right = client.post("/api/auth/reauth", &json!({"password": user.password, "totp": fresh_code(&auth, secret.as_slice())})).await;
    assert_eq!(right.status, 200, "{right:?}");
}

/// Review 26, item 1 (probe P5): for a user with TOTP, each `step` route needs a proof that had the second factor, not
/// only R27 and R28. Session A has a proof of the password only; session B enrols TOTP with R26. Then R12 and R17 from A
/// are `reauth_required`, and R26 set A's `proved_at` to 0. The same holds for a user whose enrolment came by another
/// path (no R26 cleared the proof). The positive control: R8 with the password and a TOTP code, then R12 passes.
#[tokio::test]
async fn step_routes_need_the_second_factor_after_an_enrolment() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let a_signed = auth.sign_in(&user).await;
    let a = auth.http().with_bearer(&a_signed.access_token);
    let b = auth.http().with_bearer(&auth.sign_in(&user).await.access_token);
    let started = b.post("/api/auth/mfa/enrol/start", &json!({})).await;
    let secret = BASE32_NOPAD.decode(started.json()["secret"].as_str().expect("a secret").as_bytes()).expect("base32");
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step");
    let done = b.post("/api/auth/mfa/enrol/confirm", &json!({"code": format!("{:06}", totp::code_at(&secret, step))})).await;
    assert_eq!(done.status, 200, "{done:?}");
    let session = a_signed.session.clone();
    let proved_at: i64 = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT proved_at FROM _sessions WHERE id = ?1", [session], |row| row.get(0)))
        .expect("a read");
    assert_eq!(proved_at, 0, "R26 cleared the proof of the other session");
    let routes = [
        ("R12", "/api/auth/password/change", json!({"password": "a brand new long password 42"})),
        ("R17", "/api/auth/email/change/request", json!({"email": "moved.a@example.test"})),
    ];
    for (what, path, body) in &routes {
        assert_eq!(answer(&a.post(path, body).await), (403, "reauth_required".to_string()), "{what} from session A");
    }

    let other = auth.make_user("member").await;
    let other_client = auth.http().with_bearer(&auth.sign_in(&other).await.access_token);
    auth.enrol_totp(&other.id).await;
    for (what, path, body) in &routes {
        let reply = other_client.post(path, body).await;
        assert_eq!(answer(&reply), (403, "reauth_required".to_string()), "{what}: an enrolment of another path");
    }

    let proved = a.post("/api/auth/reauth", &json!({"password": user.password, "totp": fresh_code(&auth, &secret)})).await;
    assert_eq!(proved.status, 200, "{proved:?}");
    let changed = a.post("/api/auth/password/change", &json!({"password": "a brand new long password 42"})).await;
    assert_eq!(changed.status, 204, "{changed:?}");
}

/// Review 26, item 3 (probe P1): while the wrong second-factor codes of a user are at the limit, a TOTP code is not
/// checked, but a right recovery code is (its own Argon2 hash bounds the guesses: 50 bits), and it clears the lock. R2
/// then answers in the form of a class A limit, so the answer does not show that the user has TOTP. The lock comes from
/// two pending steps with 5 wrong codes each (R24 does not count in the class A maps).
#[tokio::test]
async fn a_recovery_code_opens_the_second_factor_lock() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let codes = ferrobase_auth::recovery::make_set(auth.auth(), &UserId::from(user.id.clone())).await.expect("the codes");
    let mut session = session_with_totp(&auth, &user, secret.as_slice()).await;
    let sign_in = || {
        let (http, body) = (auth.http(), json!({"name": user.email, "password": user.password}));
        async move { http.post("/api/auth/sign-in", &body).await }
    };
    for _ in 0..2 {
        let pending = sign_in().await.json()["pending"]["token"].as_str().expect("a pending step").to_string();
        for _ in 0..5 {
            let wrong = json!({"pending": pending, "code": wrong_code(&auth, secret.as_slice())});
            assert_eq!(answer(&auth.http().post("/api/auth/mfa/verify", &wrong).await), (401, "invalid_code".to_string()));
        }
    }
    let locked = sign_in().await;
    assert_eq!(answer(&locked), (429, "rate_limited".to_string()), "{locked:?}");
    let body = locked.json();
    assert!(body["error"]["retryAfter"].as_u64().is_some() || locked.header("retry-after").is_some(), "{locked:?}");
    let keys: Vec<&String> = body["error"].as_object().expect("an error").keys().collect();
    let other = auth.make_user("member").await;
    let mut class_a = None;
    for _ in 0..11 {
        class_a = Some(auth.http().post("/api/auth/sign-in", &json!({"name": other.email, "password": "not the password"})).await);
    }
    let class_a = class_a.expect("an answer");
    assert_eq!(answer(&class_a), (429, "rate_limited".to_string()), "{class_a:?}");
    assert_eq!(class_a.json()["error"].as_object().expect("an error").keys().collect::<Vec<_>>(), keys, "the same form");

    let client = session.client(&auth).await;
    let totp = client.post("/api/auth/reauth", &json!({"password": user.password, "totp": fresh_code(&auth, secret.as_slice())})).await;
    assert_eq!(answer(&totp), (429, "rate_limited".to_string()), "a TOTP code stays locked: {totp:?}");
    let recovered = client.post("/api/auth/reauth", &json!({"password": user.password, "recoveryCode": codes[0]})).await;
    assert_eq!(recovered.status, 200, "a right recovery code is checked while locked: {recovered:?}");
    let open = sign_in().await;
    assert!(open.json()["pending"]["token"].as_str().is_some(), "the lock is cleared: {open:?}");
}

/// R22 for `email`, and the `otpId` and the code of its mail.
async fn otp_code(auth: &TestAuth, email: &str) -> (String, String) {
    let reply = auth.http().post("/api/auth/otp/request", &json!({"email": email})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let id = reply.json()["otpId"].as_str().expect("an otpId").to_string();
    auth.auth().mails_settled().await;
    let mails = auth.mails().await;
    let mail = mails.iter().rev().find(|mail| mail.to == email && mail.kind == MailKind::Otp).expect("the OTP mail");
    let code = mail.text.split(|c: char| !c.is_ascii_digit()).find(|run| run.len() == 6).expect("the code").to_string();
    (id, code)
}

/// Spec 19.3 and 28 `step_up_with_otp`: a user with no password (a provider identity) signs in by OTP and proves again
/// in R8 with an OTP code; a wrong code is `invalid_code` and makes no proof. A user with a password proves with the
/// password: R8 with an OTP code is `invalid_code` for that user, and the code stays.
#[tokio::test]
async fn step_up_with_otp() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.otp.enabled", "true")).await;
    let user = auth.make_user_with(ferrobase_auth::test_support::NewTestUser { password: None, ..Default::default() }).await;
    let (id, now) = (user.id.clone(), auth.clock().now_ms());
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute(
                "INSERT INTO _oauth_identities (issuer, subject, provider, user, created_at) \
                 VALUES ('https://issuer.example.test', 'subject-1', 'test', ?1, ?2)",
                rusqlite::params![id, now],
            )?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the identity");
    let (otp_id, code) = otp_code(&auth, &user.email).await;
    let signed = auth.http().post("/api/auth/otp/verify", &json!({"otpId": otp_id, "code": code})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    let mut session = Session { refresh: signed.json()["refreshToken"].as_str().expect("a refresh token").to_string() };
    auth.clock().advance(11 * MINUTE);
    let client = session.client(&auth).await;
    let change = json!({"email": "moved.otp@example.test"});
    assert_eq!(answer(&client.post("/api/auth/email/change/request", &change).await), (403, "reauth_required".to_string()));
    let (otp_id, code) = otp_code(&auth, &user.email).await;
    let wrong = client
        .post(
            "/api/auth/reauth",
            &json!({"otpId": otp_id, "code": format!("{:06}", (code.parse::<u32>().expect("digits") + 1) % 1_000_000)}),
        )
        .await;
    assert_eq!(answer(&wrong), (401, "invalid_code".to_string()), "{wrong:?}");
    assert_eq!(answer(&client.post("/api/auth/email/change/request", &change).await), (403, "reauth_required".to_string()), "no proof");
    let proved = client.post("/api/auth/reauth", &json!({"otpId": otp_id, "code": code})).await;
    assert_eq!(proved.status, 200, "{proved:?}");
    assert_eq!(client.post("/api/auth/email/change/request", &change).await.status, 202, "the proof of the OTP code");

    let with_password = auth.make_user("member").await;
    let mut other = Session::of(&auth, &with_password).await;
    let other_client = other.client(&auth).await;
    let (otp_id, code) = otp_code(&auth, &with_password.email).await;
    let refused = other_client.post("/api/auth/reauth", &json!({"otpId": otp_id, "code": code})).await;
    assert_eq!(answer(&refused), (401, "invalid_code".to_string()), "a user with a password proves with it");
    let signed = auth.http().post("/api/auth/otp/verify", &json!({"otpId": otp_id, "code": code})).await;
    assert_eq!(signed.status, 200, "the code stays for a sign-in: {signed:?}");
}

/// Review 27, item 4 (probe Q5): R8 with an OTP code and no second factor, for a user with TOTP, is `invalid_code`
/// before the code is used: the code stays. The positive control: R8 with the same OTP code and the TOTP code makes a
/// proof.
#[tokio::test]
async fn reauth_with_otp_and_no_second_factor_keeps_the_code() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.otp.enabled", "true")).await;
    let user = auth.make_user_with(ferrobase_auth::test_support::NewTestUser { password: None, ..Default::default() }).await;
    let (id, now) = (user.id.clone(), auth.clock().now_ms());
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute(
                "INSERT INTO _oauth_identities (issuer, subject, provider, user, created_at) \
                 VALUES ('https://issuer.example.test', 'subject-2', 'test', ?1, ?2)",
                rusqlite::params![id, now],
            )?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the identity");
    let secret = auth.enrol_totp(&user.id).await;
    let totp_now = |auth: &TestAuth| {
        let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step");
        format!("{:06}", totp::code_at(secret.as_slice(), step))
    };
    let (otp_id, code) = otp_code(&auth, &user.email).await;
    let pending = auth.http().post("/api/auth/otp/verify", &json!({"otpId": otp_id, "code": code})).await;
    let pending = pending.json()["pending"]["token"].as_str().expect("a pending step").to_string();
    auth.clock().advance(Duration::from_secs(30));
    let signed = auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending, "code": totp_now(&auth)})).await;
    assert_eq!(signed.status, 200, "{signed:?}");
    let client = auth.http().with_bearer(signed.json()["accessToken"].as_str().expect("an access token"));
    let (otp_id, code) = otp_code(&auth, &user.email).await;
    let refused = client.post("/api/auth/reauth", &json!({"otpId": otp_id, "code": code})).await;
    assert_eq!(answer(&refused), (401, "invalid_code".to_string()), "no second factor");
    auth.clock().advance(Duration::from_secs(30));
    let proved = client.post("/api/auth/reauth", &json!({"otpId": otp_id, "code": code, "totp": totp_now(&auth)})).await;
    assert_eq!(proved.status, 200, "the code stayed, and with the second factor it proves: {proved:?}");
}

/// Spec 19.3 and 28: a refresh does not renew the proof. After 11 minutes and a refresh, a `step` route is
/// `reauth_required`; the positive control: R8 then makes a proof and the route passes.
#[tokio::test]
async fn refresh_does_not_renew_the_proof() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let mut session = Session::of(&auth, &user).await;
    auth.clock().advance(11 * MINUTE);
    let client = session.client(&auth).await;
    let me = client.get("/api/auth/me").await;
    assert_eq!(me.status, 200, "the refreshed token works: {me:?}");
    let refused = client.post("/api/auth/mfa/disable", &json!({})).await;
    assert_eq!(answer(&refused), (403, "reauth_required".to_string()));
    let again = session.client(&auth).await;
    assert_eq!(answer(&again.post("/api/auth/mfa/disable", &json!({})).await), (403, "reauth_required".to_string()), "a second refresh");
    assert_eq!(again.post("/api/auth/reauth", &json!({"password": user.password})).await.status, 200);
    assert_eq!(again.post("/api/auth/mfa/disable", &json!({})).await.status, 204);
}
