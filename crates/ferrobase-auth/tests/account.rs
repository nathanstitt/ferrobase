//! The account routes R5 to R11 and step-up (spec 12.1, 19.3, 23): the own profile, the rename, the list and the end
//! of sessions, the own events, sign-out everywhere, and the proof of R8. No test waits on real time: the server's
//! clock is a `TestClock` that the test moves.
use std::{
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};

use ferrobase_auth::{
    Actor,
    http::address::limit_key,
    secrets::MacLabel,
    test_support::{Reply, SettingsPatch, Signed, TestAuth},
    throttle::{LimitClass, ThrottleKey},
};
use ferrobase_data::{Clock as _, UserId};
use serde_json::{Value, json};

const MINUTE: Duration = Duration::from_secs(60);

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json")
}

async fn whoami(auth: &TestAuth, access: &str) -> Reply {
    auth.http().with_bearer(access).post("/api/auth/_test/whoami", &json!({})).await
}

/// R3 with the refresh token of `signed` in the body: the new access token; `signed` keeps the new refresh token.
async fn refreshed_access(auth: &TestAuth, signed: &mut Signed) -> String {
    let reply = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    signed.refresh_token = reply.json()["refreshToken"].as_str().expect("refreshToken").to_string();
    reply.json()["accessToken"].as_str().expect("accessToken").to_string()
}

/// R6 and R7: the own profile, and a rename that writes the event `user.renamed`.
#[tokio::test]
async fn me_and_profile() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let me = auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "{me:?}");
    let view = me.json();
    assert_eq!(view["user"]["id"], user.id.as_str());
    assert_eq!(view["user"]["email"], user.email.as_str());
    assert_eq!(view["user"]["role"], "member");
    assert_eq!(view["user"]["superuser"], false);
    assert_eq!(view["session"]["id"], signed.session.as_str());
    assert_eq!(view["session"]["kind"], "user");
    assert_eq!(view["session"]["mfa"], false);
    assert_eq!(view["session"]["provedAt"], auth.clock().now_ms());
    assert_eq!(view["mfa"], json!({"enrolled": false, "required": false, "recoveryCodesLeft": 0}));
    assert_eq!(view["hasPassword"], true);
    assert_eq!(view["identities"], json!([]));
    let anonymous = auth.http().get("/api/auth/me").await;
    assert_eq!((anonymous.status, code(&anonymous).as_str()), (401, "invalid_token"));

    let rename = |name: Value| {
        let client = auth.http().with_bearer(&signed.access_token);
        async move { client.send("PATCH", "/api/auth/me", Some("application/json"), body(&json!({"name": name}))).await }
    };
    let renamed = rename(json!("Alice Liddell")).await;
    assert_eq!(renamed.status, 200, "{renamed:?}");
    assert_eq!(renamed.json()["user"]["name"], "Alice Liddell");
    let me = auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await;
    assert_eq!(me.json()["user"]["name"], "Alice Liddell");
    let events: Vec<_> = auth.events().into_iter().filter(|event| event.event == "user.renamed").collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].user.as_deref(), Some(user.id.as_str()));
    assert_eq!(events[0].actor.as_deref(), Some(user.id.as_str()));
    assert_eq!(events[0].detail["old"], "");
    assert_eq!(events[0].detail["new"], "Alice Liddell");
    // A name of more than 200 characters, or with a control character, is refused and changes nothing.
    for refused in [json!("n".repeat(201)), json!("a\u{0}b"), json!(5)] {
        let reply = rename(refused.clone()).await;
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_request"), "{refused}");
    }
    assert_eq!(rename(json!("n".repeat(200))).await.status, 200, "200 characters pass");
}

/// R9 and R10: the live sessions of the caller; the end of one of them; another user's session is `not_found`.
#[tokio::test]
async fn sessions_list_and_end() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let other = auth.make_user("member").await;
    let first = auth.sign_in(&user).await;
    let second = auth.sign_in(&user).await;
    let theirs = auth.sign_in(&other).await;
    let list = auth.http().with_bearer(&first.access_token).get("/api/auth/sessions").await;
    assert_eq!(list.status, 200, "{list:?}");
    let sessions = list.json()["sessions"].as_array().expect("sessions").clone();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    let current: Vec<&Value> = sessions.iter().filter(|session| session["current"] == true).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["id"], first.session.as_str());
    for session in &sessions {
        assert_eq!(session["kind"], "user");
        assert_eq!(session["method"], "password");
        assert_eq!(session["ip"], "127.0.0.0/24");
        assert_eq!(session["mfa"], false);
        assert!(session["createdAt"].is_i64() && session["lastUsedAt"].is_i64() && session["userAgent"].is_string(), "{session}");
    }
    assert!(sessions.iter().all(|session| session["id"] != theirs.session.as_str()), "only the own sessions");

    let end = |session: &str, bearer: &str| {
        let client = auth.http().with_bearer(bearer);
        let path = format!("/api/auth/sessions/{session}");
        async move { client.send("DELETE", &path, Some("application/json"), Vec::new()).await }
    };
    let refused = end(&theirs.session, &first.access_token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (404, "not_found"), "another user's session");
    assert_eq!(whoami(&auth, &theirs.access_token).await.status, 200, "and it stays");
    let ended = end(&second.session, &first.access_token).await;
    assert_eq!(ended.status, 204, "{ended:?}");
    let gone = whoami(&auth, &second.access_token).await;
    assert_eq!((gone.status, code(&gone).as_str()), (401, "session_ended"));
    let again = end(&second.session, &first.access_token).await;
    assert_eq!((again.status, code(&again).as_str()), (404, "not_found"), "an ended session");
    let list = auth.http().with_bearer(&first.access_token).get("/api/auth/sessions").await;
    assert_eq!(list.json()["sessions"].as_array().map(Vec::len), Some(1));
    let events: Vec<_> =
        auth.events().into_iter().filter(|event| event.event == "sign_out" && event.session.as_deref() == Some(&second.session)).collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].actor.as_deref(), Some(user.id.as_str()));
}

/// R11: the caller's own events, newest first, in pages by `before`.
#[tokio::test]
async fn own_events() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let other = auth.make_user("member").await;
    auth.sign_in(&other).await;
    let mut last = None;
    for _ in 0..5 {
        last = Some(auth.sign_in(&user).await);
    }
    let signed = last.expect("a session");
    auth.sign_in(&other).await;
    let own: Vec<i64> = auth.events().iter().rev().filter(|event| event.user.as_deref() == Some(&user.id)).map(|event| event.id).collect();
    assert_eq!(own.len(), 5, "five sign-ins");
    let mut seen = Vec::new();
    let mut path = "/api/auth/events?limit=2".to_string();
    loop {
        let page = auth.http().with_bearer(&signed.access_token).get(&path).await;
        assert_eq!(page.status, 200, "{page:?}");
        let page = page.json();
        let events = page["events"].as_array().expect("events");
        assert!(events.len() <= 2);
        for event in events {
            assert_eq!(event["event"], "sign_in");
            assert_eq!(event["ip"], "127.0.0.0/24");
            seen.push(event["id"].as_i64().expect("id"));
        }
        match page["next"].as_i64() {
            Some(next) => path = format!("/api/auth/events?limit=2&before={next}"),
            None => break,
        }
    }
    assert_eq!(seen, own, "each own event, newest first, and no other user's");
    let all = auth.http().with_bearer(&signed.access_token).get("/api/auth/events").await;
    assert_eq!(all.json()["events"].as_array().map(Vec::len), Some(5));
    assert_eq!(all.json()["next"], Value::Null);
}

/// R5: each session of the user ends; another user's session stays.
#[tokio::test]
async fn sign_out_all() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let other = auth.make_user("member").await;
    let first = auth.sign_in(&user).await;
    let second = auth.sign_in(&user).await;
    let theirs = auth.sign_in(&other).await;
    let out = auth.http().with_bearer(&first.access_token).post("/api/auth/sign-out-all", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    for signed in [&first, &second] {
        let reply = whoami(&auth, &signed.access_token).await;
        assert_eq!((reply.status, code(&reply).as_str()), (401, "session_ended"));
        let refresh = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
        assert_eq!((refresh.status, code(&refresh).as_str()), (401, "invalid_refresh"));
    }
    assert_eq!(whoami(&auth, &theirs.access_token).await.status, 200);
    let events: Vec<_> = auth.events().into_iter().filter(|event| event.event == "sign_out.all").collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].user.as_deref(), Some(user.id.as_str()));
    assert_eq!(events[0].actor.as_deref(), Some(user.id.as_str()));
    assert_eq!(events[0].detail["apiTokens"], false);
}

/// The actor of a request is read from the session row: the user's superuser flag and role (decision P5). R4 with a
/// bearer, and R4 with a refresh token, both record the user as the actor.
#[tokio::test]
async fn the_actor_comes_from_the_session_row() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let superuser = auth.make_superuser().await;
    let signed = auth.sign_in(&superuser).await;
    let actor = auth.auth().actor_of(&signed.session).expect("the read");
    assert_eq!(
        actor,
        Some(Actor::User {
            id: UserId::from(superuser.id.as_str()),
            session: signed.session.clone(),
            superuser: true,
            role: "member".into(),
            api_token: false,
        })
    );
    let member = auth.make_user("guest").await;
    let by_refresh = auth.sign_in(&member).await;
    assert_eq!(
        auth.auth().actor_of(&by_refresh.session).expect("the read"),
        Some(Actor::User {
            id: UserId::from(member.id.as_str()),
            session: by_refresh.session.clone(),
            superuser: false,
            role: "guest".into(),
            api_token: false,
        })
    );
    assert_eq!(auth.auth().actor_of("AAAAAAAAAAAAAAAAAAAAAA").expect("the read"), None, "no such session");
    assert_eq!(auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out", &json!({})).await.status, 204);
    assert_eq!(auth.http().post("/api/auth/sign-out", &json!({"refreshToken": by_refresh.refresh_token})).await.status, 204);
    let outs: Vec<_> = auth.events().into_iter().filter(|event| event.event == "sign_out").collect();
    assert_eq!(outs.len(), 2, "{outs:?}");
    assert_eq!(outs[0].actor.as_deref(), Some(superuser.id.as_str()));
    assert_eq!(outs[1].actor.as_deref(), Some(member.id.as_str()), "a refresh token signs out as its user, not as the system");
}

/// R8 and spec 19.3: the sign-in is a proof; a `step` route needs a proof of the last 10 minutes; a refresh does not
/// renew it; R8 with the password does; a wrong password counts in class A.
#[tokio::test]
async fn step_up_password() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let mut signed = auth.sign_in(&user).await;
    let step = |access: String| {
        let client = auth.http().with_bearer(&access);
        async move { client.post("/api/auth/_test/step", &json!({})).await }
    };
    assert_eq!(step(signed.access_token.clone()).await.status, 200, "the sign-in is a proof");
    auth.clock().advance(11 * MINUTE);
    let access = refreshed_access(&auth, &mut signed).await;
    let old = step(access.clone()).await;
    assert_eq!((old.status, code(&old).as_str()), (403, "reauth_required"), "a refresh does not renew the proof");

    let reauth = |password: &str| {
        let client = auth.http().with_bearer(&access);
        let password = password.to_string();
        async move { client.post("/api/auth/reauth", &json!({"password": password})).await }
    };
    let wrong = reauth("not the password of this user").await;
    assert_eq!((wrong.status, code(&wrong).as_str()), (401, "invalid_credentials"));
    let throttle = auth.auth().throttle();
    let name = auth.auth().master().mac_key(MacLabel::Throttle).mac(&[b"name", user.email.as_bytes()]);
    assert_eq!(throttle.len(LimitClass::A, &ThrottleKey::Name(name)), 1, "the account counts the failure");
    let address = ThrottleKey::Address(limit_key(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert_eq!(throttle.len(LimitClass::A, &address), 1, "the address counts the failure");
    assert_eq!(step(access.clone()).await.status, 403, "a failure is no proof");

    let right = reauth(&user.password).await;
    assert_eq!(right.status, 200, "{right:?}");
    let now = auth.clock().now_ms();
    assert_eq!(right.json(), json!({"provedAt": now, "validUntil": now + 10 * 60 * 1000}));
    assert_eq!(step(access.clone()).await.status, 200, "R8 renews the proof");
    // The proof keeps for 10 minutes; at 11 it is old.
    auth.clock().advance(9 * MINUTE);
    assert_eq!(step(access.clone()).await.status, 200);
    auth.clock().advance(2 * MINUTE);
    let access = refreshed_access(&auth, &mut signed).await;
    let late = step(access).await;
    assert_eq!((late.status, code(&late).as_str()), (403, "reauth_required"));
    // R8 needs a bearer.
    let anonymous = auth.http().post("/api/auth/reauth", &json!({"password": user.password})).await;
    assert_eq!((anonymous.status, code(&anonymous).as_str()), (401, "invalid_token"));
}

/// Review 10, item 5 (probe F5): a proof "in the future" (the clock went back after it) is no proof: its age is never
/// negative.
#[tokio::test]
async fn a_proof_from_the_future_is_no_proof() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let mut signed = auth.sign_in(&user).await;
    let step = |access: String| {
        let client = auth.http().with_bearer(&access);
        async move { client.post("/api/auth/_test/step", &json!({})).await }
    };
    assert_eq!(step(signed.access_token.clone()).await.status, 200, "the positive control: the sign-in is a proof");
    let now = auth.clock().now_ms();
    auth.clock().set(now - 60 * 60 * 1000);
    let access = refreshed_access(&auth, &mut signed).await;
    let refused = step(access).await;
    assert_eq!((refused.status, code(&refused).as_str()), (403, "reauth_required"), "{refused:?}");
}

/// Review 10, item 7 and spec 19.1: R5 ends the user's pending steps.
#[tokio::test]
async fn sign_out_all_ends_pending_steps() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let other = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let now = auth.clock().now_ms();
    for (n, who) in [&user.id, &other.id].into_iter().enumerate() {
        let who = who.clone();
        auth.database()
            .system_write(Vec::new(), move |tx| {
                tx.execute(
                    "INSERT INTO _pending (hash, user, purpose, method, tries, created_at, expires_at) \
                     VALUES (?1, ?2, 'mfa_verify', 'password', 0, ?3, ?4)",
                    rusqlite::params![vec![u8::try_from(n).unwrap_or(0); 32], who, now, now + 600_000],
                )?;
                Ok(())
            })
            .expect("a pending step");
    }
    let pending = |who: &str| -> i64 {
        let who = who.to_string();
        auth.database()
            .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _pending WHERE user = ?1", [who], |r| r.get(0)))
            .expect("count")
    };
    assert_eq!(pending(&user.id), 1);
    let out = auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out-all", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_eq!(pending(&user.id), 0, "the user's pending steps end");
    assert_eq!(pending(&other.id), 1, "another user's step stays");
}

/// Review 10, item 8: R7 refuses an empty name and a body with a key two times.
#[tokio::test]
async fn rename_refuses_an_empty_name_and_duplicate_keys() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let patch = |bytes: &[u8]| {
        let client = auth.http().with_bearer(&signed.access_token);
        let bytes = bytes.to_vec();
        async move { client.send("PATCH", "/api/auth/me", Some("application/json"), bytes).await }
    };
    for bad in [&br#"{"name":""}"#[..], br#"{"name":"a","name":"b"}"#, br#"{"name":"a","x":{"k":1,"k":2}}"#] {
        let reply = patch(bad).await;
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_request"), "{}: {reply:?}", String::from_utf8_lossy(bad));
    }
    let ok = patch(br#"{"name":"a"}"#).await;
    assert_eq!(ok.status, 200, "the positive control: {ok:?}");
}

/// Review 10, item 6: an impersonation session may call R4, R6 and R9 only (`ROUTES.impersonation`); R9 shows only its
/// own row. The kind comes from the session, not from a fixed value.
#[tokio::test]
async fn impersonation_sessions_call_only_their_routes() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let superuser = auth.make_superuser().await;
    let target = auth.make_user("member").await;
    let own = auth.sign_in(&target).await;
    let acting = auth.impersonation_session(&target, &superuser).await;
    let whoami = whoami(&auth, &acting.access_token).await;
    assert_eq!(whoami.json()["kind"], "impersonation", "{whoami:?}");
    let client = || auth.http().with_bearer(&acting.access_token);
    let me = client().get("/api/auth/me").await;
    assert_eq!(me.status, 200, "R6: {me:?}");
    let list = client().get("/api/auth/sessions").await;
    assert_eq!(list.status, 200, "R9: {list:?}");
    let rows = list.json()["sessions"].as_array().expect("sessions").clone();
    assert_eq!(rows.len(), 1, "only its own row: {rows:?}");
    assert_eq!(rows[0]["id"], acting.session.as_str());
    let refused = [
        ("R5", client().post("/api/auth/sign-out-all", &json!({})).await),
        ("R7", client().send("PATCH", "/api/auth/me", Some("application/json"), body(&json!({"name": "x"}))).await),
        ("R8", client().post("/api/auth/reauth", &json!({"password": target.password})).await),
        ("R10", client().send("DELETE", &format!("/api/auth/sessions/{}", own.session), Some("application/json"), Vec::new()).await),
        ("R11", client().get("/api/auth/events").await),
    ];
    for (route, reply) in &refused {
        assert_eq!((reply.status, code(reply).as_str()), (403, "not_allowed"), "{route}: {reply:?}");
    }
    assert_eq!(super_whoami(&auth, &own.access_token).await, 200, "the target's own session is not touched");
    let out = client().post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "R4: {out:?}");
}

async fn super_whoami(auth: &TestAuth, access: &str) -> u16 {
    whoami(auth, access).await.status
}

/// Final wave of mail-1b, item R26(a): R12 makes the `_credentials` row of a user who has none from `users`. When the
/// row of another user holds the user's email or username (server code changed `users` and left the old row), the
/// change is `address_taken` (409) and writes nothing. The twin: with no such row, the change sets the password.
#[tokio::test]
async fn a_password_change_refuses_a_name_that_another_row_holds() {
    for taken in ["none", "email", "username"] {
        let auth = TestAuth::start(SettingsPatch::default()).await;
        let user =
            auth.make_user_with(ferrobase_auth::test_support::NewTestUser { username: Some("changer".into()), ..Default::default() }).await;
        let other = auth.make_user("member").await;
        let signed = auth.sign_in(&user).await;
        let (id, other_id, email) = (user.id.clone(), other.id.clone(), user.email.clone());
        auth.database()
            .system_write(Vec::new(), move |tx| {
                tx.execute("DELETE FROM _credentials WHERE user = ?1", [&id])?;
                match taken {
                    "email" => tx.execute("UPDATE _credentials SET email = ?1 WHERE user = ?2", [&email, &other_id])?,
                    "username" => tx.execute("UPDATE _credentials SET username = 'changer' WHERE user = ?1", [&other_id])?,
                    _ => 0,
                };
                Ok::<(), ferrobase_data::WriteError>(())
            })
            .expect("the rows change");
        let password = "a new password of the changer";
        let changed = auth.http().with_bearer(&signed.access_token).post("/api/auth/password/change", &json!({"password": password})).await;
        if taken == "none" {
            assert_eq!(changed.status, 204, "the twin: {changed:?}");
            assert!(auth.stored_password(&user.id).is_some(), "the twin: the password is set");
        } else {
            assert_eq!((changed.status, code(&changed).as_str()), (409, "address_taken"), "{taken} taken: {changed:?}");
            assert_eq!(auth.stored_password(&user.id), None, "{taken} taken: nothing is written");
        }
    }
}
