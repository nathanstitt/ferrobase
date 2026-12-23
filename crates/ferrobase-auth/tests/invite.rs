//! Invites (spec 16.1, 15.3; plan Task 21): R40 makes the user at once, R41 makes a new token, R42 ends it, R19 reads it
//! and R20 accepts it; the mail tokens of the kind `invite` are used once, end at their expiry and are replaced. The tests
//! use TinyCld's settings. No test waits on real time: the server's clock is a `TestClock`.
use std::time::Duration;

use ferrobase_auth::{
    mail::{DropReason, DroppedMail, Mail, MailKind},
    test_support::{Reply, SettingsPatch, TestAuth, TestUser},
};
use ferrobase_data::{Clock as _, WriteError, test_id};
use serde_json::{Value, json};

fn tinycld() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
}

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json")
}

/// R40 by the bearer `token`.
async fn invite(auth: &TestAuth, token: &str, value: &Value) -> Reply {
    auth.http().with_bearer(token).post("/api/auth/admin/users", value).await
}

/// R40 of a new member `name` (no mail); returns the invite token.
async fn invited(auth: &TestAuth, token: &str, name: &str, role: &str) -> String {
    let reply = invite(auth, token, &json!({"id": test_id(name), "email": format!("{name}@example.test"), "role": role})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()["invite"]["token"].as_str().expect("a token").to_string()
}

async fn again(auth: &TestAuth, token: &str, id: &str, value: &Value) -> Reply {
    auth.http().with_bearer(token).post(&format!("/api/auth/admin/users/{id}/invite"), value).await
}

async fn revoke(auth: &TestAuth, token: &str, id: &str) -> Reply {
    auth.http().with_bearer(token).send("DELETE", &format!("/api/auth/admin/users/{id}/invite"), Some("application/json"), Vec::new()).await
}

async fn inspect(auth: &TestAuth, token: &str) -> Reply {
    auth.http().post("/api/auth/invite/inspect", &json!({"token": token})).await
}

const PASSWORD: &str = "a long password of the invited user";

async fn accept(auth: &TestAuth, token: &str) -> Reply {
    auth.http().post("/api/auth/invite/accept", &json!({"token": token, "name": "New Name", "password": PASSWORD})).await
}

async fn sign_in(auth: &TestAuth, name: &str) -> Reply {
    auth.http().post("/api/auth/sign-in", &json!({"name": format!("{name}@example.test"), "password": PASSWORD})).await
}

fn exists(auth: &TestAuth, id: &str) -> bool {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT EXISTS (SELECT 1 FROM users WHERE id = ?1)", [id], |row| row.get(0)))
        .expect("a read")
}

fn version(auth: &TestAuth, id: &str) -> i64 {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT _version FROM users WHERE id = ?1", [id], |row| row.get(0)))
        .expect("a row")
}

/// An owner who signed in, and the access token.
async fn owner(auth: &TestAuth) -> String {
    let owner = auth.make_user("owner").await;
    auth.sign_in(&owner).await.access_token
}

/// Spec 16.1: R40 makes the `users` row at once (a subscriber of `users` gets it in a commit), with the role; the
/// user cannot sign in before the accept (`invalid_credentials`). The answer has the token, `link: null` and the
/// expiry of 7 days.
#[tokio::test]
async fn invite_makes_the_row_at_once() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let member = auth.make_user("member").await;
    let (mut client, ready) = auth.socket(&auth.sign_in(&member).await.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    assert_eq!(client.next().await["t"], "snapshot");
    let now = auth.clock().now_ms();
    let reply = invite(&auth, &token, &json!({"id": test_id("new"), "email": "new@example.test", "name": "New", "role": "member"})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let answer = reply.json();
    assert_eq!(answer["user"]["id"], test_id("new").as_str());
    assert_eq!(answer["user"]["role"], "member");
    assert!(answer["invite"]["token"].as_str().is_some_and(|token| token.starts_with("fb_invite_")), "{answer}");
    assert_eq!(answer["invite"]["link"], Value::Null);
    assert_eq!(answer["invite"]["expiresAt"], now + 7 * 24 * 60 * 60 * 1000);
    let id = test_id("new");
    loop {
        let frame = client.next().await;
        if frame.to_string().contains(id.as_str()) {
            assert_eq!(frame["t"], "change", "{frame}");
            break;
        }
    }
    let refused = sign_in(&auth, "new").await;
    assert_eq!((refused.status, code(&refused).as_str()), (401, "invalid_credentials"), "{refused:?}");
    let event = auth.events().into_iter().rev().find(|event| event.event == "invite.created").expect("invite.created");
    assert_eq!(event.detail["role"], "member");
    assert!(!event.detail.to_string().contains("fb_invite_"), "no token in the event");
}

/// The R40, R41 and R42 rows of `manager_strictly_below` (spec 6): an admin cannot invite an admin or an owner, and an
/// owner cannot invite an owner; each passes on a lower role. R41 and R42 on an invited user of a role that is not below
/// are `forbidden` too.
#[tokio::test]
async fn invite_role_rule() {
    let auth = TestAuth::start(tinycld()).await;
    let owner_token = owner(&auth).await;
    let admin = auth.make_user("admin").await;
    let admin_token = auth.sign_in(&admin).await.access_token;
    for (who, token, role, status) in [
        ("admin", &admin_token, "owner", 403),
        ("admin", &admin_token, "admin", 403),
        ("admin", &admin_token, "member", 200),
        ("admin", &admin_token, "guest", 200),
        ("owner", &owner_token, "owner", 403),
        ("owner", &owner_token, "admin", 200),
    ] {
        let name = format!("{who}-{role}");
        let reply = invite(&auth, token, &json!({"id": test_id(&name), "email": format!("{name}@example.test"), "role": role})).await;
        assert_eq!(reply.status, status, "{who} invites {role}: {reply:?}");
        assert_eq!(exists(&auth, &test_id(&name)), status == 200, "{who} invites {role}");
        if status == 403 {
            assert_eq!(code(&reply), "forbidden");
        }
    }
    // An invited admin: the admin cannot touch its invite; the owner can.
    let id = test_id("owner-admin");
    for (token, status) in [(&admin_token, 403), (&owner_token, 200)] {
        assert_eq!(again(&auth, token, &id, &json!({})).await.status, status);
    }
    for (token, status) in [(&admin_token, 403), (&owner_token, 204)] {
        assert_eq!(revoke(&auth, token, &id).await.status, status);
    }
}

/// Spec 16.1 R20: the name, the password and a session; the token is gone; `email_verified` stays false when no mail
/// went, and becomes true when the invite was mailed to the user's own address.
#[tokio::test]
async fn invite_accept() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let invite_token = invited(&auth, &token, "nomail", "member").await;
    let reply = accept(&auth, &invite_token).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let answer = reply.json();
    assert_eq!(answer["user"]["name"], "New Name");
    assert_eq!(answer["user"]["emailVerified"], false);
    assert!(answer["refreshToken"].is_string() && answer["accessToken"].is_string(), "{answer}");
    let me = auth.http().with_bearer(answer["accessToken"].as_str().expect("a token")).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "{me:?}");
    let used = accept(&auth, &invite_token).await;
    assert_eq!((used.status, code(&used).as_str()), (400, "invalid_token"), "the token is gone: {used:?}");
    assert_eq!(sign_in(&auth, "nomail").await.status, 200, "the password signs in");
    let accepted = auth.events().into_iter().rev().find(|event| event.event == "invite.accepted").expect("invite.accepted");
    assert_eq!(accepted.user.as_deref(), Some(test_id("nomail").as_str()));
    // The mailed invite: the mail has the token, and the accept verifies the address.
    let reply =
        invite(&auth, &token, &json!({"id": test_id("mailed"), "email": "mailed@example.test", "role": "member", "sendMail": true})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let mailed_token = reply.json()["invite"]["token"].as_str().expect("a token").to_string();
    let mail = auth.mails().await.into_iter().rev().find(|mail| mail.to == "mailed@example.test").expect("the invite mail");
    assert!(mail.text.contains(&mailed_token), "the mail holds the token");
    let reply = accept(&auth, &mailed_token).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.json()["user"]["emailVerified"], true);
    // A weak password is refused, and the token stays.
    let weak_token = invited(&auth, &token, "weak", "member").await;
    let weak = auth.http().post("/api/auth/invite/accept", &json!({"token": weak_token, "name": "W", "password": "short"})).await;
    assert_eq!((weak.status, code(&weak).as_str()), (422, "weak_password"), "{weak:?}");
    assert_eq!(inspect(&auth, &weak_token).await.status, 200, "the token stays after a refusal");
}

/// Spec 16.1 R41: a new token ends the older one (one live invite token); R41 on an active user is `conflict`; `sendTo`
/// sends the mail to another address and does not change the user's address.
#[tokio::test]
async fn invite_one_live_token() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let first = invited(&auth, &token, "twice", "member").await;
    let id = test_id("twice");
    let reply = again(&auth, &token, &id, &json!({"sendMail": true, "sendTo": "other@example.test"})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let second = reply.json()["invite"]["token"].as_str().expect("a token").to_string();
    assert_ne!(first, second);
    let old = inspect(&auth, &first).await;
    assert_eq!((old.status, code(&old).as_str()), (400, "invalid_token"), "{old:?}");
    let new = inspect(&auth, &second).await;
    assert_eq!(new.status, 200, "{new:?}");
    assert_eq!(new.json()["email"], "twice@example.test", "sendTo does not change the address");
    assert!(auth.mails().await.iter().any(|mail| mail.to == "other@example.test" && mail.text.contains(&second)));
    assert_eq!(accept(&auth, &second).await.status, 200);
    let active = again(&auth, &token, &id, &json!({})).await;
    assert_eq!((active.status, code(&active).as_str()), (409, "conflict"), "{active:?}");
}

/// Plan test-e2e, Task 5c (fix round 2, item 1): R41 with `sendMail` and no `sendTo` for a user with no address sends
/// no mail and gives a note with no target and the reason `unknown_target`. The controls: with `sendTo` the mail goes,
/// and with no `sendMail` there is no note.
#[tokio::test]
async fn invite_again_for_a_user_with_no_address_notes_a_dropped_mail() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    invited(&auth, &token, "noaddress", "member").await;
    let id = test_id("noaddress");
    let user = id.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET email = NULL WHERE id = ?1", [&user])?;
            Ok::<(), WriteError>(())
        })
        .expect("the address is gone");
    let reply = again(&auth, &token, &id, &json!({"sendMail": true, "sendTo": "other@example.test"})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let mails = auth.mails().await;
    assert!(mails.iter().any(|mail| mail.to == "other@example.test" && mail.kind == MailKind::Invite), "the control: {mails:?}");
    assert_eq!(again(&auth, &token, &id, &json!({})).await.status, 200);
    auth.mails().await;
    assert_eq!(auth.dropped_mails(), Vec::new(), "the controls: no note");
    let reply = again(&auth, &token, &id, &json!({"sendMail": true})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    auth.mails().await;
    assert_eq!(auth.dropped_mails(), vec![DroppedMail { to: None, kind: MailKind::Invite, reason: DropReason::UnknownTarget }]);
}

/// Spec 14.2 class M for R40 and R41: each request counts by the target address (3 in an hour) and by the client
/// address (30 in 15 minutes); past a limit, 429. The positive controls: another address passes, and the windows end
/// on the clock.
#[tokio::test]
async fn invite_mail_limits() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    invited(&auth, &token, "limited", "member").await;
    let id = test_id("limited");
    for _ in 0..2 {
        assert_eq!(again(&auth, &token, &id, &json!({})).await.status, 200);
    }
    let limited = again(&auth, &token, &id, &json!({})).await;
    assert_eq!((limited.status, code(&limited).as_str()), (429, "rate_limited"), "the 4th request to one address: {limited:?}");
    invited(&auth, &token, "other", "member").await;
    // The client address: 5 requests so far; 25 more pass, the next is refused.
    for n in 0..25 {
        let name = format!("many{n}");
        let reply = invite(&auth, &token, &json!({"id": test_id(&name), "email": format!("{name}@example.test"), "role": "member"})).await;
        assert_eq!(reply.status, 200, "{name}: {reply:?}");
    }
    let refused = invite(&auth, &token, &json!({"id": test_id("one more"), "email": "one.more@example.test", "role": "member"})).await;
    assert_eq!((refused.status, code(&refused).as_str()), (429, "rate_limited"), "{refused:?}");
    auth.clock().advance(Duration::from_secs(60 * 60));
    let token = owner(&auth).await;
    assert_eq!(again(&auth, &token, &id, &json!({})).await.status, 200, "both windows ended");
}

/// Spec 16.1 R42: the token ends and the user row stays; an unknown user is `not_found`.
#[tokio::test]
async fn invite_revoke() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let invite_token = invited(&auth, &token, "revoked", "member").await;
    let id = test_id("revoked");
    let reply = revoke(&auth, &token, &id).await;
    assert_eq!(reply.status, 204, "{reply:?}");
    let refused = inspect(&auth, &invite_token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (400, "invalid_token"), "{refused:?}");
    assert!(exists(&auth, &id), "the user row stays");
    assert!(auth.events().iter().any(|event| event.event == "invite.revoked" && event.user.as_deref() == Some(id.as_str())));
    let unknown = revoke(&auth, &token, &test_id("nobody")).await;
    assert_eq!((unknown.status, code(&unknown).as_str()), (404, "not_found"), "{unknown:?}");
}

/// Spec 12.3 R19: the email, the name, `signInWith`, the username and the providers; a bad token is `invalid_token`.
#[tokio::test]
async fn invite_inspect() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let reply = invite(
        &auth,
        &token,
        &json!({"id": test_id("seen"), "email": "seen@example.test", "name": "Seen", "username": "seen_user", "role": "guest"}),
    )
    .await;
    let invite_token = reply.json()["invite"]["token"].as_str().expect("a token").to_string();
    let view = inspect(&auth, &invite_token).await;
    assert_eq!(view.status, 200, "{view:?}");
    assert_eq!(
        view.json(),
        json!({"email": "seen@example.test", "name": "Seen", "signInWith": "email", "username": "seen_user", "providers": []})
    );
    for bad in ["fb_invite_wrong", "", "fb_reset_x", &format!("{invite_token}x")] {
        let reply = inspect(&auth, bad).await;
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_token"), "{bad:?}: {reply:?}");
    }
}

/// Spec 16.1 and Review Focus 2: an email in another spelling of the same normal form, a username or an id that is in
/// use is `conflict`, and nothing changes. The positive control: new values pass.
#[tokio::test]
async fn invite_conflicts() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let first = json!({"id": test_id("alice"), "email": "alice@example.com", "username": "alice", "role": "member"});
    assert_eq!(invite(&auth, &token, &first).await.status, 200);
    for (what, value) in [
        ("the same email in another spelling", json!({"id": test_id("a2"), "email": " Ａlice@Example.COM ", "role": "member"})),
        ("the same username", json!({"id": test_id("a3"), "email": "a3@example.com", "username": "ALICE", "role": "member"})),
        ("the same id", json!({"id": test_id("alice"), "email": "a4@example.com", "role": "member"})),
    ] {
        let reply = invite(&auth, &token, &value).await;
        assert_eq!((reply.status, code(&reply).as_str()), (409, "conflict"), "{what}: {reply:?}");
    }
    for name in ["a2", "a3"] {
        assert!(!exists(&auth, &test_id(name)), "{name}: no row");
    }
    let fresh = json!({"id": test_id("a5"), "email": "a5@example.com", "username": "a5", "role": "member"});
    assert_eq!(invite(&auth, &token, &fresh).await.status, 200);
}

/// The mail token kinds of Task 22, with the prefix and the life of each (spec 7, 15.3).
const KINDS: [(MailKind, &str, Duration); 3] = [
    (MailKind::Reset, "fb_reset_", Duration::from_secs(30 * 60)),
    (MailKind::Verify, "fb_verify_", DAY),
    (MailKind::EmailChange, "fb_email_", Duration::from_secs(30 * 60)),
];

/// A new token of `kind` for `user`, from its mail: R13, R15 or R17 (to `change<n>@example.test`), each after a new
/// sign-in, so that a bearer and step-up hold.
async fn issue(auth: &TestAuth, kind: MailKind, user: &TestUser, n: usize) -> String {
    let (to, prefix) = match kind {
        MailKind::Reset => {
            let reply = auth.http().post("/api/auth/password/reset/request", &json!({"email": user.email})).await;
            assert_eq!(reply.status, 202, "{reply:?}");
            (user.email.clone(), "fb_reset_")
        }
        MailKind::Verify => {
            let token = auth.sign_in(user).await.access_token;
            let reply = auth.http().with_bearer(&token).post("/api/auth/email/verify/request", &json!({})).await;
            assert_eq!(reply.status, 202, "{reply:?}");
            (user.email.clone(), "fb_verify_")
        }
        _ => {
            let to = format!("change{n}@example.test");
            let token = auth.sign_in(user).await.access_token;
            let reply = auth.http().with_bearer(&token).post("/api/auth/email/change/request", &json!({"email": to})).await;
            assert_eq!(reply.status, 202, "{reply:?}");
            (to, "fb_email_")
        }
    };
    let mails: Vec<Mail> = auth.mails().await.into_iter().filter(|mail| mail.to == to && mail.kind == kind).collect();
    let text = &mails.last().unwrap_or_else(|| panic!("no {kind:?} mail to {to}")).text;
    let start = text.find(prefix).expect("a token in the mail");
    text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect()
}

/// The use of a token of `kind`: R14, R16 or R18.
async fn redeem(auth: &TestAuth, kind: MailKind, token: &str) -> Reply {
    match kind {
        MailKind::Reset => {
            auth.http()
                .post("/api/auth/password/reset/confirm", &json!({"token": token, "password": "a new long password of the user"}))
                .await
        }
        MailKind::Verify => auth.http().post("/api/auth/email/verify/confirm", &json!({"token": token})).await,
        _ => auth.http().post("/api/auth/email/change/confirm", &json!({"token": token})).await,
    }
}

/// Spec 15.3: a token is used once, for each kind.
#[tokio::test]
async fn mail_token_one_use() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let invite_token = invited(&auth, &token, "once", "member").await;
    assert_eq!(accept(&auth, &invite_token).await.status, 200);
    for reply in [accept(&auth, &invite_token).await, inspect(&auth, &invite_token).await] {
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_token"), "{reply:?}");
    }
    for (n, (kind, prefix, _)) in KINDS.into_iter().enumerate() {
        let user = auth.make_user("member").await;
        let token = issue(&auth, kind, &user, n).await;
        assert!(token.starts_with(prefix), "{kind:?}");
        assert_eq!(redeem(&auth, kind, &token).await.status, 204, "{kind:?}: the first use");
        let again = redeem(&auth, kind, &token).await;
        assert_eq!((again.status, code(&again).as_str()), (400, "invalid_token"), "{kind:?}: {again:?}");
    }
}

/// Spec 15.3: a token lives its time of the clock (7 days for an invite, 30 minutes for a reset and an email change, 24
/// hours for a verification); one millisecond before the end it works.
#[tokio::test]
async fn mail_token_expiry() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let invite_token = invited(&auth, &token, "late", "member").await;
    auth.clock().advance(7 * DAY - Duration::from_millis(1));
    assert_eq!(inspect(&auth, &invite_token).await.status, 200, "one millisecond before the end");
    auth.clock().advance(Duration::from_millis(1));
    for reply in [inspect(&auth, &invite_token).await, accept(&auth, &invite_token).await] {
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_token"), "{reply:?}");
    }
    for (n, (kind, _, life)) in KINDS.into_iter().enumerate() {
        let early = auth.make_user("member").await;
        let token = issue(&auth, kind, &early, 2 * n).await;
        auth.clock().advance(life - Duration::from_millis(1));
        assert_eq!(redeem(&auth, kind, &token).await.status, 204, "{kind:?}: one millisecond before the end");
        let late = auth.make_user("member").await;
        let token = issue(&auth, kind, &late, 2 * n + 1).await;
        auth.clock().advance(life);
        let reply = redeem(&auth, kind, &token).await;
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_token"), "{kind:?}: {reply:?}");
    }
}

/// Spec 15.3 for the kind `invite`: a new token of the user replaces the older one, also through the CLI path
/// (`user.create` with `invite: true` again for a user who has not accepted).
#[tokio::test]
async fn mail_token_replaced() {
    let auth = TestAuth::start(tinycld()).await;
    let create = json!({"v": 1, "op": "user.create", "args": {"email": "cli@example.test", "role": "member", "invite": true}});
    let first = auth.control(&create).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["result"]["created"], true);
    let old = first["result"]["invite"]["token"].as_str().expect("a token").to_string();
    let second = auth.control(&create).await;
    assert_eq!(second["result"]["created"], false, "{second}");
    let new = second["result"]["invite"]["token"].as_str().expect("a new token").to_string();
    assert_ne!(old, new);
    let refused = inspect(&auth, &old).await;
    assert_eq!((refused.status, code(&refused).as_str()), (400, "invalid_token"), "{refused:?}");
    assert_eq!(inspect(&auth, &new).await.status, 200);
    for (n, (kind, _, _)) in KINDS.into_iter().enumerate() {
        let user = auth.make_user("member").await;
        let old = issue(&auth, kind, &user, 2 * n).await;
        let new = issue(&auth, kind, &user, 2 * n + 1).await;
        assert_ne!(old, new);
        let refused = redeem(&auth, kind, &old).await;
        assert_eq!((refused.status, code(&refused).as_str()), (400, "invalid_token"), "{kind:?}: {refused:?}");
        assert_eq!(redeem(&auth, kind, &new).await.status, 204, "{kind:?}: the new token");
    }
}

/// Review Focus 5, the invite parts (spec 6a): after R44, the invite token is refused with the normal code and gives
/// the user no credential (Q2); R40 with the same email and a new id makes a new user; R40 with the same id is
/// `conflict` (ruling 6), and the deleted row stays as it was.
#[tokio::test]
async fn deleted_user_leftovers() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let invite_token = invited(&auth, &token, "gone", "member").await;
    let id = test_id("gone");
    // Two changes, so the version is above 1 before the delete.
    let renamed = auth
        .http()
        .with_bearer(&token)
        .send("PATCH", &format!("/api/auth/admin/users/{id}"), Some("application/json"), body(&json!({"name": "G"})))
        .await;
    assert_eq!(renamed.status, 200, "{renamed:?}");
    let before = version(&auth, &id);
    assert!(before >= 2, "{before}");
    let deleted =
        auth.http().with_bearer(&token).send("DELETE", &format!("/api/auth/admin/users/{id}"), Some("application/json"), Vec::new()).await;
    assert_eq!(deleted.status, 204, "{deleted:?}");
    for reply in [inspect(&auth, &invite_token).await, accept(&auth, &invite_token).await] {
        assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_token"), "{reply:?}");
    }
    let credentials = || {
        let id = id.clone();
        auth.database()
            .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _credentials WHERE user = ?1", [id], |row| row.get::<_, i64>(0)))
            .expect("a read")
    };
    assert_eq!(credentials(), 0, "the accept gave the deleted user no credential");
    let same_email = invite(&auth, &token, &json!({"id": test_id("gone2"), "email": "gone@example.test", "role": "member"})).await;
    assert_eq!(same_email.status, 200, "{same_email:?}");
    let kept = version(&auth, &id);
    let same_id = invite(&auth, &token, &json!({"id": id, "email": "gone3@example.test", "role": "member"})).await;
    assert_eq!((same_id.status, code(&same_id).as_str()), (409, "conflict"), "{same_id:?}");
    assert_eq!(version(&auth, &id), kept, "the deleted row does not change");
    assert!(kept > before, "the delete wrote the row: {kept} after {before}");
    assert_eq!(credentials(), 0);
}

/// An invite op of a manager, as the routes R40, R41 and R42 run it, on the invited user `id` (R40 makes it).
type InviteOp = fn(&ferrobase_auth::Auth, &ferrobase_auth::Actor, &str) -> ferrobase_auth::AuthResult<()>;

/// Review 21, item 1: the checks of R40, R41 and R42 inside the write. Each op is held after its reads and before its
/// write; the CLI demotes the admin actor to a member; then the op goes on and is `forbidden`, and nothing changes. The
/// positive control: the same op with no change in between passes.
#[tokio::test]
async fn invite_checks_run_inside_the_write() {
    let auth = TestAuth::start(tinycld()).await;
    let create: InviteOp = |auth, actor, id| {
        let args = serde_json::from_value(json!({"id": id, "email": format!("{}@example.test", id.to_lowercase()), "role": "member"}))
            .expect("the args");
        auth.invite(actor, args).map(|_| ())
    };
    let again: InviteOp = |auth, actor, id| auth.invite_again(actor, id, ferrobase_auth::invite::SendMail::default()).map(|_| ());
    let revoke: InviteOp = |auth, actor, id| auth.invite_revoke(actor, id);
    let cli = ferrobase_auth::Actor::Cli { uid: 0 };
    let mut n = 0;
    for (what, op) in [("R40", create), ("R41", again), ("R42", revoke)] {
        for demote in [true, false] {
            n += 1;
            let admin = auth.make_user("admin").await;
            let signed = auth.sign_in(&admin).await;
            let actor = auth.auth().actor_of(&signed.session).expect("a read").expect("the actor");
            let id = test_id(&format!("invitee{n}"));
            if what != "R40" {
                create(auth.auth(), &cli, &id).expect("the invited user");
            }
            let tokens_before = invite_tokens(&auth, &id);
            let (reached, release) = auth.auth().hold_admin_write();
            let acting = {
                let (service, actor, id) = (auth.auth().clone(), actor.clone(), id.clone());
                ferrobase_spawn::spawn_thread(move || op(&service, &actor, &id))
            };
            ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the op reached its write");
            if demote {
                let (service, admin_id, cli) = (auth.auth().clone(), admin.id.clone(), cli.clone());
                ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_set_role(&service, &cli, &admin_id, "member"))
                    .await
                    .expect("the change ends")
                    .expect("a demotion");
            }
            release.send(()).expect("the op waits");
            let result = ferrobase_spawn::spawn_blocking(move || acting.join().expect("the op ends")).await.expect("the wait ends");
            if demote {
                let error = result.expect_err(what);
                assert_eq!(error.code, "forbidden", "{what}: {error:?}");
                assert_eq!(exists(&auth, &id), what != "R40", "{what}: no user is made");
                assert_eq!(invite_tokens(&auth, &id), tokens_before, "{what}: the invite token did not change");
            } else {
                result.unwrap_or_else(|error| panic!("{what} with no change: {error:?}"));
            }
        }
    }
}

/// The hashes of the invite tokens of `id`.
fn invite_tokens(auth: &TestAuth, id: &str) -> Vec<Vec<u8>> {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.prepare("SELECT hash FROM _auth_tokens WHERE user = ?1 AND kind = 'invite'")?
                .query_map([id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<Vec<u8>>>>()
        })
        .expect("a read")
}

/// Review 21, item 2: R20 for a disabled invitee is `user_disabled`; no password is set and the token stays unused.
/// Review 22, item 1: the disable deletes the invite token; the row is put back to stand for a disable after R20 read
/// it. The positive control: after the user is enabled again, the same token accepts.
#[tokio::test]
async fn invite_accept_refuses_a_disabled_user() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let invite_token = invited(&auth, &token, "frozen", "member").await;
    let id = test_id("frozen");
    let cli = ferrobase_auth::Actor::Cli { uid: 0 };
    type Row = (Vec<u8>, String, String, String, Option<String>, i64, i64);
    let read_id = id.clone();
    let rows: Vec<Row> = auth
        .database()
        .auth_read(move |conn| {
            conn.prepare("SELECT hash, kind, user, sent_to, created_by, created_at, expires_at FROM _auth_tokens WHERE user = ?1")?
                .query_map([read_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
                })?
                .collect::<rusqlite::Result<Vec<Row>>>()
        })
        .expect("a read");
    assert_eq!(rows.len(), 1, "the invite token");
    ferrobase_auth::ops::user_set_disabled(auth.auth(), &cli, &id, true).expect("a disable");
    assert!(invite_tokens(&auth, &id).is_empty(), "the disable deletes the invite token");
    let gone = accept(&auth, &invite_token).await;
    assert_eq!((gone.status, code(&gone).as_str()), (400, "invalid_token"), "{gone:?}");
    let database = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            for (hash, kind, user, sent_to, created_by, created_at, expires_at) in &rows {
                tx.execute(
                    "INSERT INTO _auth_tokens (hash, kind, user, sent_to, created_by, created_at, expires_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![hash, kind, user, sent_to, created_by, created_at, expires_at],
                )?;
            }
            Ok::<(), ferrobase_data::WriteError>(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the row is back");
    let refused = accept(&auth, &invite_token).await;
    assert_eq!((refused.status, code(&refused).as_str()), (403, "user_disabled"), "{refused:?}");
    assert_eq!(auth.stored_password(&id), None, "no password is set");
    assert!(!auth.events().iter().any(|event| event.event == "invite.accepted"), "no accept is recorded");
    assert_eq!(inspect(&auth, &invite_token).await.status, 200, "the token stays unused");
    ferrobase_auth::ops::user_set_disabled(auth.auth(), &cli, &id, false).expect("an enable");
    let accepted = accept(&auth, &invite_token).await;
    assert_eq!(accepted.status, 200, "{accepted:?}");
}

/// The ruling after Task 23 (spec 26.3): the CLI's `set-password` on an invited user is an admin act. It sets the
/// password, so the user is active with no R20, and the invite token goes (a change of trust, spec 15.3). The control:
/// before the command, the user cannot sign in and the token is live.
#[tokio::test]
async fn cli_set_password_activates_an_invited_user() {
    let auth = TestAuth::start(tinycld()).await;
    let token = owner(&auth).await;
    let invite_token = invited(&auth, &token, "cliset", "member").await;
    let id = test_id("cliset");
    let before = sign_in(&auth, "cliset").await;
    assert_eq!((before.status, code(&before).as_str()), (401, "invalid_credentials"), "{before:?}");
    assert_eq!(inspect(&auth, &invite_token).await.status, 200, "the invite token is live");
    let cli = ferrobase_auth::Actor::Cli { uid: 0 };
    let set = ferrobase_auth::ops::user_set_password(auth.auth(), &cli, &id, PASSWORD).await;
    assert!(set.is_ok(), "{set:?}");
    let after = sign_in(&auth, "cliset").await;
    assert_eq!(after.status, 200, "{after:?}");
    let gone = inspect(&auth, &invite_token).await;
    assert_eq!((gone.status, code(&gone).as_str()), (400, "invalid_token"), "{gone:?}");
    assert!(auth.events().iter().any(|event| event.event == "password.set" && event.user.as_deref() == Some(id.as_str())));
}
