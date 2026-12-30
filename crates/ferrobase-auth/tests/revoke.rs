//! Revocation reaches sockets (spec 9.4, 28 "Revocation reaches sockets", 29a; plan Task 15; rulings R-c and R-f).
//! Each test holds open, subscribed sockets: user A with two sessions and user B with one. It does the event and then
//! requires the close code of A's socket (the test waits on the close event), no frame on that socket after it, the
//! refusal of A's old access token on HTTP (`session_ended`) and in a new `hello`, and that B's socket stays open and
//! gets the next commit. No test waits on real time: the server's clock is a `TestClock`.
use std::time::Duration;

use ferrobase_auth::{
    Actor, Caller,
    ops::{self, DeleteRequest},
    sessions::Which,
    test_support::{Reply, SettingsPatch, Signed, TestAuth, TestUser},
};
use ferrobase_data::{Clock as _, CollectionName, Op, Row, UserId, Value as DataValue, WriteError};
use ferrobase_sync::{auth::SessionKind, protocol::PROTOCOL_VERSION, test_support::Client};
use serde_json::json;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {reply:?}")).to_string()
}

/// One session of a test user with its open socket, subscribed to `users`.
struct Held {
    signed: Signed,
    client: Client,
}

/// Opens a socket with the access token of `signed`, subscribes it to `users`, and waits for the snapshot.
async fn hold(auth: &TestAuth, signed: Signed) -> Held {
    let (mut client, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    let snapshot = client.next().await;
    assert_eq!((snapshot["t"].as_str(), snapshot["sub"].as_str()), (Some("snapshot"), Some("s1")), "{snapshot}");
    Held { signed, client }
}

/// User A with two sessions and user B with one, each with an open, subscribed socket.
struct Scene {
    auth: TestAuth,
    a: TestUser,
    a1: Held,
    a2: Held,
    b_user: TestUser,
    b: Held,
}

impl Scene {
    async fn start(patch: SettingsPatch) -> Scene {
        let auth = TestAuth::start(patch).await;
        let a = auth.make_user("member").await;
        let b_user = auth.make_user("member").await;
        let (a1, a2, b) = (auth.sign_in(&a).await, auth.sign_in(&a).await, auth.sign_in(&b_user).await);
        let a1 = hold(&auth, a1).await;
        let a2 = hold(&auth, a2).await;
        let b = hold(&auth, b).await;
        Scene { auth, a, a1, a2, b_user, b }
    }

    /// A write that makes a commit: a new `name` of B. Returns its number.
    async fn marker(&self) -> u64 {
        let users = CollectionName::parse("users").expect("users");
        let set: Row = [("name".to_string(), DataValue::Text(format!("marker {}", self.auth.clock().now_ms())))].into_iter().collect();
        let op = Op::Update { collection: users, id: self.b_user.id.clone().into(), set };
        let database = self.auth.database().clone();
        let (seq, ()) = ferrobase_spawn::spawn_blocking(move || database.system_write(vec![op], |_| Ok::<(), WriteError>(())))
            .await
            .expect("the write ends")
            .expect("the marker");
        seq
    }
}

/// Reads the socket until the `commit` frame of `seq` or later: the socket is open and gets the commit.
async fn gets_commit(client: &mut Client, seq: u64) {
    loop {
        let message = client.next().await;
        if message["t"] == "commit" && message["seq"].as_u64().is_some_and(|got| got >= seq) {
            return;
        }
    }
}

/// The close of `held`'s socket with `close`, then a marker write that B's socket gets and `held`'s does not. With
/// `tokens_live`, the old access token is also `session_ended` on HTTP and in a new `hello`.
///
/// The revoke has returned, and the user changes that it made are handled (review 15, item 3): a `ping` then must find
/// a closed socket. A `pong` is an open socket, and the assertion fails at once (no wait on a close that never comes).
async fn assert_revoked(scene: &mut Scene, which: fn(&mut Scene) -> &mut Held, close: u16, tokens_live: bool) {
    scene.auth.user_changes_settled().await;
    let held = which(scene);
    assert_eq!(held.client.close_before_pong().await, Some(close), "the close code");
    let seq = scene.marker().await;
    gets_commit(&mut scene.b.client, seq).await;
    let held = which(scene);
    assert_eq!(held.client.read_until_closed().await, 0, "no frame after the close");
    if !tokens_live {
        return;
    }
    let token = held.signed.access_token.clone();
    let me = scene.auth.http().with_bearer(&token).get("/api/auth/me").await;
    assert_eq!((me.status, code(&me).as_str()), (401, "session_ended"), "{me:?}");
    let (mut client, answer) = scene.auth.socket(&token).await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("session_ended")), "{answer}");
    assert_eq!(client.close_code().await, Some(4003));
}

/// A socket that is still open: it gets the next commit.
async fn assert_open(scene: &mut Scene, which: fn(&mut Scene) -> &mut Held) {
    let seq = scene.marker().await;
    gets_commit(&mut which(scene).client, seq).await;
}

fn a1(scene: &mut Scene) -> &mut Held {
    &mut scene.a1
}

fn a2(scene: &mut Scene) -> &mut Held {
    &mut scene.a2
}

fn b(scene: &mut Scene) -> &mut Held {
    &mut scene.b
}

/// Spec 29a, sign-out (R4): the session's socket closes with 4003; the other session of A stays.
#[tokio::test]
async fn revoke_sign_out() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let out = scene.auth.http().with_bearer(&scene.a1.signed.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_open(&mut scene, a2).await;
}

/// Spec 29a, sign-out everywhere (R5): each socket of A closes with 4003.
#[tokio::test]
async fn revoke_sign_out_all() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let out = scene.auth.http().with_bearer(&scene.a1.signed.access_token).post("/api/auth/sign-out-all", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_revoked(&mut scene, a2, 4003, true).await;
}

/// Spec 29a, a manager's sign-out of a user (R47): each socket of A closes with 4003, and the event `sign_out.all` has
/// the manager as the actor. B's socket stays open.
#[tokio::test]
async fn revoke_manager_sign_out() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let root = scene.auth.make_superuser().await;
    let token = scene.auth.sign_in(&root).await.access_token;
    let path = format!("/api/auth/admin/users/{}/sign-out", scene.a.id);
    let out = scene.auth.http().with_bearer(&token).post(&path, &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_revoked(&mut scene, a2, 4003, true).await;
    assert_open(&mut scene, b).await;
    let event = scene.auth.events().into_iter().rev().find(|event| event.event == "sign_out.all").expect("the event");
    assert_eq!((event.user.as_deref(), event.actor.as_deref()), (Some(scene.a.id.as_str()), Some(root.id.as_str())), "{event:?}");
}

/// Spec 29a, a password change (R12): the other session's socket closes with 4003; the changing session stays open.
#[tokio::test]
async fn revoke_password_change() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let body = json!({"password": "a new long password of user a"});
    let out = scene.auth.http().with_bearer(&scene.a1.signed.access_token).post("/api/auth/password/change", &body).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_revoked(&mut scene, a2, 4003, true).await;
    assert_open(&mut scene, a1).await;
    assert_open(&mut scene, b).await;
}

/// Spec 29a, the user ends a session (R10): that session's socket closes with 4003; the acting session stays.
#[tokio::test]
async fn revoke_session_ended_by_user() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let path = format!("/api/auth/sessions/{}", scene.a2.signed.session);
    let out =
        scene.auth.http().with_bearer(&scene.a1.signed.access_token).send("DELETE", &path, Some("application/json"), Vec::new()).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_revoked(&mut scene, a2, 4003, true).await;
    assert_open(&mut scene, a1).await;
}

/// Spec 29a, refresh-token reuse: the session of the reused token closes with 4003.
#[tokio::test]
async fn revoke_refresh_reuse() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let first = scene.a1.signed.refresh_token.clone();
    let rotated = scene.auth.http().post("/api/auth/refresh", &json!({"refreshToken": first})).await;
    assert_eq!(rotated.status, 200, "{rotated:?}");
    let second = rotated.json()["refreshToken"].clone();
    assert_eq!(scene.auth.http().post("/api/auth/refresh", &json!({"refreshToken": second})).await.status, 200);
    scene.auth.clock().advance(Duration::from_secs(61));
    let reuse = scene.auth.http().post("/api/auth/refresh", &json!({"refreshToken": first})).await;
    assert_eq!(code(&reuse), "invalid_refresh");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_open(&mut scene, a2).await;
}

/// Spec 29a, a delete of the user (the control socket): each socket of A closes with 4003; the sessions stay as ended
/// rows, and the `users` row stays in the state "deleted" (spec 6a).
#[tokio::test]
async fn revoke_delete() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let deleted = scene.auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": scene.a.id}})).await;
    assert_eq!(deleted["ok"], true, "{deleted}");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_revoked(&mut scene, a2, 4003, true).await;
    assert_eq!(ended_rows(&scene.auth, &scene.a.id), 2, "the session rows stay, ended");
    let id = scene.a.id.clone();
    let state: (bool, bool) = scene
        .auth
        .database()
        .auth_read(move |conn| {
            conn.query_row("SELECT deleted, disabled FROM users WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?)))
        })
        .expect("the row stays");
    assert_eq!(state, (true, true));
}

/// The sign-in session `signed` of `user` as the caller of a route of server code.
fn caller(user: &TestUser, signed: &Signed) -> Caller {
    Caller { user: UserId::from(user.id.clone()), session: signed.session.clone(), kind: SessionKind::User, scopes: None }
}

/// Spec 29a, a self-delete (R57): A deletes the own account from session a1, which has a fresh proof. Each socket of A
/// closes with 4003, also that of the calling session, and B's socket stays open.
#[tokio::test]
async fn revoke_self_delete() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let out = scene
        .auth
        .http()
        .with_bearer(&scene.a1.signed.access_token)
        .send("DELETE", "/api/auth/me", Some("application/json"), Vec::new())
        .await;
    assert_eq!(out.status, 200, "{out:?}");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_revoked(&mut scene, a2, 4003, true).await;
    assert_open(&mut scene, b).await;
}

/// Spec 29a, a delete of server code (`auth.admin.remove`): a superuser deletes A as the user of a route. Each socket
/// of A closes with 4003, and B's socket stays open.
#[tokio::test]
async fn revoke_server_delete() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let root = scene.auth.make_superuser().await;
    let signed = scene.auth.sign_in(&root).await;
    let (service, id, caller) = (scene.auth.auth().clone(), scene.a.id.clone(), caller(&root, &signed));
    ferrobase_spawn::spawn_blocking(move || ops::user_delete_as_server(&service, Some(&caller), "fbtest", &id, &DeleteRequest::default()))
        .await
        .expect("the delete ends")
        .expect("a superuser can delete a member");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_revoked(&mut scene, a2, 4003, true).await;
    assert_open(&mut scene, b).await;
}

/// Spec 29a, a self-delete of server code (`auth.removeSelf`): A deletes the own account as the user of a route, from
/// session a2. Each socket of A closes with 4003, and B's socket stays open.
#[tokio::test]
async fn revoke_server_self_delete() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let (service, caller) = (scene.auth.auth().clone(), caller(&scene.a, &scene.a2.signed));
    ferrobase_spawn::spawn_blocking(move || ops::account_delete_as_server(&service, Some(&caller), "fbtest", &DeleteRequest::default()))
        .await
        .expect("the delete ends")
        .expect("a fresh proof");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_revoked(&mut scene, a2, 4003, true).await;
    assert_open(&mut scene, b).await;
}

/// Spec 29a, the idle limit: the trim after 30 idle days ends A's sessions and closes their sockets with 4003. B
/// refreshed on day 29, so its session and socket stay. After 30 days each access token of A is past its `exp`, so the
/// HTTP and `hello` checks say `token_expired`; the refresh token of A is refused, which shows that the session ended.
#[tokio::test]
async fn revoke_limits() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    scene.auth.clock().advance(29 * DAY);
    let kept = scene.auth.http().post("/api/auth/refresh", &json!({"refreshToken": scene.b.signed.refresh_token})).await;
    assert_eq!(kept.status, 200, "{kept:?}");
    scene.auth.clock().advance(DAY);
    scene.auth.auth().trim().expect("the trim");
    assert_revoked(&mut scene, a1, 4003, false).await;
    assert_revoked(&mut scene, a2, 4003, false).await;
    let refused = scene.auth.http().post("/api/auth/refresh", &json!({"refreshToken": scene.a1.signed.refresh_token})).await;
    assert_eq!(code(&refused), "invalid_refresh");
}

/// Spec 29a, a role change (the control socket): each socket of A closes with 4004 and the sessions stay. A new `hello`
/// with the same token gets the new role, and `resumed` is false (the fingerprint has the role).
#[tokio::test]
async fn control_role_change_reconnects() {
    let mut scene = Scene::start(SettingsPatch::default().set("auth.roles", "admin,member")).await;
    let changed = scene.auth.control(&json!({"v": 1, "op": "user.set_role", "args": {"user": scene.a.id, "role": "admin"}})).await;
    assert_eq!(changed["ok"], true, "{changed}");
    assert_revoked(&mut scene, a1, 4004, false).await;
    assert_revoked(&mut scene, a2, 4004, false).await;
    let me = scene.auth.http().with_bearer(&scene.a1.signed.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "the session is live: {me:?}");
    let (_client, ready) = Client::connect_with_token(scene.auth.port(), &scene.a1.signed.access_token).await;
    assert_eq!(ready["user"]["role"], "admin", "{ready}");
    assert_eq!(ready["resumed"], false, "{ready}");
    assert_open(&mut scene, b).await;
}

/// Spec 26.2, `user.end_sessions` (the socket part): each socket of A closes with 4003.
#[tokio::test]
async fn control_end_sessions() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let ended = scene.auth.control(&json!({"v": 1, "op": "user.end_sessions", "args": {"user": scene.a.id}})).await;
    assert_eq!(ended["result"]["sessionsEnded"], 2, "{ended}");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_revoked(&mut scene, a2, 4003, true).await;
}

/// The live sessions of `user`.
fn live_rows(auth: &TestAuth, user: &str) -> i64 {
    let user = user.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row("SELECT count(*) FROM _sessions WHERE user = ?1 AND ended_at IS NULL", [user], |row| row.get(0))
        })
        .expect("the sessions")
}

/// Review 15, item 1 (probe p1): a disable that commits while no server runs (as a stop between a commit and the
/// worker leaves it) stays in `_auth_changes`, and the next start applies it before it serves: the session is ended,
/// and its access token is refused. The positive control: another user's session is live.
#[tokio::test]
async fn a_change_left_by_a_stop_is_applied_at_the_start() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let other = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let kept = auth.sign_in(&other).await;
    let stopped = auth.stop().await;
    {
        let (db, _clock) = stopped.open_database();
        let id = user.id.clone();
        db.system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET disabled = 1 WHERE id = ?1", [&id])?;
            Ok::<(), WriteError>(())
        })
        .expect("a disable with no server");
    }
    let auth = stopped.start().await.expect("a start");
    assert_eq!(live_rows(&auth, &user.id), 0, "the session ended at the start");
    let me = auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 401, "{me:?}");
    assert_eq!(auth.http().with_bearer(&kept.access_token).get("/api/auth/me").await.status, 200);
}

/// Review 15, item 1: a worker write that fails leaves the change row, and the next commit gives it again: the session
/// then ends. Until then the user is disabled with a live session, and `/me` refuses the disabled user.
#[tokio::test]
async fn a_failed_change_is_tried_again_at_the_next_commit() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    scene.auth.auth().fail_next_user_change();
    system_sql(&scene.auth, "UPDATE users SET disabled = 1 WHERE id = ?1", &scene.a.id).await;
    scene.auth.user_changes_settled().await;
    assert_eq!(live_rows(&scene.auth, &scene.a.id), 2, "the failed write ended nothing");
    let me = scene.auth.http().with_bearer(&scene.a2.signed.access_token).get("/api/auth/me").await;
    assert_eq!((me.status, code(&me).as_str()), (403, "user_disabled"), "{me:?}");
    // The next commit gives the change again.
    scene.marker().await;
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_eq!(live_rows(&scene.auth, &scene.a.id), 0, "the retry ended the sessions");
}

/// Review 16, item 6: a failed disable that is applied after a re-enable is checked against the users row. The user is
/// enabled now, so it ends only the sessions that existed at the disable; a session made after the re-enable stays.
#[tokio::test]
async fn a_stale_disable_after_a_re_enable_ends_only_the_older_sessions() {
    let scene = Scene::start(SettingsPatch::default()).await;
    scene.auth.auth().fail_next_user_change();
    system_sql(&scene.auth, "UPDATE users SET disabled = 1 WHERE id = ?1", &scene.a.id).await;
    scene.auth.user_changes_settled().await;
    // The retry at the commit of the re-enable fails too, so the change is still open after it.
    scene.auth.auth().fail_next_user_change();
    system_sql(&scene.auth, "UPDATE users SET disabled = 0 WHERE id = ?1", &scene.a.id).await;
    scene.auth.user_changes_settled().await;
    assert_eq!(live_rows(&scene.auth, &scene.a.id), 2, "the failed writes ended nothing");
    let fresh = scene.auth.sign_in(&scene.a).await;
    scene.auth.user_changes_settled().await;
    scene.marker().await;
    scene.auth.user_changes_settled().await;
    assert_eq!(live_rows(&scene.auth, &scene.a.id), 1, "only the session made after the re-enable is live");
    let me = scene.auth.http().with_bearer(&fresh.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "{me:?}");
    let old = scene.auth.http().with_bearer(&scene.a2.signed.access_token).get("/api/auth/me").await;
    assert_eq!((old.status, code(&old).as_str()), (401, "session_ended"), "{old:?}");
}

/// The ruling after Task 17: the bound of a stale disable is a session sequence that never goes back, not a row
/// number. SQLite gives a deleted top row number again (here B's session, as the trim deletes it), so a bound by row
/// number would end the session that A makes after the re-enable.
#[tokio::test]
async fn a_stale_disable_never_ends_a_session_that_takes_a_freed_row_number() {
    let scene = Scene::start(SettingsPatch::default()).await;
    scene.auth.auth().fail_next_user_change();
    system_sql(&scene.auth, "UPDATE users SET disabled = 1 WHERE id = ?1", &scene.a.id).await;
    scene.auth.user_changes_settled().await;
    // B's session has the top row number at the disable. Its delete frees that number for the next session. The retry
    // at its commit fails too.
    scene.auth.auth().fail_next_user_change();
    system_sql(&scene.auth, "DELETE FROM _sessions WHERE user = ?1", &scene.b_user.id).await;
    scene.auth.user_changes_settled().await;
    scene.auth.auth().fail_next_user_change();
    system_sql(&scene.auth, "UPDATE users SET disabled = 0 WHERE id = ?1", &scene.a.id).await;
    scene.auth.user_changes_settled().await;
    assert_eq!(live_rows(&scene.auth, &scene.a.id), 2, "the failed writes ended nothing");
    let fresh = scene.auth.sign_in(&scene.a).await;
    scene.auth.user_changes_settled().await;
    scene.marker().await;
    scene.auth.user_changes_settled().await;
    assert_eq!(live_rows(&scene.auth, &scene.a.id), 1, "only the session made after the re-enable is live");
    let me = scene.auth.http().with_bearer(&fresh.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "{me:?}");
    let old = scene.auth.http().with_bearer(&scene.a1.signed.access_token).get("/api/auth/me").await;
    assert_eq!((old.status, code(&old).as_str()), (401, "session_ended"), "{old:?}");
}

/// Review 15, item 2: a disable by another path closes the user's sockets before the worker's write that ends the
/// sessions: while that write is held, the socket is closed already.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sockets_close_before_the_end_is_written() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let (reached, release) = scene.auth.auth().hold_user_change_end();
    system_sql(&scene.auth, "UPDATE users SET disabled = 1 WHERE id = ?1", &scene.a.id).await;
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the worker reached its write");
    assert_eq!(scene.a1.client.close_before_pong().await, Some(4003), "closed while the write is held");
    release.send(()).expect("the release");
    scene.auth.user_changes_settled().await;
    assert_eq!(live_rows(&scene.auth, &scene.a.id), 0);
}

/// Review 15, item 5: a user session's socket closes at the session's absolute limit, on the server's clock, not at
/// the next trim.
#[tokio::test]
async fn a_user_socket_closes_at_the_absolute_limit() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let now = scene.auth.clock().now_ms();
    let (id, at) = (scene.a2.signed.session.clone(), now + 60_000);
    scene
        .auth
        .database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE _sessions SET expires_at = ?1 WHERE id = ?2", rusqlite::params![at, id])?;
            Ok::<(), WriteError>(())
        })
        .expect("a near limit");
    let (mut client, ready) = scene.auth.socket(&scene.a2.signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    // The wait of the test clock starts when `hello` makes it, before `ready` goes out: no wait for it is needed, and
    // with no wait (no expiry) the assertion below fails at once.
    scene.auth.clock().set(at);
    assert_eq!(client.close_before_pong().await, Some(4003));
    assert_open(&mut scene, a1).await;
}

/// Plan Task 13 and 15: an identity with `expires_at` (an impersonation session) closes its socket at that time, with
/// 4003, through the server's clock.
#[tokio::test]
async fn revoke_at_expiry() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let actor = scene.auth.make_superuser().await;
    let acting = scene.auth.impersonation_session(&scene.a, &actor).await;
    let expires_at: i64 = scene
        .auth
        .database()
        .auth_read({
            let id = acting.session.clone();
            move |conn| conn.query_row("SELECT expires_at FROM _sessions WHERE id = ?1", [id], |row| row.get(0))
        })
        .expect("the session");
    let before = scene.auth.clock().waits();
    let (mut client, ready) = scene.auth.socket(&acting.access_token).await;
    assert_eq!(ready["auth"]["kind"], "impersonation", "{ready}");
    scene.auth.clock().sleeping(before + 1).await;
    scene.auth.clock().set(expires_at - 1);
    // The positive control: one millisecond before the expiry the socket is open.
    let seq = scene.marker().await;
    gets_commit(&mut scene.b.client, seq).await;
    gets_commit(&mut client, seq).await;
    client.expect_nothing_before_pong().await;
    scene.auth.clock().set(expires_at);
    assert_eq!(client.close_before_pong().await, Some(4003));
    assert_open(&mut scene, a1).await;
}

/// Spec 28 `users_commit_closes_sockets` (ruling R-c): a system write with no call of an auth function. `role` closes
/// A's sockets with 4004 and keeps the sessions; `disabled` ends the sessions (the rows too) and closes with 4003.
#[tokio::test]
async fn users_commit_closes_sockets() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    system_sql(&scene.auth, "UPDATE users SET role = 'admin' WHERE id = ?1", &scene.a.id).await;
    assert_revoked(&mut scene, a1, 4004, false).await;
    assert_revoked(&mut scene, a2, 4004, false).await;
    let me = scene.auth.http().with_bearer(&scene.a1.signed.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "the session is live: {me:?}");
    let signed = scene.a1.signed.clone();
    scene.a1 = hold(&scene.auth, signed).await;
    system_sql(&scene.auth, "UPDATE users SET disabled = 1 WHERE id = ?1", &scene.a.id).await;
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_eq!(ended_rows(&scene.auth, &scene.a.id), 2, "the session rows ended too");
}

/// A system write of `sql` with the user id `id`: no auth function runs.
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

/// The ended sessions of `user` in `_sessions`.
fn ended_rows(auth: &TestAuth, user: &str) -> i64 {
    let user = user.to_string();
    auth.database()
        .auth_read(move |conn| {
            conn.query_row("SELECT count(*) FROM _sessions WHERE user = ?1 AND ended_at IS NOT NULL", [user], |row| row.get(0))
        })
        .expect("the sessions")
}

/// Rulings R-c and R-f: raw SQL of server code (`with_writer`, which makes no commit) reaches auth through the triggers.
/// A change of `role` closes the user's sockets with 4004 and keeps the sessions. A raw delete is refused (spec 6a); a
/// delete by SQL in the auth scope ends the sessions (the rows and the ended-session set), and the old access token is
/// `session_ended`.
#[tokio::test]
async fn raw_sql_reaches_auth() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let id = scene.a.id.clone();
    scene
        .auth
        .database()
        .with_writer(move |conn| conn.execute("UPDATE users SET role = 'guest' WHERE id = ?1", [id]))
        .expect("the writer")
        .expect("a raw update");
    assert_revoked(&mut scene, a1, 4004, false).await;
    assert_revoked(&mut scene, a2, 4004, false).await;
    assert_eq!(ended_rows(&scene.auth, &scene.a.id), 0, "a role change keeps the sessions");
    let me = scene.auth.http().with_bearer(&scene.a1.signed.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "the session is live: {me:?}");
    let (a1_signed, a2_signed) = (scene.a1.signed.clone(), scene.a2.signed.clone());
    scene.a1 = hold(&scene.auth, a1_signed).await;
    scene.a2 = hold(&scene.auth, a2_signed).await;
    // Raw SQL cannot delete a user (spec 6a, Q3): the refusal changes nothing, and the session stays live.
    let id = scene.a.id.clone();
    let refused = scene
        .auth
        .database()
        .with_writer(move |conn| conn.execute("DELETE FROM users WHERE id = ?1", [id]).map_err(|error| error.to_string()))
        .expect("the writer")
        .expect_err("a raw delete");
    assert!(refused.contains("user_delete_refused"), "{refused}");
    assert_eq!(ended_rows(&scene.auth, &scene.a.id), 0, "a refused delete keeps the sessions");
    let me = scene.auth.http().with_bearer(&scene.a1.signed.access_token).get("/api/auth/me").await;
    assert_eq!(me.status, 200, "the session is live: {me:?}");
    // SQL in the auth scope with no op deletes the user, and reaches auth through the trigger.
    let id = scene.a.id.clone();
    scene
        .auth
        .database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("DELETE FROM users WHERE id = ?1", [id])?;
            Ok::<(), WriteError>(())
        })
        .expect("a delete in the scope");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_revoked(&mut scene, a2, 4003, true).await;
    assert_eq!(ended_rows(&scene.auth, &scene.a.id), 2, "the session rows ended");
    assert!(scene.auth.auth().is_ended(&scene.a1.signed.session) && scene.auth.auth().is_ended(&scene.a2.signed.session));
}

/// Spec 28 `hello_races_revoke`: 1 000 runs of a `hello` and the end of its session at the same time. After both
/// return, the hub holds no connection of the ended session; a `ready` that came first is followed by the close 4003.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hello_races_revoke() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let actor = Actor::Cli { uid: 0 };
    let (mut readies, mut refusals, mut closes) = (0, 0, 0);
    for _ in 0..1000 {
        let service = auth.auth().clone();
        let (id, actor_now) = (user.id.clone(), actor.clone());
        let answer = ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::session_token(&service, &actor_now, &id, false))
            .await
            .expect("the task ends")
            .expect("a session");
        let session = answer.session.id.clone();
        let service = auth.auth().clone();
        let ending = session.clone();
        let actor_now = actor.clone();
        // The socket is open before the race: only the `hello` and the end race.
        let mut client = Client::connect_raw(auth.port()).await;
        let hello = json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": answer.access_token});
        let end = ferrobase_spawn::spawn_blocking(move || service.end_sessions(Which::One(&ending), "sign_out", &actor_now, None));
        let (first, ended) = tokio::join!(
            async {
                client.send(hello).await;
                client.next_or_close().await
            },
            end
        );
        assert_eq!(ended.expect("the task ends").expect("the end"), 1);
        assert_eq!(auth.hub().session_connections(&session), 0, "a connection of the ended session: {first:?}");
        match first {
            // The `hello` turn passed its close check before the end: `ready` goes out, then the close (an end after the
            // join but before the check drops `ready`: `a_revoke_after_the_join_before_the_turn_check_sends_no_ready`).
            Ok(ready) if ready["t"] == "ready" => {
                readies += 1;
                assert_eq!(client.close_before_pong().await, Some(4003));
            }
            Ok(refused) => {
                refusals += 1;
                assert_eq!(refused["code"], "session_ended", "{refused}");
                assert_eq!(client.close_code().await, Some(4003));
            }
            // The hub's close won the send of `ready`.
            Err(code) => {
                closes += 1;
                assert_eq!(code, Some(4003));
            }
        }
    }
    assert_eq!(readies + refusals + closes, 1000);
    println!("hello_races_revoke: {readies} ready then closed, {closes} closed, {refusals} refused");
}

/// Spec 6a and 28, [`hello_races_revoke`] with a user delete: runs of a `hello` and the delete of its user at the same
/// time. After both return, the hub holds no connection of the session; a `ready` that came first is followed by the
/// close 4003, and a refused `hello` closes with 4003. Each run has its own user: a delete is final.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hello_races_a_user_delete() {
    const RUNS: usize = 300;
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let actor = Actor::Cli { uid: 0 };
    let (mut readies, mut refusals, mut closes) = (0, 0, 0);
    for _ in 0..RUNS {
        let user = auth
            .make_user_with(ferrobase_auth::test_support::NewTestUser {
                password: None,
                ..ferrobase_auth::test_support::NewTestUser::default()
            })
            .await;
        let service = auth.auth().clone();
        let (id, actor_now) = (user.id.clone(), actor.clone());
        let answer = ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::session_token(&service, &actor_now, &id, false))
            .await
            .expect("the task ends")
            .expect("a session");
        let session = answer.session.id.clone();
        let (service, id, actor_now) = (auth.auth().clone(), user.id.clone(), actor.clone());
        // The socket is open before the race: only the `hello` and the delete race.
        let mut client = Client::connect_raw(auth.port()).await;
        let hello = json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": answer.access_token});
        let delete = ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_delete(&service, &actor_now, &id));
        let (first, deleted) = tokio::join!(
            async {
                client.send(hello).await;
                client.next_or_close().await
            },
            delete
        );
        deleted.expect("the task ends").expect("the delete");
        assert_eq!(auth.hub().session_connections(&session), 0, "a connection of the deleted user's session: {first:?}");
        match first {
            Ok(ready) if ready["t"] == "ready" => {
                readies += 1;
                assert_eq!(client.close_before_pong().await, Some(4003));
            }
            Ok(refused) => {
                refusals += 1;
                assert!(["session_ended", "user_disabled"].contains(&refused["code"].as_str().unwrap_or_default()), "{refused}");
                assert_eq!(client.close_code().await, Some(4003));
            }
            Err(code) => {
                closes += 1;
                assert_eq!(code, Some(4003));
            }
        }
    }
    assert_eq!(readies + refusals + closes, RUNS);
    println!("hello_races_a_user_delete: {readies} ready then closed, {closes} closed, {refusals} refused");
}

/// The gap that [`hello_races_revoke`] rarely hits, made sure with a gate: the `hello` read the live session, then an
/// end comes before the `hello` joins the index. The `hello` reads the session again and is refused; the hub holds no
/// connection of the session.
#[tokio::test]
async fn a_revoke_between_the_read_and_the_join_refuses_the_hello() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let gate = auth.hub().hold_hello_joins().await;
    let mut client = Client::connect_raw(auth.port()).await;
    client.send(json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": signed.access_token})).await;
    auth.hub().until("a hello at the join", |hub| hub.hellos_at_join() == 1).await;
    let service = auth.auth().clone();
    let session = signed.session.clone();
    let ended = ferrobase_spawn::spawn_blocking(move || service.end_sessions(Which::One(&session), "sign_out", &Actor::System, None))
        .await
        .expect("the task ends")
        .expect("the end");
    assert_eq!(ended, 1);
    drop(gate);
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("session_ended")), "{answer}");
    assert_eq!(client.close_code().await, Some(4003));
    assert_eq!(auth.hub().session_connections(&signed.session), 0);
}

/// The other side of the join: the `hello` joined the index, then an end comes before the turn checks for a hub close.
/// The turn installs the hub-close receiver before that check, so it sees the end: no `ready`, only the close.
#[tokio::test]
async fn a_revoke_after_the_join_before_the_turn_check_sends_no_ready() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let join = auth.hub().hold_hello_joins().await;
    let mut client = Client::connect_raw(auth.port()).await;
    client.send(json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": signed.access_token})).await;
    auth.hub().until("a hello at the join", |hub| hub.hellos_at_join() == 1).await;
    let turn = auth.hub().hold_turn_sends().await;
    drop(join);
    auth.hub().until("the hello turn at the gate", |hub| hub.turns_at_send() == 1).await;
    assert_eq!(auth.hub().session_connections(&signed.session), 1);
    let service = auth.auth().clone();
    let session = signed.session.clone();
    let ended = ferrobase_spawn::spawn_blocking(move || service.end_sessions(Which::One(&session), "sign_out", &Actor::System, None))
        .await
        .expect("the task ends")
        .expect("the end");
    assert_eq!(ended, 1);
    drop(turn);
    let first = client.next_or_close().await;
    assert_eq!(first, Err(Some(4003)), "{first:?}");
    assert_eq!(auth.hub().session_connections(&signed.session), 0);
}

/// Spec 6a, [`hello_races_a_user_delete`] made sure with a gate: the `hello` read the live session, then the delete of
/// its user commits before the `hello` joins the index. The `hello` is refused and closes with 4003; the hub holds no
/// connection of the session. The user's open socket of before closes with 4003 too.
#[tokio::test]
async fn a_delete_between_the_read_and_the_join_refuses_the_hello() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let mut open = Client::connect_with_token(auth.port(), &signed.access_token).await.0;
    let gate = auth.hub().hold_hello_joins().await;
    let mut client = Client::connect_raw(auth.port()).await;
    client.send(json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": signed.access_token})).await;
    auth.hub().until("a hello at the join", |hub| hub.hellos_at_join() == 1).await;
    let (service, id) = (auth.auth().clone(), user.id.clone());
    ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_delete(&service, &Actor::Cli { uid: 0 }, &id))
        .await
        .expect("the task ends")
        .expect("the delete");
    auth.user_changes_settled().await;
    assert_eq!(open.close_before_pong().await, Some(4003), "the open socket");
    drop(gate);
    // The delete settled before the gate opened, so the `hello` reads the ended session again: one outcome only.
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("session_ended")), "{answer}");
    assert_eq!(client.close_code().await, Some(4003));
    assert_eq!(auth.hub().session_connections(&signed.session), 0);
}

/// As [`a_revoke_between_the_read_and_the_join_refuses_the_hello`], with a role change in the gap: the `hello` reads
/// the session again, and `ready` has the new role.
#[tokio::test]
async fn a_role_change_between_the_read_and_the_join_gives_the_new_role() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.roles", "admin,member")).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    // An open socket of the user: its 4004 shows that the role change reached the hub (on the worker of the changes).
    let mut other = Client::connect_with_token(auth.port(), &signed.access_token).await.0;
    let gate = auth.hub().hold_hello_joins().await;
    let mut client = Client::connect_raw(auth.port()).await;
    client.send(json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": signed.access_token})).await;
    auth.hub().until("a hello at the join", |hub| hub.hellos_at_join() == 1).await;
    let changed = auth.control(&json!({"v": 1, "op": "user.set_role", "args": {"user": user.id, "role": "admin"}})).await;
    assert_eq!(changed["ok"], true, "{changed}");
    auth.user_changes_settled().await;
    assert_eq!(other.close_before_pong().await, Some(4004));
    drop(gate);
    let ready = client.next().await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(ready["user"]["role"], "admin", "{ready}");
}

/// The gap that [`hello_races_revoke`] rarely hits after its `ready` (CI run 50972754949), made sure with a gate: the
/// task polled the close of the hub before the end, then read a client frame that came after the end. The task does
/// not handle that frame: it closes with 4003, and the `ping` gets no `pong`.
#[tokio::test]
async fn a_revoke_between_a_frame_read_and_its_handling_closes_first() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (mut client, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let gate = auth.hub().hold_frame_handles().await;
    client.send(json!({"t": "ping"})).await;
    auth.hub().until("a frame at the gate", |hub| hub.frames_at_handle() == 1).await;
    let service = auth.auth().clone();
    let session = signed.session.clone();
    let ended = ferrobase_spawn::spawn_blocking(move || service.end_sessions(Which::One(&session), "sign_out", &Actor::System, None))
        .await
        .expect("the task ends")
        .expect("the end");
    assert_eq!(ended, 1);
    drop(gate);
    assert_eq!(client.close_before_pong().await, Some(4003));
    assert_eq!(auth.hub().session_connections(&signed.session), 0);
}

/// The positive control of [`hello_races_revoke`]: a `hello` with no end counts one connection of its session.
#[tokio::test]
async fn a_live_session_has_its_connection_in_the_index() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (_client, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(auth.hub().session_connections(&signed.session), 1);
}

/// The frames that come before the close of `client`, and the close code.
async fn frames_until_close(client: &mut Client) -> (Vec<serde_json::Value>, Option<u16>) {
    let mut frames = Vec::new();
    loop {
        match client.next_or_close().await {
            Ok(frame) => frames.push(frame),
            Err(code) => return (frames, code),
        }
    }
}

/// Ends the one session `session` as a sign-out, and requires that it ended.
async fn end_one(auth: &TestAuth, session: &str) {
    let service = auth.auth().clone();
    let session = session.to_string();
    let ended = ferrobase_spawn::spawn_blocking(move || service.end_sessions(Which::One(&session), "sign_out", &Actor::System, None))
        .await
        .expect("the task ends")
        .expect("the end");
    assert_eq!(ended, 1);
}

/// The rows of `demo/notes` with the id of `note` (0 or 1), read by the server.
fn notes_of(auth: &TestAuth, note: &str) -> i64 {
    let id = ferrobase_data::test_id(note);
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM demo_notes WHERE id = ?1", [id], |row| row.get(0)))
        .expect("the notes")
}

/// The `write` frame `write` of a new row `note` of `demo/notes`, which each signed-in user may insert.
fn note_write(write: &str, note: &str) -> serde_json::Value {
    let op = json!({"op": "insert", "collection": "demo/notes", "row": {"id": ferrobase_data::test_id(note), "title": note}});
    json!({"t": "write", "id": write, "key": format!("{write:0>16}"), "ops": [op]})
}

/// A ready socket of a new member's session, whose write of a note commits (the positive control of the writes after
/// an end): the auth server, the session and the socket.
async fn ready_socket() -> (TestAuth, Signed, Client) {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let signed = auth.sign_in(&user).await;
    let (mut client, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    client.send(note_write("w0", "before")).await;
    // The `writeResult` and the `commit` frame of the write, in either order.
    let (mut written, mut committed) = (None, false);
    while written.is_none() || !committed {
        let frame = client.next().await;
        match frame["t"].as_str() {
            Some("writeResult") => written = Some(frame),
            Some("commit") => committed = true,
            _ => panic!("a frame of the write: {frame}"),
        }
    }
    let written = written.unwrap_or_default();
    assert_eq!(written["ok"], true, "{written}");
    assert_eq!(notes_of(&auth, "before"), 1);
    (auth, signed, client)
}

/// The gap that [`hello_races_revoke`] hit under load, made sure with a gate: the server read `frame` from the socket of
/// `signed` before the end of the session returned, and handles it after. Holds the frame at the gate between its read
/// and its handling, ends the session, and lets the frame go on. Returns the frames before the close, and the close
/// code.
async fn frame_across_the_end(
    auth: &TestAuth,
    signed: &Signed,
    client: &mut Client,
    frame: serde_json::Value,
) -> (Vec<serde_json::Value>, Option<u16>) {
    let gate = auth.hub().hold_frame_handles().await;
    client.send(frame).await;
    auth.hub().until("a frame at the gate", |hub| hub.frames_at_handle() == 1).await;
    end_one(auth, &signed.session).await;
    drop(gate);
    auth.hub().until("the frame left the gate", |hub| hub.frames_at_handle() == 0).await;
    frames_until_close(client).await
}

/// A `write` that the server read before `end_sessions` returned is refused: no `writeResult`, the close 4003, and no
/// row.
#[tokio::test]
async fn a_write_read_before_revoke_returns_is_refused() {
    let (auth, signed, mut client) = ready_socket().await;
    let after_end = frame_across_the_end(&auth, &signed, &mut client, note_write("w1", "after")).await;
    assert_eq!(after_end, (Vec::new(), Some(4003)), "the frames before the close, and its code");
    assert_eq!(notes_of(&auth, "after"), 0, "the write committed after the end");
}

/// A `ping` that the server read before `end_sessions` returned gets no `pong`: the close 4003 comes.
#[tokio::test]
async fn a_ping_read_before_revoke_returns_is_refused() {
    let (auth, signed, mut client) = ready_socket().await;
    let after_end = frame_across_the_end(&auth, &signed, &mut client, json!({"t": "ping"})).await;
    assert_eq!(after_end, (Vec::new(), Some(4003)), "the frames before the close, and its code");
}

/// A `sub` that the server read before `end_sessions` returned gets no snapshot: no row goes to the ended session.
/// Before the fix this passed too (the query's answer comes in a later turn, whose select takes the hub's close
/// first); it stays as a guard of the `sub` path.
#[tokio::test]
async fn a_sub_read_before_revoke_returns_is_refused() {
    let (auth, signed, mut client) = ready_socket().await;
    let sub = json!({"t": "sub", "id": "s1", "collection": "users", "where": null});
    let after_end = frame_across_the_end(&auth, &signed, &mut client, sub).await;
    assert_eq!(after_end, (Vec::new(), Some(4003)), "the frames before the close, and its code");
}

/// A `write` that waited in the queue of frames while a `sub` waited for its query, and that the task takes from the
/// queue before `end_sessions` returned, is refused: the snapshot of the `sub` (before the end) goes out, then the
/// close 4003 with no `writeResult`, and no row.
#[tokio::test]
async fn a_queued_write_taken_before_revoke_returns_is_refused() {
    let (auth, signed, mut client) = ready_socket().await;
    let permits = auth.hub().hold_sub_permits().await;
    // The `sub` goes through the gate and waits for a permit: the connection is busy.
    let gate = auth.hub().hold_frame_handles().await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    auth.hub().until("the sub at the gate", |hub| hub.frames_at_handle() == 1).await;
    drop(gate);
    auth.hub().until("the sub left the gate", |hub| hub.frames_at_handle() == 0).await;
    let gate = auth.hub().hold_frame_handles().await;
    client.send(note_write("w1", "after")).await;
    auth.hub().until("the write at the socket's gate", |hub| hub.frames_at_handle() == 1).await;
    drop(gate);
    // The busy connection queues the write when it leaves the gate; the queue's gate holds it when the `sub` has its
    // answer.
    auth.hub().until("the write left the socket's gate", |hub| hub.frames_at_handle() == 0).await;
    let gate = auth.hub().hold_frame_handles().await;
    drop(permits);
    let snapshot = client.next().await;
    assert_eq!((snapshot["t"].as_str(), snapshot["sub"].as_str()), (Some("snapshot"), Some("s1")), "{snapshot}");
    auth.hub().until("the queued write at the gate", |hub| hub.frames_at_handle() == 1).await;
    end_one(&auth, &signed.session).await;
    drop(gate);
    auth.hub().until("the queued write left the gate", |hub| hub.frames_at_handle() == 0).await;
    assert_eq!(frames_until_close(&mut client).await, (Vec::new(), Some(4003)), "the frames before the close, and its code");
    assert_eq!(notes_of(&auth, "after"), 0, "the write committed after the end");
}

/// The secret of an R25 answer of `bearer`, and the R26 of its code now: the enrolment of the acting session.
async fn enrol_with(scene: &Scene, token: &str) -> Vec<u8> {
    let bearer = scene.auth.http().with_bearer(token);
    let started = bearer.post("/api/auth/mfa/enrol/start", &json!({})).await;
    assert_eq!(started.status, 200, "{started:?}");
    let secret = data_encoding::BASE32_NOPAD.decode(started.json()["secret"].as_str().expect("secret").as_bytes()).expect("base32");
    let step = u64::try_from(scene.auth.clock().now_ms().div_euclid(30_000)).expect("a step");
    let code = format!("{:06}", ferrobase_auth::totp::code_at(&secret, step));
    let done = bearer.post("/api/auth/mfa/enrol/confirm", &json!({"code": code})).await;
    assert_eq!(done.status, 200, "{done:?}");
    secret
}

/// Spec 18 and 29a, MFA enabled by the user (R26): the acting session's socket closes with 4004 and the session stays;
/// the new `ready.auth.mfa` is true. A's other session stays open.
#[tokio::test]
async fn revoke_mfa_enabled() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let token = scene.a1.signed.access_token.clone();
    enrol_with(&scene, &token).await;
    assert_revoked(&mut scene, a1, 4004, false).await;
    let (_client, ready) = Client::connect_with_token(scene.auth.port(), &token).await;
    assert_eq!((ready["t"].as_str(), &ready["auth"]["mfa"]), (Some("ready"), &json!(true)), "{ready}");
    assert_open(&mut scene, a2).await;
}

/// Spec 29a, MFA disabled by the user (R27): the acting session's socket closes with 4004; the new `ready.auth.mfa` is
/// false.
#[tokio::test]
async fn revoke_mfa_disabled() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let token = scene.a1.signed.access_token.clone();
    enrol_with(&scene, &token).await;
    assert_revoked(&mut scene, a1, 4004, false).await;
    let (mut client, ready) = Client::connect_with_token(scene.auth.port(), &token).await;
    assert_eq!(ready["auth"]["mfa"], true, "{ready}");
    let off = scene.auth.http().with_bearer(&token).post("/api/auth/mfa/disable", &json!({})).await;
    assert_eq!(off.status, 204, "{off:?}");
    assert_eq!(client.close_before_pong().await, Some(4004));
    let (_client, ready) = Client::connect_with_token(scene.auth.port(), &token).await;
    assert_eq!((ready["t"].as_str(), &ready["auth"]["mfa"]), (Some("ready"), &json!(false)), "{ready}");
    assert_open(&mut scene, a2).await;
}

/// R8 with the second factor of `secret` by the session of `token`, with the code of the next step.
async fn reauth_with_totp(scene: &Scene, token: &str, secret: &[u8]) -> Reply {
    scene.auth.clock().advance(Duration::from_secs(30));
    let step = u64::try_from(scene.auth.clock().now_ms().div_euclid(30_000)).expect("a step");
    let code = format!("{:06}", ferrobase_auth::totp::code_at(secret, step));
    scene.auth.http().with_bearer(token).post("/api/auth/reauth", &json!({"password": scene.a.password, "totp": code})).await
}

/// Review 30, item 2: R8 with the second factor in a session whose `session.mfa` was false makes it true, so the
/// session's sockets close with 4004 (spec 22a: each change of a session's MFA state), and the new `ready.auth.mfa` is
/// true. A second R8 with the second factor changes nothing, and the socket stays open.
#[tokio::test]
async fn revoke_step_up_with_the_second_factor() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let secret = enrol_with(&scene, &scene.a1.signed.access_token.clone()).await;
    assert_revoked(&mut scene, a1, 4004, false).await;
    assert_open(&mut scene, a2).await;
    let token = scene.a2.signed.access_token.clone();
    assert_eq!(reauth_with_totp(&scene, &token, &secret).await.status, 200);
    assert_revoked(&mut scene, a2, 4004, false).await;
    let (client, ready) = Client::connect_with_token(scene.auth.port(), &token).await;
    assert_eq!((ready["t"].as_str(), &ready["auth"]["mfa"]), (Some("ready"), &json!(true)), "{ready}");
    scene.a2.client = client;
    assert_eq!(reauth_with_totp(&scene, &token, &secret).await.status, 200);
    assert_open(&mut scene, a2).await;
}

/// Review 30, item 1: `session.mfa` means "this session proved a factor that the user still has". R27 in one session
/// ends the MFA state of each session of the user: each socket of a session that had it closes with 4004, the sessions
/// stay signed in (spec 29a), and a new `hello` of the other session says `mfa` false.
#[tokio::test]
async fn revoke_mfa_disabled_in_each_session() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let acting = scene.a1.signed.access_token.clone();
    let secret = enrol_with(&scene, &acting).await;
    assert_revoked(&mut scene, a1, 4004, false).await;
    let other = scene.a2.signed.access_token.clone();
    assert_eq!(reauth_with_totp(&scene, &other, &secret).await.status, 200);
    assert_revoked(&mut scene, a2, 4004, false).await;
    let (client, ready) = Client::connect_with_token(scene.auth.port(), &other).await;
    assert_eq!(ready["auth"]["mfa"], true, "{ready}");
    scene.a2.client = client;
    let off = scene.auth.http().with_bearer(&acting).post("/api/auth/mfa/disable", &json!({})).await;
    assert_eq!(off.status, 204, "{off:?}");
    assert_revoked(&mut scene, a2, 4004, false).await;
    let (_client, ready) = Client::connect_with_token(scene.auth.port(), &other).await;
    assert_eq!((ready["t"].as_str(), &ready["auth"]["mfa"]), (Some("ready"), &json!(false)), "{ready}");
    let me = scene.auth.http().with_bearer(&other).get("/api/auth/me").await;
    assert_eq!((me.status, &me.json()["session"]["mfa"]), (200, &json!(false)), "the session stays, with no MFA: {me:?}");
    assert_open(&mut scene, b).await;
}

/// Spec 29a, the MFA reset by a superuser (R46): each session of A ends and each of its sockets closes with 4003; B's
/// socket stays open.
#[tokio::test]
async fn revoke_mfa_reset() {
    let mut scene = Scene::start(SettingsPatch::default()).await;
    let root = scene.auth.make_superuser().await;
    let token = scene.auth.sign_in(&root).await.access_token;
    let path = format!("/api/auth/admin/users/{}/mfa-reset", scene.a.id);
    let reset = scene.auth.http().with_bearer(&token).post(&path, &json!({})).await;
    assert_eq!(reset.status, 204, "{reset:?}");
    assert_revoked(&mut scene, a1, 4003, true).await;
    assert_revoked(&mut scene, a2, 4003, true).await;
    assert_open(&mut scene, b).await;
}
