//! Who manages users (spec 6) and the admin routes R39, R43, R44, R47 and R48 (spec 12.7; plan Task 20). The tests use
//! TinyCld's settings: `roles: owner, admin, member, guest`, `managerRoles: owner, admin`. No test waits on real time:
//! the server's clock is a `TestClock`, and a socket test waits on a frame or a close.
use std::{collections::BTreeSet, time::Duration};

use ferrobase_auth::{
    Actor,
    manage::{self, ACTS_BY_ROUTE, Act, UserRow},
    test_support::{NewTestUser, Reply, SettingsPatch, Signed, TestAuth, TestUser},
};
use ferrobase_data::{Clock as _, UserId, WriteError};
use ferrobase_sync::test_support::Client;
use serde_json::{Value, json};

const ROLES: [&str; 4] = ["owner", "admin", "member", "guest"];

fn tinycld() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
}

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json")
}

/// A user with no password: the table makes many users, and only the actors sign in.
async fn target(auth: &TestAuth, role: &str) -> TestUser {
    auth.make_user_with(NewTestUser { role: role.to_string(), password: None, ..NewTestUser::default() }).await
}

async fn patch(auth: &TestAuth, token: &str, id: &str, value: &Value) -> Reply {
    auth.http().with_bearer(token).send("PATCH", &format!("/api/auth/admin/users/{id}"), Some("application/json"), body(value)).await
}

async fn delete(auth: &TestAuth, token: &str, id: &str) -> Reply {
    auth.http().with_bearer(token).send("DELETE", &format!("/api/auth/admin/users/{id}"), Some("application/json"), Vec::new()).await
}

async fn sign_out(auth: &TestAuth, token: &str, id: &str) -> Reply {
    auth.http().with_bearer(token).post(&format!("/api/auth/admin/users/{id}/sign-out"), &json!({})).await
}

/// The request of the route `route` of [`ACTS_BY_ROUTE`] on `id`; R40 invites a new user `id` with the role `role`.
async fn call(auth: &TestAuth, token: &str, route: &str, id: &str, role: &str) -> Reply {
    let invite = format!("/api/auth/admin/users/{id}/invite");
    match route {
        "R40" => {
            let value = json!({"id": id, "email": format!("{}@example.test", id.to_lowercase()), "role": role});
            auth.http().with_bearer(token).post("/api/auth/admin/users", &value).await
        }
        "R41" => auth.http().with_bearer(token).post(&invite, &json!({})).await,
        "R42" => auth.http().with_bearer(token).send("DELETE", &invite, Some("application/json"), Vec::new()).await,
        "R43" => patch(auth, token, id, &json!({"name": "A new name"})).await,
        "R44" => delete(auth, token, id).await,
        "R47" => sign_out(auth, token, id).await,
        "R45" => auth.http().with_bearer(token).post(&format!("/api/auth/admin/users/{id}/password-reset"), &json!({})).await,
        "R46" => auth.http().with_bearer(token).post(&format!("/api/auth/admin/users/{id}/mfa-reset"), &json!({})).await,
        other => panic!("the test has no request for {other}"),
    }
}

/// The status of a route that passes.
fn passed(route: &str) -> u16 {
    // R44 answers its counts (plan offboard, ruling C2).
    if ["R40", "R41", "R43", "R44", "R45"].contains(&route) { 200 } else { 204 }
}

/// The rule of spec 6, written again here: a manager role acts on a role strictly below its own.
fn expected(actor: &str, target: &str) -> bool {
    let rank = |role: &str| ROLES.iter().position(|each| *each == role).unwrap_or(ROLES.len());
    ["owner", "admin"].contains(&actor) && rank(target) > rank(actor)
}

fn exists(auth: &TestAuth, id: &str) -> bool {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT EXISTS (SELECT 1 FROM users WHERE id = ?1)", [id], |row| row.get(0)))
        .expect("a read")
}

fn is_deleted(auth: &TestAuth, id: &str) -> bool {
    let id = id.to_string();
    auth.database().auth_read(move |conn| conn.query_row("SELECT deleted FROM users WHERE id = ?1", [id], |row| row.get(0))).expect("a row")
}

fn role_of(auth: &TestAuth, id: &str) -> String {
    let id = id.to_string();
    auth.database().auth_read(move |conn| conn.query_row("SELECT role FROM users WHERE id = ?1", [id], |row| row.get(0))).expect("a role")
}

/// Spec 28 `manager_strictly_below`.
#[tokio::test]
async fn manager_strictly_below() {
    let routes: Vec<&str> = ACTS_BY_ROUTE.iter().map(|(route, _)| *route).collect();
    assert_eq!(routes.len(), 8, "R40 to R47: {routes:?}");
    for route in ["R40", "R41", "R42", "R43", "R44", "R45", "R46", "R47"] {
        assert!(routes.contains(&route), "{route} in {routes:?}");
    }
    let auth = TestAuth::start(tinycld()).await;
    let mut actors = Vec::new();
    for role in ROLES {
        let user = auth.make_user(role).await;
        let signed = auth.sign_in(&user).await;
        actors.push((role, user, signed));
    }
    let mut rows = 0;
    for (actor_role, user, _) in &actors {
        // Class M counts each R40 and R41 by the client address (30 in 15 minutes): each actor starts a new window, and
        // signs in again, as the access tokens end in 10 minutes.
        auth.clock().advance(std::time::Duration::from_secs(15 * 60));
        let signed = auth.sign_in(user).await;
        for target_role in ROLES {
            for route in &routes {
                rows += 1;
                // R40 invites a new user of the target role; R45 acts on an active user of that role, as it refuses an
                // invited user (the ruling after Task 22); each other route acts on an invited user of that role.
                let subject = match *route {
                    "R40" => ferrobase_data::test_id(&format!("invited{rows}")),
                    "R45" => auth.make_user(target_role).await.id,
                    _ => target(&auth, target_role).await.id,
                };
                let reply = call(&auth, &signed.access_token, route, &subject, target_role).await;
                let what = format!("{actor_role} {route} on {target_role}");
                if expected(actor_role, target_role) {
                    assert_eq!(reply.status, passed(route), "{what}: {reply:?}");
                    // R44 keeps the row in the state "deleted" (spec 6a).
                    assert!(exists(&auth, &subject), "{what}: the row");
                    assert_eq!(is_deleted(&auth, &subject), **route == *"R44", "{what}: the state");
                } else {
                    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{what}: {reply:?}");
                    assert_eq!(exists(&auth, &subject), **route != *"R40", "{what}: no change of the rows");
                }
            }
        }
    }
    assert_eq!(rows, ROLES.len() * ROLES.len() * ACTS_BY_ROUTE.len());
    assert_eq!(rows, 4 * 4 * routes.len());
    auth.clock().advance(std::time::Duration::from_secs(15 * 60));
    for (_, user, signed) in &mut actors {
        *signed = auth.sign_in(user).await;
    }
    let token =
        |role: &str| actors.iter().find(|(each, _, _)| *each == role).map(|(_, _, signed)| signed.access_token.clone()).expect("an actor");
    let (owner, admin) = (token("owner"), token("admin"));
    // No manager gives the own role or a higher one; the positive controls give a lower role.
    for (actor, given, status) in
        [(&owner, "owner", 403), (&admin, "admin", 403), (&admin, "owner", 403), (&owner, "admin", 200), (&admin, "guest", 200)]
    {
        let user = target(&auth, "member").await;
        let reply = patch(&auth, actor, &user.id, &json!({"role": given})).await;
        assert_eq!(reply.status, status, "give {given}: {reply:?}");
        let role = if status == 200 { given } else { "member" };
        assert_eq!(role_of(&auth, &user.id), role, "give {given}");
    }
    // No manager sets `superuser`.
    for actor in [&owner, &admin] {
        let user = target(&auth, "member").await;
        let reply = patch(&auth, actor, &user.id, &json!({"superuser": true})).await;
        assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{reply:?}");
    }
    // A manager on a superuser target, whose role is the lowest, is `forbidden` on each route with a target (R40 has
    // none).
    for route in routes.iter().filter(|route| **route != "R40") {
        let superuser =
            auth.make_user_with(NewTestUser { role: "guest".into(), superuser: true, password: None, ..NewTestUser::default() }).await;
        let reply = call(&auth, &owner, route, &superuser.id, "guest").await;
        assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{route} on a superuser: {reply:?}");
        assert!(exists(&auth, &superuser.id));
    }
    // R43 on the own id with `role` is `forbidden`, for a manager and for a superuser. The positive control: the
    // superuser gives the role to another user.
    let (_, owner_user, _) = actors.iter().find(|(role, _, _)| *role == "owner").expect("the owner");
    let reply = patch(&auth, &owner, &owner_user.id, &json!({"role": "guest"})).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{reply:?}");
    let root = auth.make_superuser().await;
    let root_signed = auth.sign_in(&root).await;
    let reply = patch(&auth, &root_signed.access_token, &root.id, &json!({"role": "owner"})).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{reply:?}");
    let reply = patch(&auth, &root_signed.access_token, &owner_user.id, &json!({"role": "admin"})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    // A user whose role is not in `auth.roles` acts on nobody.
    let boss = auth.make_user("boss").await;
    let boss_signed = auth.sign_in(&boss).await;
    for target_role in ROLES.into_iter().chain(["boss", "intern"]) {
        let user = target(&auth, target_role).await;
        let reply = call(&auth, &boss_signed.access_token, "R43", &user.id, target_role).await;
        assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "boss on {target_role}: {reply:?}");
    }
    // The same in `allow`, with `boss` as a manager role that is not in `auth.roles` (the settings load refuses such a
    // list, so it is made here). The positive control: `admin` passes on a guest.
    let mut settings = auth.auth().settings().as_ref().clone();
    settings.manager_roles.push("boss".into());
    let actor = |role: &str| Actor::User {
        id: UserId::from("actor".to_string()),
        session: "s".into(),
        superuser: false,
        role: role.into(),
        api_token: false,
    };
    for target_role in ROLES.into_iter().chain(["intern"]) {
        let row = UserRow { id: "target".into(), role: target_role.into(), superuser: false };
        let refused = manage::allow(&settings, &actor("boss"), Some(&row), Act::Change).expect_err("boss acts on nobody");
        assert_eq!(refused.code, "forbidden", "boss on {target_role}");
    }
    let guest = UserRow { id: "target".into(), role: "guest".into(), superuser: false };
    manage::allow(&settings, &actor("admin"), Some(&guest), Act::Change).expect("admin on a guest");
}

/// One session with its open socket, subscribed to `users`.
struct Held {
    signed: Signed,
    client: Client,
}

async fn hold(auth: &TestAuth, signed: Signed) -> Held {
    let (mut client, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    let snapshot = client.next().await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    Held { signed, client }
}

/// A socket that is open: its `ping` gets a `pong` (frames before it are skipped).
async fn open(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    loop {
        match client.next_or_close().await {
            Ok(frame) if frame["t"] == "pong" => return,
            Ok(_) => {}
            Err(code) => panic!("the socket closed with {code:?}"),
        }
    }
}

/// The last event `event` about `user`.
fn event_of(auth: &TestAuth, event: &str, user: &str) -> ferrobase_auth::test_support::TestEvent {
    auth.events()
        .into_iter()
        .rev()
        .find(|each| each.event == event && each.user.as_deref() == Some(user))
        .unwrap_or_else(|| panic!("no event {event} of {user}"))
}

/// Spec 28 `superuser_over_superuser`: with two superusers, one demotes the other, disables another and deletes a third.
/// Each works, the sockets close as spec 29a says, and each has its event with the actor.
#[tokio::test]
async fn superuser_over_superuser() {
    let auth = TestAuth::start(tinycld()).await;
    let actor = auth.make_superuser().await;
    let token = auth.sign_in(&actor).await.access_token;
    let (demoted, disabled, deleted) = (auth.make_superuser().await, auth.make_superuser().await, auth.make_superuser().await);
    let member = target(&auth, "member").await;
    let mut demoted_socket = hold(&auth, auth.sign_in(&demoted).await).await;
    let impersonation = auth.impersonation_session(&member, &demoted).await;
    let (mut impersonation_socket, ready) = auth.socket(&impersonation.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let mut disabled_socket = hold(&auth, auth.sign_in(&disabled).await).await;
    let mut deleted_socket = hold(&auth, auth.sign_in(&deleted).await).await;

    // Demote: the sessions stay; the impersonation session that the user started ends (4003).
    let reply = patch(&auth, &token, &demoted.id, &json!({"superuser": false})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.json()["user"]["superuser"], false);
    auth.user_changes_settled().await;
    assert_eq!(impersonation_socket.close_before_pong().await, Some(4003));
    open(&mut demoted_socket.client).await;
    let me = auth.http().with_bearer(&demoted_socket.signed.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "the session stays: {me:?}");
    let event = event_of(&auth, "user.superuser_changed", &demoted.id);
    assert_eq!(event.actor.as_deref(), Some(actor.id.as_str()));
    assert_eq!((event.detail["old"].clone(), event.detail["new"].clone()), (json!(true), json!(false)), "{event:?}");

    // Disable: each session ends (4003).
    let reply = patch(&auth, &token, &disabled.id, &json!({"disabled": true})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    auth.user_changes_settled().await;
    assert_eq!(disabled_socket.client.close_before_pong().await, Some(4003));
    let me = auth.http().with_bearer(&disabled_socket.signed.access_token).get("/api/auth/me").await;
    assert_eq!((me.status, code(&me).as_str()), (401, "session_ended"), "{me:?}");
    assert_eq!(event_of(&auth, "user.disabled", &disabled.id).actor.as_deref(), Some(actor.id.as_str()));

    // Delete: each session ends (4003).
    let reply = delete(&auth, &token, &deleted.id).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    auth.user_changes_settled().await;
    assert_eq!(deleted_socket.client.close_before_pong().await, Some(4003));
    assert!(exists(&auth, &deleted.id) && is_deleted(&auth, &deleted.id), "the row stays in the state deleted (spec 6a)");
    assert_eq!(event_of(&auth, "user.deleted", &deleted.id).actor.as_deref(), Some(actor.id.as_str()));
}

const FIELDS: [&str; 11] =
    ["id", "name", "email", "username", "role", "superuser", "disabled", "emailVerified", "state", "mfaEnrolled", "lastSignInAt"];

/// Spec 12.7 R39 `admin_list`: the fields, the states, paging by `after`; a member gets `forbidden`.
#[tokio::test]
async fn admin_list() {
    let auth = TestAuth::start(tinycld()).await;
    let owner = auth.make_user("owner").await;
    let token = auth.sign_in(&owner).await.access_token;
    let invited = target(&auth, "member").await;
    let off = auth.make_user_with(NewTestUser { disabled: true, ..NewTestUser::default() }).await;
    let member = auth.make_user("member").await;
    let member_token = auth.sign_in(&member).await.access_token;
    let (database, enrolled) = (auth.database().clone(), member.id.clone());
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute("INSERT INTO _totp (user, secret, confirmed_at) VALUES (?1, x'00', 1)", [enrolled])?;
            Ok::<(), WriteError>(())
        })
    })
    .await
    .expect("the write ends")
    .expect("an enrolment");

    let mut seen = Vec::new();
    let mut after: Option<String> = None;
    let mut pages = 0;
    loop {
        let path = match &after {
            Some(id) => format!("/api/auth/admin/users?limit=2&after={id}"),
            None => "/api/auth/admin/users?limit=2".to_string(),
        };
        let reply = auth.http().with_bearer(&token).get(&path).await;
        assert_eq!(reply.status, 200, "{reply:?}");
        let page = reply.json();
        let users = page["users"].as_array().expect("users").clone();
        assert!(users.len() <= 2, "{page}");
        pages += 1;
        seen.extend(users);
        match page["next"].as_str() {
            Some(next) => after = Some(next.to_string()),
            None => break,
        }
    }
    assert_eq!(pages, 2, "4 users in pages of 2");
    let ids: Vec<&str> = seen.iter().filter_map(|user| user["id"].as_str()).collect();
    let mut expected = vec![owner.id.as_str(), invited.id.as_str(), off.id.as_str(), member.id.as_str()];
    expected.sort_unstable();
    assert_eq!(ids, expected, "each user one time, in id order");
    let user = |id: &str| seen.iter().find(|user| user["id"] == id).cloned().expect("the user");
    for each in &seen {
        let mut keys: Vec<&str> = each.as_object().expect("an object").keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut fields = FIELDS.to_vec();
        fields.sort_unstable();
        assert_eq!(keys, fields, "{each}");
    }
    assert_eq!(user(&invited.id)["state"], "invited");
    assert_eq!(user(&invited.id)["lastSignInAt"], Value::Null);
    assert_eq!(user(&off.id)["state"], "disabled");
    assert_eq!(user(&off.id)["disabled"], true);
    let signed_in = user(&member.id);
    assert_eq!((signed_in["state"].clone(), signed_in["mfaEnrolled"].clone()), (json!("active"), json!(true)));
    assert!(signed_in["lastSignInAt"].is_i64(), "{signed_in}");
    assert_eq!(signed_in["email"], member.email.as_str());
    assert_eq!(user(&owner.id)["mfaEnrolled"], false);
    // A member is no manager.
    let reply = auth.http().with_bearer(&member_token).get("/api/auth/admin/users").await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{reply:?}");
}

/// Spec 12.7 R48 `admin_events`: a superuser reads each user's events, with the filters `user` and `event`, newest
/// first, in pages; a member gets `forbidden`.
#[tokio::test]
async fn admin_events() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let (a, b) = (auth.make_user("member").await, auth.make_user("member").await);
    let a_token = auth.sign_in(&a).await.access_token;
    auth.sign_in(&b).await;
    let renamed =
        auth.http().with_bearer(&a_token).send("PATCH", "/api/auth/me", Some("application/json"), body(&json!({"name": "A"}))).await;
    assert_eq!(renamed.status, 200, "{renamed:?}");
    let events = |path: String| {
        let http = auth.http().with_bearer(&token);
        async move {
            let reply = http.get(&path).await;
            assert_eq!(reply.status, 200, "{path}: {reply:?}");
            reply.json()
        }
    };
    let all = events("/api/auth/admin/events".into()).await;
    let users: Vec<&str> = all["events"].as_array().expect("events").iter().filter_map(|event| event["user"].as_str()).collect();
    assert!(users.contains(&a.id.as_str()) && users.contains(&b.id.as_str()), "{all}");
    let of_a = events(format!("/api/auth/admin/events?user={}", a.id)).await;
    let names: Vec<&str> = of_a["events"].as_array().expect("events").iter().filter_map(|event| event["event"].as_str()).collect();
    assert_eq!(names, ["user.renamed", "sign_in"], "newest first: {of_a}");
    assert!(of_a["events"].as_array().expect("events").iter().all(|event| event["user"] == a.id.as_str()), "{of_a}");
    let sign_ins = events(format!("/api/auth/admin/events?event=sign_in&user={}", b.id)).await;
    assert_eq!(sign_ins["events"].as_array().expect("events").len(), 1, "{sign_ins}");
    assert_eq!(sign_ins["events"][0]["user"], b.id.as_str());
    // Pages: one event, then the next with `before`.
    let first = events(format!("/api/auth/admin/events?user={}&limit=1", a.id)).await;
    assert_eq!(first["events"][0]["event"], "user.renamed");
    let next = first["next"].as_i64().expect("a next page");
    let second = events(format!("/api/auth/admin/events?user={}&limit=1&before={next}", a.id)).await;
    assert_eq!(second["events"][0]["event"], "sign_in", "{second}");
    // A member is no manager.
    let reply = auth.http().with_bearer(&a_token).get("/api/auth/admin/events").await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{reply:?}");
}

fn names_and_users(page: &Value) -> Vec<(String, String)> {
    page["events"]
        .as_array()
        .expect("events")
        .iter()
        .map(|event| (event["event"].as_str().unwrap_or("").to_string(), event["user"].as_str().unwrap_or("").to_string()))
        .collect()
}

/// R48 for a manager (the manager view): an admin reads the `user.role_changed` row of a member that a real R43 of the
/// admin made, and not the superuser's `sign_in`. A `user` filter on the superuser is an empty page. A member is
/// `forbidden`.
#[tokio::test]
async fn manager_reads_events() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    auth.sign_in(&root).await;
    let admin = auth.make_user("admin").await;
    let admin_token = auth.sign_in(&admin).await.access_token;
    let member = auth.make_user("member").await;
    let member_token = auth.sign_in(&member).await.access_token;
    let changed = patch(&auth, &admin_token, &member.id, &json!({"role": "guest"})).await;
    assert_eq!(changed.status, 200, "{changed:?}");
    let reply = auth.http().with_bearer(&admin_token).get("/api/auth/admin/events").await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let page = reply.json();
    let rows = names_and_users(&page);
    assert!(rows.contains(&("user.role_changed".to_string(), member.id.clone())), "{page}");
    let changed_row = page["events"].as_array().expect("events").iter().find(|event| event["event"] == "user.role_changed");
    let changed_row = changed_row.expect("the role change row");
    assert_eq!(changed_row["actor"], admin.id.as_str(), "{page}");
    assert_eq!(changed_row["detail"], json!({"old": "member", "new": "guest"}), "{page}");
    assert!(!rows.contains(&("sign_in".to_string(), root.id.clone())), "the superuser's sign_in: {page}");
    assert!(rows.iter().all(|(_, user)| *user != root.id.as_str()), "{page}");
    let of_root = auth.http().with_bearer(&admin_token).get(&format!("/api/auth/admin/events?user={}", root.id)).await;
    assert_eq!(of_root.status, 200, "{of_root:?}");
    assert_eq!(of_root.json(), json!({"events": [], "next": null}));
    let reply = auth.http().with_bearer(&member_token).get("/api/auth/admin/events").await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{reply:?}");
}

/// R48 with the `read` `admin` API token of a superuser that was demoted and is now a manager: the token is `forbidden`
/// (the scope `admin` works only while the user is a superuser, spec 22; an API token never reads as a manager). The
/// twin: a session of the same user reads the manager view.
#[tokio::test]
async fn demoted_superuser_token_reads_no_events() {
    let auth = TestAuth::start(tinycld()).await;
    // The last superuser cannot lose the flag: this one stays.
    auth.make_superuser().await;
    let user = auth.make_superuser().await;
    let token = auth.api_token(&user, &["read", "admin"]).await;
    let reply = auth.http().with_bearer(&token).get("/api/auth/admin/events").await;
    assert_eq!(reply.status, 200, "the token reads while its user is a superuser: {reply:?}");
    let service = auth.auth().clone();
    let id = user.id.clone();
    ferrobase_spawn::spawn_blocking(move || {
        ferrobase_auth::ops::user_set_superuser(&service, &CLI, &id, false)?;
        ferrobase_auth::ops::user_set_role(&service, &CLI, &id, "admin")
    })
    .await
    .expect("the ops end")
    .expect("the demote and the role");
    auth.user_changes_settled().await;
    let reply = auth.http().with_bearer(&token).get("/api/auth/admin/events").await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{reply:?}");
    let session = auth.sign_in(&user).await.access_token;
    let reply = auth.http().with_bearer(&session).get("/api/auth/admin/events").await;
    assert_eq!(reply.status, 200, "the session of the manager reads: {reply:?}");
}

/// R48 `since` and `until`: `since` keeps the rows with `at >= since`, `until` the rows with `at < until`.
#[tokio::test]
async fn admin_events_since_until() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let a = auth.make_user("member").await;
    let a_token = auth.sign_in(&a).await.access_token;
    auth.clock().advance(Duration::from_secs(60));
    let renamed =
        auth.http().with_bearer(&a_token).send("PATCH", "/api/auth/me", Some("application/json"), body(&json!({"name": "A"}))).await;
    assert_eq!(renamed.status, 200, "{renamed:?}");
    let events = |query: String| {
        let http = auth.http().with_bearer(&token);
        let path = format!("/api/auth/admin/events?user={}{query}", a.id);
        async move {
            let reply = http.get(&path).await;
            assert_eq!(reply.status, 200, "{query}: {reply:?}");
            let page = reply.json();
            let names: Vec<String> =
                page["events"].as_array().expect("events").iter().filter_map(|event| event["event"].as_str().map(str::to_string)).collect();
            (page, names)
        }
    };
    let (all, names) = events(String::new()).await;
    assert_eq!(names, ["user.renamed", "sign_in"], "{all}");
    let renamed_at = all["events"][0]["at"].as_i64().expect("at");
    let signed_at = all["events"][1]["at"].as_i64().expect("at");
    assert!(signed_at < renamed_at, "{all}");
    assert_eq!(events(format!("&since={renamed_at}")).await.1, ["user.renamed"]);
    assert_eq!(events(format!("&since={signed_at}")).await.1, ["user.renamed", "sign_in"]);
    assert_eq!(events(format!("&until={renamed_at}")).await.1, ["sign_in"]);
    assert_eq!(events(format!("&since={signed_at}&until={renamed_at}")).await.1, ["sign_in"]);
    assert_eq!(events(format!("&since={}", renamed_at + 1)).await.1, Vec::<String>::new());
}

/// Spec 19.3: R44 and R43 with `superuser` need a proof of the last 10 minutes. After 11 minutes each is
/// `reauth_required`; R43 with `name` needs none; after R8 each passes.
#[tokio::test]
async fn step_up_on_delete() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let signed = auth.sign_in(&root).await;
    let member = target(&auth, "member").await;
    auth.clock().advance(Duration::from_secs(11 * 60));
    // The access token is past its `exp` now: a refresh gives a new one, and does not renew the proof.
    let refreshed = auth.http().post("/api/auth/refresh", &json!({"refreshToken": signed.refresh_token})).await;
    assert_eq!(refreshed.status, 200, "{refreshed:?}");
    let token = refreshed.json()["accessToken"].as_str().expect("a token").to_string();
    let reply = delete(&auth, &token, &member.id).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "reauth_required"), "{reply:?}");
    // With a new owner and a dry run too (plan offboard, D4): the query changes no check.
    let heir = target(&auth, "member").await;
    let path = format!("/api/auth/admin/users/{}?transferTo={}&dryRun=true", member.id, heir.id);
    let reply = auth.http().with_bearer(&token).send("DELETE", &path, Some("application/json"), Vec::new()).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "reauth_required"), "{reply:?}");
    let reply = patch(&auth, &token, &member.id, &json!({"superuser": true})).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "reauth_required"), "{reply:?}");
    assert!(exists(&auth, &member.id));
    let reply = patch(&auth, &token, &member.id, &json!({"name": "No step"})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    // The positive control: after R8, each passes.
    let proof = auth.http().with_bearer(&token).post("/api/auth/reauth", &json!({"password": root.password})).await;
    assert_eq!(proof.status, 200, "{proof:?}");
    let reply = patch(&auth, &token, &member.id, &json!({"superuser": true})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let reply = patch(&auth, &token, &member.id, &json!({"superuser": false})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let reply = delete(&auth, &token, &member.id).await;
    assert_eq!(reply.status, 200, "{reply:?}");
}

/// The rows of a user that a delete takes (spec 6a, the security checklist "no leftovers"): each counts the rows of the
/// user `?1`.
const LEFTOVERS: [&str; 11] = [
    "SELECT count(*) FROM _credentials WHERE user = ?1",
    "SELECT count(*) FROM _auth_tokens WHERE user = ?1",
    "SELECT count(*) FROM _pending WHERE user = ?1",
    "SELECT count(*) FROM _otp WHERE user = ?1",
    "SELECT count(*) FROM _totp WHERE user = ?1",
    "SELECT count(*) FROM _recovery_codes WHERE user = ?1",
    "SELECT count(*) FROM _api_tokens WHERE user = ?1",
    "SELECT count(*) FROM _oauth_identities WHERE user = ?1",
    "SELECT count(*) FROM _push_devices WHERE user = ?1",
    "SELECT count(*) FROM group_members WHERE user = ?1",
    "SELECT count(*) FROM app_passwords WHERE user = ?1",
];

fn count_of(auth: &TestAuth, sql: &'static str, value: &str) -> i64 {
    let value = value.to_string();
    auth.database().auth_read(move |conn| conn.query_row(sql, [value], |row| row.get(0))).expect("a count")
}

/// The fields of the `users` row `id` that a delete sets or keeps: name, deleted, disabled, superuser, role, email,
/// username, email_verified.
type StateRow = (String, bool, bool, bool, String, Option<String>, Option<String>, bool);

fn state_of(auth: &TestAuth, id: &str) -> StateRow {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row(
                "SELECT name, deleted, disabled, superuser, role, email, username, email_verified FROM users WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)),
            )
        })
        .expect("the row stays")
}

/// A group membership of `user` (`m<n>` in the group `g<n>`), as server code writes it: the ids of the membership.
fn membership_of(auth: &TestAuth, user: &str, n: usize) -> String {
    let (group, member) = (ferrobase_data::test_id(&format!("g{n}")), ferrobase_data::test_id(&format!("m{n}")));
    let text = |value: &str| ferrobase_data::Value::Text(value.to_string());
    let group_row: ferrobase_data::Row = [("id".to_string(), text(&group)), ("name".to_string(), text(&format!("group {n}")))].into();
    let member_row: ferrobase_data::Row =
        [("id".to_string(), text(&member)), ("group_id".to_string(), text(&group)), ("user".to_string(), text(user))].into();
    let collection = |name: &str| ferrobase_data::CollectionName::parse(name).expect("a name");
    let ops = vec![
        ferrobase_data::Op::Insert { collection: collection("user_groups"), row: group_row },
        ferrobase_data::Op::Insert { collection: collection("group_members"), row: member_row },
    ];
    auth.database().system_write(ops, |_| Ok::<(), WriteError>(())).expect("the membership");
    member
}

/// What a deleted user leaves (Review Focus 5; spec 6a): after R44, the socket op `user.delete` and the op of the CLI,
/// the row stays with its name, `deleted` and `disabled` true, `superuser` false, the empty role and no address; no
/// private row, membership or app password of the user is left, and the deletes of the membership and of the app
/// password are captured (each has a tombstone); the event `user.deleted` has the old address. The refresh token is
/// `invalid_refresh`, the access token is `session_ended` on HTTP, and the socket closed with 4003. No mail token gives
/// the user a credential (Q2). The address can be invited again with a new id; R40 with the old id is `conflict`. The
/// positive control: another user's tokens work.
#[tokio::test]
async fn deleted_user_leftovers() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let other = auth.make_user("member").await;
    let other_signed = auth.sign_in(&other).await;
    for (n, path) in ["R44", "socket", "CLI"].into_iter().enumerate() {
        // A username, and on one path the flag `superuser` (root stays a superuser), so the state shows that each goes.
        let new = NewTestUser { username: Some(format!("gone{n}")), superuser: path == "CLI", ..NewTestUser::default() };
        let user = auth.make_user_with(new).await;
        let mut held = hold(&auth, auth.sign_in(&user).await).await;
        let mail_tokens = mail_tokens_of(&auth, &user, &held.signed.access_token, n).await;
        // The verification (R16) before the delete, so the state shows that `email_verified` goes; its token is then
        // used, and the loop below finds it refused as the others.
        let (verify_path, verify_body) = &mail_tokens[1];
        assert_eq!(auth.http().post(verify_path, verify_body).await.status, 204, "{path}: the verification");
        assert!(state_of(&auth, &user.id).7, "{path}: verified");
        // An API token of the user and its open socket (plan Task 28), made before the TOTP enrolment (R30 needs a
        // proof with the second factor after it).
        let api_token = api_token_of(&auth, &held.signed.access_token).await;
        let (mut token_client, ready) = auth.socket(&api_token).await;
        assert_eq!(ready["t"], "ready", "{ready}");
        let app_password = held_app_password(&auth, &held.signed.access_token).await;
        let membership = membership_of(&auth, &user.id, n);
        // A pending step of the user (plan Task 25), from a sign-in after a TOTP enrolment.
        let secret = auth.enrol_totp(&user.id).await;
        let pending = pending_step(&auth, &user).await;
        let name = state_of(&auth, &user.id).0;
        match path {
            "R44" => {
                let reply = delete(&auth, &token, &user.id).await;
                assert_eq!(reply.status, 200, "{reply:?}");
            }
            "socket" => {
                let answer = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": user.id}})).await;
                assert_eq!(answer["ok"], true, "{answer}");
            }
            _ => {
                let (service, id) = (auth.auth().clone(), user.id.clone());
                ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_delete(&service, &CLI, &id))
                    .await
                    .expect("the delete ends")
                    .expect("the delete");
            }
        }
        auth.user_changes_settled().await;
        let what = path;
        assert_eq!(state_of(&auth, &user.id), (name, true, true, false, String::new(), None, None, false), "{what}: the row");
        for sql in LEFTOVERS {
            assert_eq!(count_of(&auth, sql, &user.id), 0, "{what}: {sql}");
        }
        for id in [&membership, &app_password] {
            assert_eq!(count_of(&auth, "SELECT count(*) FROM _tombstones WHERE id = ?1", id), 1, "{what}: the delete of {id} is captured");
        }
        assert_eq!(event_of(&auth, "user.deleted", &user.id).detail["email"], user.email.as_str(), "{what}: the event");
        assert_eq!(held.client.close_before_pong().await, Some(4003), "{what}");
        assert_eq!(token_client.close_before_pong().await, Some(4003), "{what}: the API token's socket");
        let by_token = auth.http().with_bearer(&api_token).get("/api/auth/me").await;
        assert_eq!((by_token.status, code(&by_token).as_str()), (401, "invalid_token"), "{what}: {by_token:?}");
        let refresh = auth.http().post("/api/auth/refresh", &json!({"refreshToken": held.signed.refresh_token})).await;
        assert_eq!((refresh.status, code(&refresh).as_str()), (401, "invalid_refresh"), "{what}: {refresh:?}");
        let me = auth.http().with_bearer(&held.signed.access_token).get("/api/auth/me").await;
        assert_eq!((me.status, code(&me).as_str()), (401, "session_ended"), "{what}: {me:?}");
        // The mail tokens of the user (plan Task 22): the normal answer of an unknown token. The reset and the email
        // change give the user no credential (Q2).
        for (path, body) in &mail_tokens {
            let reply = auth.http().post(path, body).await;
            assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_token"), "{what} {path}: {reply:?}");
            assert_eq!(count_of(&auth, LEFTOVERS[0], &user.id), 0, "{what} {path}: no credential");
        }
        let verify =
            auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending, "code": totp_now(&auth, secret.as_slice())})).await;
        assert_eq!((verify.status, code(&verify).as_str()), (401, "pending_expired"), "{what}: {verify:?}");
        // The address is free at once: an invite of it with a new id passes; the old id stays taken (rulings 4 and 6).
        let again = json!({"id": ferrobase_data::test_id(&format!("again{n}")), "email": user.email, "role": "member"});
        let invited = auth.http().with_bearer(&token).post("/api/auth/admin/users", &again).await;
        assert_eq!(invited.status, 200, "{what}: the address again: {invited:?}");
        let same_id = json!({"id": user.id, "email": format!("other{n}@example.test"), "role": "member"});
        let refused = auth.http().with_bearer(&token).post("/api/auth/admin/users", &same_id).await;
        assert_eq!((refused.status, code(&refused).as_str()), (409, "conflict"), "{what}: the old id: {refused:?}");
    }
    // The positive control of the pending step: a live user's step gives a session.
    let live = auth.make_user("member").await;
    let secret = auth.enrol_totp(&live.id).await;
    let pending = pending_step(&auth, &live).await;
    let verify = auth.http().post("/api/auth/mfa/verify", &json!({"pending": pending, "code": totp_now(&auth, secret.as_slice())})).await;
    assert_eq!(verify.status, 200, "{verify:?}");
    // The positive control of the mail tokens: a live user's tokens work. One user for each kind: a use of R14 or R18
    // ends the other open tokens of its user (review 22, item 1).
    for kind in 0..3 {
        let live = auth.make_user("member").await;
        let signed = auth.sign_in(&live).await;
        let (path, body) = mail_tokens_of(&auth, &live, &signed.access_token, 9 + kind).await.swap_remove(kind);
        assert_eq!(auth.http().post(&path, &body).await.status, 204, "{path}");
    }
    let me = auth.http().with_bearer(&other_signed.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "{me:?}");
    let refresh = auth.http().post("/api/auth/refresh", &json!({"refreshToken": other_signed.refresh_token})).await;
    assert_eq!(refresh.status, 200, "{refresh:?}");
    // The positive control of the API token: a live user's token works.
    let other_token = api_token_of(&auth, &auth.sign_in(&other).await.access_token).await;
    assert_eq!(auth.http().with_bearer(&other_token).get("/api/auth/me").await.status, 200);
}

/// Spec 6a, `user.purge` (the seeds' removal): a row that is not deleted is `not_deleted` and stays; an unknown id is
/// `not_found`; a deleted row goes, and its membership row with it (the foreign key, here of a row that a raw write in
/// the scope added after the delete). The twin: another user's row and membership stay.
#[tokio::test]
async fn purge_takes_only_a_deleted_row() {
    let auth = TestAuth::start(tinycld()).await;
    let (user, other) = (target(&auth, "member").await, target(&auth, "member").await);
    let purge = |id: &str| ferrobase_auth::ops::user_purge(auth.auth(), id).map_err(|error| error.code);
    assert_eq!(purge(&user.id), Err("not_deleted"));
    assert!(exists(&auth, &user.id) && !is_deleted(&auth, &user.id));
    assert_eq!(purge(&ferrobase_data::test_id("nobody")), Err("not_found"));
    ferrobase_auth::ops::user_delete(auth.auth(), &CLI, &user.id).expect("the delete");
    let membership = membership_of(&auth, &user.id, 1);
    let kept = membership_of(&auth, &other.id, 2);
    assert_eq!(purge(&user.id), Ok(()));
    assert!(!exists(&auth, &user.id), "the row is gone");
    assert_eq!(count_of(&auth, "SELECT count(*) FROM group_members WHERE id = ?1", &membership), 0, "the foreign key took it");
    assert_eq!(count_of(&auth, "SELECT count(*) FROM _tombstones WHERE id = ?1", &membership), 1, "the cascade is captured");
    assert!(exists(&auth, &other.id));
    assert_eq!(count_of(&auth, "SELECT count(*) FROM group_members WHERE id = ?1", &kept), 1);
}

/// A new API token with the scope `read`, made by R30 with `access` (a session of the last minutes).
async fn api_token_of(auth: &TestAuth, access: &str) -> String {
    let reply = auth
        .http()
        .with_bearer(access)
        .post("/api/auth/tokens", &json!({"name": "a script", "scopes": ["read"], "expiresInDays": 30}))
        .await;
    assert_eq!(reply.status, 200, "{reply:?}");
    reply.json()["token"].as_str().expect("a token").to_string()
}

/// The id of a new app password of the session `access` (R54).
async fn held_app_password(auth: &TestAuth, access: &str) -> String {
    let reply = auth.http().with_bearer(access).post("/api/auth/app-passwords", &json!({"name": "a phone"})).await;
    assert_eq!(reply.status, 200, "R54 answers 200 (status {})", reply.status);
    reply.json()["id"].as_str().unwrap_or_else(|| panic!("the answer of 200 has no id")).to_string()
}

/// The pending token of a sign-in of `user`, who has a TOTP enrolment.
async fn pending_step(auth: &TestAuth, user: &TestUser) -> String {
    let reply = auth.http().post("/api/auth/sign-in", &json!({"name": user.email, "password": user.password})).await;
    let body = reply.json();
    body["pending"]["token"].as_str().unwrap_or_else(|| panic!("no pending step: {body}")).to_string()
}

/// The TOTP code of `secret` at the server's time now.
fn totp_now(auth: &TestAuth, secret: &[u8]) -> String {
    let step = u64::try_from(auth.clock().now_ms().div_euclid(30_000)).expect("a step");
    format!("{:06}", ferrobase_auth::totp::code_at(secret, step))
}

/// A reset, a verification and an email change token of `user` (R13, R15, R17, with `access` of a new sign-in), each
/// as the path and the body of its use (R14, R16, R18).
async fn mail_tokens_of(auth: &TestAuth, user: &TestUser, access: &str, n: usize) -> Vec<(String, Value)> {
    let bearer = auth.http().with_bearer(access);
    let new_email = format!("moved{n}@example.test");
    assert_eq!(auth.http().post("/api/auth/password/reset/request", &json!({"email": user.email})).await.status, 202);
    assert_eq!(bearer.post("/api/auth/email/verify/request", &json!({})).await.status, 202);
    assert_eq!(bearer.post("/api/auth/email/change/request", &json!({"email": new_email})).await.status, 202);
    let mails = auth.mails().await;
    let token = |to: &str, prefix: &str| {
        let text = &mails.iter().rev().find(|mail| mail.to == to && mail.text.contains(prefix)).expect("the mail").text;
        let start = text.find(prefix).expect("the token");
        text[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect::<String>()
    };
    vec![
        (
            "/api/auth/password/reset/confirm".to_string(),
            json!({"token": token(&user.email, "fb_reset_"), "password": "a new long password of the user"}),
        ),
        ("/api/auth/email/verify/confirm".to_string(), json!({"token": token(&user.email, "fb_verify_")})),
        ("/api/auth/email/change/confirm".to_string(), json!({"token": token(&new_email, "fb_email_")})),
    ]
}

/// An op of a manager on a user, as the admin routes run it.
type AdminOp = fn(&ferrobase_auth::Auth, &Actor, &str) -> ferrobase_auth::AuthResult<()>;

/// A change by the CLI while the op waits: it takes the target id and the actor id.
type Change = fn(&ferrobase_auth::Auth, &str, &str) -> ferrobase_auth::AuthResult<()>;

const CLI: Actor = Actor::Cli { uid: 0 };

/// Runs `op` of `actor` on `target` on its own thread and holds it after its reads, before its write; runs `change`
/// while the op waits; then releases the op. Returns the result of the op.
async fn race(auth: &TestAuth, actor: &Actor, target: &str, op: AdminOp, change: Change) -> ferrobase_auth::AuthResult<()> {
    let (reached, release) = auth.auth().hold_admin_write();
    let acting = {
        let (service, actor, target) = (auth.auth().clone(), actor.clone(), target.to_string());
        ferrobase_spawn::spawn_thread(move || op(&service, &actor, &target))
    };
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the op reached its write");
    let Actor::User { id: actor_id, .. } = actor else { panic!("a user actor") };
    let (service, target, actor_id) = (auth.auth().clone(), target.to_string(), actor_id.to_string());
    ferrobase_spawn::spawn_blocking(move || change(&service, &target, &actor_id)).await.expect("the change ends").expect("the change");
    release.send(()).expect("the op waits");
    ferrobase_spawn::spawn_blocking(move || acting.join().expect("the op ends")).await.expect("the wait ends")
}

/// A signed-in admin and its actor, as the routes read it from the session row.
async fn admin_actor(auth: &TestAuth) -> (TestUser, Signed, Actor) {
    let admin = auth.make_user("admin").await;
    let signed = auth.sign_in(&admin).await;
    let actor = auth.auth().actor_of(&signed.session).expect("a read").expect("the actor");
    (admin, signed, actor)
}

fn disabled(auth: &TestAuth, id: &str) -> bool {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT disabled FROM users WHERE id = ?1", [id], |row| row.get(0)))
        .expect("a row")
}

/// Review 20, item 1 (and the ruling after Task 20): each op of a manager checks the actor and the target again inside
/// its write transaction. A target that was promoted, or an actor that was demoted or disabled, while the op waited
/// between its reads and its write, is refused, and nothing changes. The positive control: the same op with no change
/// in between passes.
#[tokio::test]
async fn admin_checks_run_inside_the_write() {
    let auth = TestAuth::start(tinycld()).await;
    let disable: AdminOp = |auth, actor, id| ferrobase_auth::ops::user_set_disabled(auth, actor, id, true).map(|_| ());
    let remove: AdminOp = |auth, actor, id| ferrobase_auth::ops::user_delete(auth, actor, id);
    let end: AdminOp = |auth, actor, id| ferrobase_auth::ops::user_end_sessions(auth, actor, id).map(|_| ());
    let promote: Change = |auth, target, _| ferrobase_auth::ops::user_set_role(auth, &CLI, target, "owner").map(|_| ());
    let make_superuser: Change = |auth, target, _| ferrobase_auth::ops::user_set_superuser(auth, &CLI, target, true).map(|_| ());
    let demote_actor: Change = |auth, _, actor| ferrobase_auth::ops::user_set_role(auth, &CLI, actor, "member").map(|_| ());
    let disable_actor: Change = |auth, _, actor| ferrobase_auth::ops::user_set_disabled(auth, &CLI, actor, true).map(|_| ());
    let nothing: Change = |_, _, _| Ok(());
    let cases: [(&str, AdminOp, Change, Option<&str>); 6] = [
        ("disable, the target promoted", disable, promote, Some("forbidden")),
        ("delete, the target made a superuser", remove, make_superuser, Some("forbidden")),
        ("end sessions, the actor demoted", end, demote_actor, Some("forbidden")),
        ("disable, the actor disabled", disable, disable_actor, Some("session_ended")),
        ("disable, no change", disable, nothing, None),
        ("delete, no change", remove, nothing, None),
    ];
    for (what, op, change, refused) in cases {
        let (_, _, actor) = admin_actor(&auth).await;
        let member = target(&auth, "member").await;
        let result = race(&auth, &actor, &member.id, op, change).await;
        match refused {
            Some(expected) => {
                let error = result.expect_err(what);
                assert_eq!(error.code, expected, "{what}: {error:?}");
                assert!(exists(&auth, &member.id) && !disabled(&auth, &member.id), "{what}: nothing changed");
            }
            None => result.unwrap_or_else(|error| panic!("{what}: {error:?}")),
        }
    }
}

/// Review 20, item 1, through a route: an actor that is demoted while R43 waits before its write gets `forbidden`, and
/// the name does not change.
#[tokio::test]
async fn admin_route_with_an_actor_demoted_mid_request() {
    let auth = TestAuth::start(tinycld()).await;
    let (admin, signed, _) = admin_actor(&auth).await;
    let member = target(&auth, "member").await;
    let (reached, release) = auth.auth().hold_admin_write();
    let request = {
        let (http, id) = (auth.http().with_bearer(&signed.access_token), member.id.clone());
        ferrobase_spawn::spawn(async move {
            http.send("PATCH", &format!("/api/auth/admin/users/{id}"), Some("application/json"), body(&json!({"name": "Renamed"}))).await
        })
    };
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("R43 reached its write");
    let (service, id) = (auth.auth().clone(), admin.id.clone());
    ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_set_role(&service, &CLI, &id, "member"))
        .await
        .expect("the change ends")
        .expect("a demotion");
    release.send(()).expect("R43 waits");
    let reply = request.await.expect("the request ends");
    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{reply:?}");
    let id = member.id.clone();
    let name: String = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT name FROM users WHERE id = ?1", [id], |row| row.get(0)))
        .expect("a row");
    assert_ne!(name, "Renamed");
}

/// Plan mail-1b, Task 4 (item M7): for a user actor, `Act::Disable` has the rule of `Act::Change` for each actor role,
/// each target role, a superuser actor and target, and the own row (refused). The positive and the refused cells are
/// both there. The route: R43 `disabled: true` of an admin passes on a member and is `forbidden` on an owner.
#[tokio::test]
async fn disable_has_the_rule_of_change() {
    let auth = TestAuth::start(tinycld()).await;
    let settings = auth.auth().settings().as_ref().clone();
    let (mut passed, mut refused) = (0, 0);
    for superuser in [false, true] {
        for actor_role in ROLES.into_iter().chain(["boss"]) {
            let actor = Actor::User {
                id: UserId::from("actor".to_string()),
                session: "s".into(),
                superuser,
                role: actor_role.into(),
                api_token: false,
            };
            for target_role in ROLES.into_iter().chain(["intern"]) {
                for (target_id, target_superuser) in [("target", false), ("target", true), ("actor", false)] {
                    let row = UserRow { id: target_id.into(), role: target_role.into(), superuser: target_superuser };
                    let change = manage::allow(&settings, &actor, Some(&row), Act::Change).map_err(|error| error.code);
                    let disable = manage::allow(&settings, &actor, Some(&row), Act::Disable).map_err(|error| error.code);
                    let what = format!("superuser {superuser}, {actor_role} on {target_role} ({target_id}, superuser {target_superuser})");
                    assert_eq!(disable, change, "{what}");
                    if target_id == "actor" {
                        assert_eq!(disable, Err("forbidden"), "the own row: {what}");
                    }
                    if disable.is_ok() { passed += 1 } else { refused += 1 }
                }
            }
        }
    }
    assert!(passed > 0 && refused > 0, "both kinds of cell: {passed} passed, {refused} refused");
    auth.make_user("owner").await;
    let (_, signed, _) = admin_actor(&auth).await;
    let member = target(&auth, "member").await;
    let reply = patch(&auth, &signed.access_token, &member.id, &json!({"disabled": true})).await;
    assert_eq!(reply.status, 200, "an admin disables a member: {reply:?}");
    let owner = target(&auth, "owner").await;
    let reply = patch(&auth, &signed.access_token, &owner.id, &json!({"disabled": true})).await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "an admin does not disable an owner: {reply:?}");
}

/// Spec 6a, "Lists" (ruling 9): R39 leaves out a deleted row; a superuser gets the deleted rows, and only them, with
/// `?deleted=true`, each with `state: "deleted"` and the fields of each row; `?deleted=false` is the default. A manager
/// who is not a superuser gets `forbidden` for `?deleted=true`; a value other than `true` and `false` is
/// `invalid_request`.
#[tokio::test]
async fn admin_list_of_deleted_users() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let owner = auth.make_user("owner").await;
    let owner_token = auth.sign_in(&owner).await.access_token;
    let (gone, live) = (target(&auth, "member").await, target(&auth, "member").await);
    assert_eq!(delete(&auth, &token, &gone.id).await.status, 200);
    let ids = |page: &Value| -> BTreeSet<String> {
        page["users"].as_array().expect("users").iter().filter_map(|user| user["id"].as_str().map(ToString::to_string)).collect()
    };
    let expected: BTreeSet<String> = [&root.id, &owner.id, &live.id].into_iter().cloned().collect();
    for (who, bearer) in [("superuser", &token), ("manager", &owner_token)] {
        for path in ["/api/auth/admin/users", "/api/auth/admin/users?deleted=false"] {
            let reply = auth.http().with_bearer(bearer).get(path).await;
            assert_eq!(reply.status, 200, "{who} {path}: {reply:?}");
            assert_eq!(ids(&reply.json()), expected, "{who} {path}: no deleted row");
        }
    }
    let reply = auth.http().with_bearer(&token).get("/api/auth/admin/users?deleted=true").await;
    assert_eq!(reply.status, 200, "{reply:?}");
    let page = reply.json();
    assert_eq!(ids(&page), BTreeSet::from([gone.id.clone()]), "only the deleted rows: {page}");
    let row = &page["users"][0];
    let keys: BTreeSet<&str> = row.as_object().expect("an object").keys().map(String::as_str).collect();
    assert_eq!(keys, FIELDS.into_iter().collect(), "{row}");
    assert_eq!((row["state"].as_str(), row["disabled"].as_bool(), row["email"].is_null()), (Some("deleted"), Some(true), true), "{row}");
    let reply = auth.http().with_bearer(&owner_token).get("/api/auth/admin/users?deleted=true").await;
    assert_eq!((reply.status, code(&reply).as_str()), (403, "forbidden"), "{reply:?}");
    let reply = auth.http().with_bearer(&token).get("/api/auth/admin/users?deleted=yes").await;
    assert_eq!((reply.status, code(&reply).as_str()), (400, "invalid_request"), "{reply:?}");
}

/// The count of the events of `user`.
fn events_of(auth: &TestAuth, user: &str) -> i64 {
    count_of(auth, "SELECT count(*) FROM _auth_events WHERE user = ?1", user)
}

/// Spec 6a, "Deleted is final" (ruling 5): each admin op on a deleted user answers `not_found` on each path: the routes
/// R41 to R47 (R43 with each field), impersonation (R33), each `user.*` op, `session.token` and the `app_password.*`
/// ops of the control socket (by the id and by the old address), and the users handle of a Rust package. None of
/// them writes an event or changes the row. The twin: the same superuser ends the sessions of a live user (R47) and a
/// socket op disables it.
#[tokio::test]
async fn admin_ops_on_a_deleted_user_are_not_found() {
    let auth = TestAuth::start(tinycld()).await;
    let root = auth.make_superuser().await;
    let token = auth.sign_in(&root).await.access_token;
    let (gone, live) = (auth.make_user("member").await, auth.make_user("member").await);
    assert_eq!(delete(&auth, &token, &gone.id).await.status, 200);
    auth.user_changes_settled().await;
    let (row, events) = (state_of(&auth, &gone.id), events_of(&auth, &gone.id));
    // Each path, with its status (404 for a socket op and the package handle, which have none) and its code ("none"
    // for an answer with none).
    let code = |reply: &Reply| {
        let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
        body["error"]["code"].as_str().unwrap_or("none").to_string()
    };
    let mut answers = BTreeSet::new();
    for route in ["R41", "R42", "R43", "R44", "R45", "R46", "R47"] {
        let reply = call(&auth, &token, route, &gone.id, "member").await;
        answers.insert((route.to_string(), reply.status, code(&reply)));
    }
    let fields = [
        ("disabled true", json!({"disabled": true})),
        ("disabled false", json!({"disabled": false})),
        ("role", json!({"role": "admin"})),
        ("superuser", json!({"superuser": true})),
    ];
    for (field, value) in fields {
        let reply = patch(&auth, &token, &gone.id, &value).await;
        answers.insert((format!("R43 {field}"), reply.status, code(&reply)));
    }
    let reply = auth.http().with_bearer(&token).post("/api/auth/impersonate", &json!({"user": gone.id})).await;
    answers.insert(("R33".to_string(), reply.status, code(&reply)));
    let ops = [
        ("user.set_password", json!({"password": "a new long password of the user"})),
        ("user.set_role", json!({"role": "admin"})),
        ("user.set_superuser", json!({"on": true})),
        ("user.disable", json!({})),
        ("user.enable", json!({})),
        ("user.delete", json!({})),
        ("user.end_sessions", json!({})),
        ("user.reset_mfa", json!({})),
        ("session.token", json!({})),
        ("app_password.list", json!({})),
        ("app_password.revoke", json!({})),
    ];
    for (kind, user) in [("id", gone.id.as_str()), ("address", gone.email.as_str())] {
        for (op, args) in &ops {
            let mut args = args.clone();
            args["user"] = json!(user);
            let answer = auth.control(&json!({"v": 1, "op": op, "args": args})).await;
            let code = answer["error"]["code"].as_str().unwrap_or("none").to_string();
            answers.insert((format!("{op} by {kind}"), 404, code));
        }
    }
    let package = Actor::Package { name: "fbtest".to_string() };
    let by_package = auth.auth().disable_with_reason(&package, &gone.id, "five hard bounces").await;
    answers.insert(("package disable".to_string(), 404, by_package.map_or_else(|error| error.code.to_string(), |_| "none".into())));
    let expected: BTreeSet<(String, u16, String)> =
        answers.iter().map(|(path, _, _)| (path.clone(), 404, "not_found".to_string())).collect();
    assert_eq!(answers, expected, "each path is not_found");
    assert_eq!(answers.len(), 7 + 4 + 1 + 2 * ops.len() + 1, "each path ran");
    assert_eq!((state_of(&auth, &gone.id), events_of(&auth, &gone.id)), (row, events), "no change and no event");
    // The twin: a live user.
    assert_eq!(call(&auth, &token, "R47", &live.id, "member").await.status, 204);
    let answer = auth.control(&json!({"v": 1, "op": "user.disable", "args": {"user": live.id}})).await;
    assert_eq!(answer["ok"], true, "{answer}");
}

/// Spec 6a, ruling 5, inside the write (review 20, item 1): a target that a CLI delete puts in the state "deleted" while
/// the op of a manager waits between its reads and its write is `not_found`, and the op writes no event: the one new
/// event of the user is `user.deleted`.
#[tokio::test]
async fn a_target_deleted_inside_the_write_is_not_found() {
    let auth = TestAuth::start(tinycld()).await;
    let disable: AdminOp = |auth, actor, id| ferrobase_auth::ops::user_set_disabled(auth, actor, id, true).map(|_| ());
    let remove: AdminOp = |auth, actor, id| ferrobase_auth::ops::user_delete(auth, actor, id);
    let end: AdminOp = |auth, actor, id| ferrobase_auth::ops::user_end_sessions(auth, actor, id).map(|_| ());
    let delete_target: Change = |auth, target, _| ferrobase_auth::ops::user_delete(auth, &CLI, target);
    let mut codes = BTreeSet::new();
    for (what, op) in [("disable", disable), ("delete", remove), ("end sessions", end)] {
        let (_, _, actor) = admin_actor(&auth).await;
        let member = target(&auth, "member").await;
        let before = events_of(&auth, &member.id);
        let result = race(&auth, &actor, &member.id, op, delete_target).await;
        codes.insert((what, result.map_or_else(|error| error.code.to_string(), |()| "passed".into())));
        assert_eq!(events_of(&auth, &member.id), before + 1, "{what}: only the event of the delete");
        assert!(is_deleted(&auth, &member.id), "{what}");
    }
    let expected: BTreeSet<_> = codes.iter().map(|(what, _)| (*what, "not_found".to_string())).collect();
    assert_eq!(codes, expected);
}
