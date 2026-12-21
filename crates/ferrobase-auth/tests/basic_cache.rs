//! The credential cache of the Basic verify handle (plan dav-1a, Task 5; rulings 2-6): one hash for many requests of
//! one client, one flight for each key, an entry that each credential change ends at once, the age and the bound, the
//! clear at a master key rotation, and the throttle before the cache. No test waits on real time: the server's clock is
//! a `TestClock` that only the test moves, a held hash is a gate of the hasher that the test opens, and a test waits on
//! a channel (the gate, the count of waits on a flight). `HANG_GUARD` bounds a wait only on a failure path.
use std::{net::IpAddr, time::Duration};

use ferrobase_auth::{
    app_passwords::BasicProtocol,
    basic::{BASIC_CACHE_LIFE_MS, BasicMethod, BasicRefusal, VerifiedUser},
    test_support::{NewTestUser, SettingsPatch, TestAuth, TestUser},
};
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use serde_json::{Value, json};
use tokio::task::JoinSet;

/// A password that no user of these tests has.
const WRONG: &str = "a wrong password that no user has";

/// The address `198.51.100.<last>`.
fn ip(last: u8) -> IpAddr {
    IpAddr::from([198, 51, 100, last])
}

/// The count of hashes of the service so far.
fn hashes(auth: &TestAuth) -> u64 {
    auth.auth().hasher().hashes_run()
}

/// `verify_basic` for the protocol `dav`, and the count of hashes that it ran.
async fn counted(auth: &TestAuth, name: &str, password: &str, peer: IpAddr) -> (Result<VerifiedUser, BasicRefusal>, u64) {
    let before = hashes(auth);
    let result = auth.auth().verify_basic(name, password, BasicProtocol::Dav, peer).await;
    (result, hashes(auth) - before)
}

/// The method of a result, or its refusal. It holds no secret: a failure message can show it.
fn method(result: &Result<VerifiedUser, BasicRefusal>) -> Result<BasicMethod, BasicRefusal> {
    result.as_ref().map(|verified| verified.method.clone()).map_err(Clone::clone)
}

/// The id and the text of a new app password of `user` (R54, with a new session of the user), for both protocols.
async fn app_password(auth: &TestAuth, user: &TestUser) -> (String, String) {
    let signed = auth.sign_in(user).await;
    let reply = auth.http().with_bearer(&signed.access_token).post("/api/auth/app-passwords", &json!({"name": "a phone"})).await;
    assert_eq!(reply.status, 200, "R54 answers 200 (status {})", reply.status);
    let answer = reply.json();
    let text = |field: &str| answer[field].as_str().unwrap_or_else(|| panic!("the answer of R54 has no {field}")).to_string();
    (text("id"), text("password"))
}

/// Sets the org setting `requireMfa` through the control socket.
async fn require_mfa(auth: &TestAuth, on: bool) {
    let set = auth.control(&json!({"v": 1, "op": "settings.set", "args": {"key": "requireMfa", "value": on}})).await;
    assert_eq!(set["ok"], true, "{set}");
}

/// R12: `user` changes its password to `new` (a new session has step-up).
async fn change_password(auth: &TestAuth, user: &TestUser, new: &str) {
    let signed = auth.sign_in(user).await;
    let changed = auth.http().with_bearer(&signed.access_token).post("/api/auth/password/change", &json!({"password": new})).await;
    assert_eq!(changed.status, 204, "R12 (status {})", changed.status);
}

/// `ops::user_set_disabled` of `user`, as the CLI.
async fn set_disabled(auth: &TestAuth, user: &str, disabled: bool) {
    let (service, user) = (auth.auth().clone(), user.to_string());
    ferrobase_spawn::spawn_blocking(move || {
        ferrobase_auth::ops::user_set_disabled(&service, &ferrobase_auth::Actor::Cli { uid: 0 }, &user, disabled)
    })
    .await
    .expect("the op ends")
    .expect("the op");
}

/// A system write of the statements `sql`, each with the bound values of its row. It makes a state that no route makes
/// alone (one condition of the validation read at a time).
async fn system_sql(auth: &TestAuth, sql: Vec<(&'static str, Vec<String>)>) {
    let database = auth.database().clone();
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            for (statement, values) in sql {
                tx.execute(statement, rusqlite::params_from_iter(values))?;
            }
            Ok(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the system write");
}

/// The `writeResult` of a sync delete of the row `id` of `app_passwords` on `client`.
async fn sync_delete(client: &mut Client, id: &str) -> Value {
    let op = json!({"op": "delete", "collection": "app_passwords", "id": id});
    client.send(json!({"t": "write", "id": "w1", "key": format!("{:0>16}", "w1"), "ops": [op]})).await;
    loop {
        let message = client.next().await;
        if message["t"] == "writeResult" {
            return message;
        }
    }
}

/// Makes the entry of (`name`, `password`) with one success from `peer`, and gives the method. The twin of each change:
/// a second call with no change passes with no hash.
async fn filled(auth: &TestAuth, name: &str, password: &str, peer: IpAddr) -> BasicMethod {
    let (first, _) = counted(auth, name, password, peer).await;
    let first = method(&first).unwrap_or_else(|refusal| panic!("the first call passes: {refusal:?}"));
    let (twin, hashes) = counted(auth, name, password, peer).await;
    assert_eq!((method(&twin), hashes), (Ok(first.clone()), 0), "the twin: a ready entry passes with no hash");
    first
}

/// V1: a hash held at the gate; 8 parallel calls of one user's password. One call runs the hash, the 7 others wait on
/// its flight; when the gate opens, all 8 pass, the hashes grew by 1 and the cache has 1 entry. The twin: 8 calls of an
/// app password run no hash.
#[tokio::test]
async fn eight_requests_run_one_hash() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    let (id, app) = app_password(&auth, &member).await;
    let mut hold = auth.hold_hashes();
    let mut waits = auth.auth().basic_cache_waits();
    let start = *waits.borrow();
    let before = hashes(&auth);
    let mut calls = JoinSet::new();
    for _ in 0..8 {
        let (service, name, password) = (auth.auth().clone(), member.email.clone(), member.password.clone());
        ferrobase_spawn::spawn_in(&mut calls, async move { service.verify_basic(&name, &password, BasicProtocol::Dav, ip(1)).await });
    }
    tokio::time::timeout(HANG_GUARD, hold.reached()).await.expect("the first hash reaches the gate");
    tokio::time::timeout(HANG_GUARD, async {
        tokio::select! {
            waited = waits.wait_for(|count| *count >= start + 7) => { waited.expect("the count of waits"); }
            ended = calls.join_next() => {
                let ended = ended.map(|joined| joined.map(|result| method(&result)));
                panic!("a call ended before the gate opened: {ended:?}");
            }
        }
    })
    .await
    .expect("7 calls wait on the flight");
    hold.open();
    let mut passed = 0;
    while let Some(joined) = calls.join_next().await {
        assert_eq!(method(&joined.expect("the call ends")), Ok(BasicMethod::Password));
        passed += 1;
    }
    assert_eq!(passed, 8);
    assert_eq!(hashes(&auth) - before, 1, "one hash for 8 calls");
    assert_eq!(auth.auth().basic_cache_len(), 1);
    // The twin: an app password runs no hash.
    let before = hashes(&auth);
    let mut calls = JoinSet::new();
    for _ in 0..8 {
        let (service, name, password) = (auth.auth().clone(), member.email.clone(), app.clone());
        ferrobase_spawn::spawn_in(&mut calls, async move { service.verify_basic(&name, &password, BasicProtocol::Dav, ip(1)).await });
    }
    while let Some(joined) = calls.join_next().await {
        assert_eq!(method(&joined.expect("the call ends")), Ok(BasicMethod::AppPassword { id: id.clone() }));
    }
    assert_eq!(hashes(&auth) - before, 0, "an app password runs no hash");
    assert_eq!(auth.auth().basic_cache_len(), 2);
}

/// V2: with a ready entry, each change of the credential state makes the next call `Invalid` with no clock move: a
/// sync delete of the app password's row, R12, a disable, a TOTP enrolment, `requireMfa`, and (each condition of the
/// validation read alone, by a system write) a revoked secret, a secret of another kind, of another user or with other
/// scopes, a live secret with no row, a disabled user with a live secret, a name that moved to another user. Each case
/// has its twin: the call before the change passes with 0 hashes (`filled`). The role of a hit comes from the read.
#[tokio::test]
async fn each_credential_change_ends_the_entry_at_once() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let invalid = |result: &Result<VerifiedUser, BasicRefusal>, case: &str| {
        assert_eq!(method(result), Err(BasicRefusal::Invalid), "{case}");
    };
    // A sync delete of the row of the app password, by its owner.
    let alice = auth.make_user("member").await;
    let (id, app) = app_password(&auth, &alice).await;
    assert_eq!(filled(&auth, &alice.email, &app, ip(1)).await, BasicMethod::AppPassword { id: id.clone() });
    let signed = auth.sign_in(&alice).await;
    let (mut client, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let deleted = sync_delete(&mut client, &id).await;
    assert!(deleted["error"].is_null(), "the owner deletes the row: {deleted}");
    invalid(&counted(&auth, &alice.email, &app, ip(1)).await.0, "a deleted row");

    // R12: the old password of the account.
    let bob = auth.make_user("member").await;
    filled(&auth, &bob.email, &bob.password, ip(2)).await;
    change_password(&auth, &bob, "a new long password of bob").await;
    invalid(&counted(&auth, &bob.email, &bob.password, ip(2)).await.0, "R12");

    // A disable: the account password and an app password.
    let carol = auth.make_user("member").await;
    let (_, carol_app) = app_password(&auth, &carol).await;
    filled(&auth, &carol.email, &carol.password, ip(3)).await;
    filled(&auth, &carol.email, &carol_app, ip(3)).await;
    set_disabled(&auth, &carol.id, true).await;
    invalid(&counted(&auth, &carol.email, &carol.password, ip(3)).await.0, "a disable, the password");
    invalid(&counted(&auth, &carol.email, &carol_app, ip(3)).await.0, "a disable, the app password");

    // A confirmed TOTP.
    let dave = auth.make_user("member").await;
    filled(&auth, &dave.email, &dave.password, ip(4)).await;
    auth.enrol_totp(&dave.id).await;
    invalid(&counted(&auth, &dave.email, &dave.password, ip(4)).await.0, "a TOTP enrolment");

    // `requireMfa` on.
    let erin = auth.make_user("member").await;
    filled(&auth, &erin.email, &erin.password, ip(5)).await;
    require_mfa(&auth, true).await;
    invalid(&counted(&auth, &erin.email, &erin.password, ip(5)).await.0, "requireMfa");
    require_mfa(&auth, false).await;

    // Each condition of the app password read alone.
    let other = auth.make_user("member").await;
    let app_cases: [(&str, &'static str, bool); 5] = [
        ("a revoked secret with its row", "UPDATE _api_tokens SET revoked_at = 1 WHERE id = ?1", false),
        ("a secret of another kind", "UPDATE _api_tokens SET kind = 'personal' WHERE id = ?1", false),
        ("a secret with other scopes", "UPDATE _api_tokens SET scopes = 'mail' WHERE id = ?1", false),
        ("a live secret with no row", "DELETE FROM app_passwords WHERE id = ?1", true),
        ("a secret of another user", "UPDATE _api_tokens SET user = ?2 WHERE id = ?1", false),
    ];
    for (n, (case, statement, deletes_row)) in app_cases.into_iter().enumerate() {
        let user = auth.make_user("member").await;
        let (id, app) = app_password(&auth, &user).await;
        let peer = ip(10 + u8::try_from(n).unwrap_or(0));
        filled(&auth, &user.email, &app, peer).await;
        let mut sql = vec![(statement, vec![id.clone(), other.id.clone()][..statement.matches('?').count()].to_vec())];
        if deletes_row {
            // The trigger of the delete revokes the secret: the same write makes it live again.
            sql.push(("UPDATE _api_tokens SET revoked_at = NULL WHERE id = ?1", vec![id.clone()]));
        }
        system_sql(&auth, sql).await;
        invalid(&counted(&auth, &user.email, &app, peer).await.0, case);
    }

    // A disabled user with a live secret: the change worker holds before its write, so the row stays.
    let frank = auth.make_user("member").await;
    let (id, app) = app_password(&auth, &frank).await;
    filled(&auth, &frank.email, &app, ip(20)).await;
    let (reached, release) = auth.auth().hold_user_change_end();
    set_disabled(&auth, &frank.id, true).await;
    let held = ferrobase_spawn::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends");
    assert!(held.is_ok(), "the worker holds on the effect of the disable");
    // The disable revoked the secret at its commit: this write makes it live again.
    system_sql(&auth, vec![("UPDATE _api_tokens SET revoked_at = NULL WHERE id = ?1", vec![id])]).await;
    invalid(&counted(&auth, &frank.email, &app, ip(20)).await.0, "a disabled user with a live secret");
    release.send(()).expect("the release");
    auth.user_changes_settled().await;

    // A name that moved to another user: the old name with the old credential is refused.
    let gina = auth.make_user("member").await;
    let (_, gina_app) = app_password(&auth, &gina).await;
    // Another password than gina's: the old name with gina's password must not pass as hank.
    let hank_password = Some("the long password of hank".to_string());
    let hank = auth.make_user_with(NewTestUser { password: hank_password, ..NewTestUser::default() }).await;
    filled(&auth, &gina.email, &gina.password, ip(21)).await;
    filled(&auth, &gina.email, &gina_app, ip(21)).await;
    system_sql(
        &auth,
        vec![
            ("UPDATE _credentials SET email = 'moved@example.test' WHERE user = ?1", vec![gina.id.clone()]),
            ("UPDATE _credentials SET email = ?2 WHERE user = ?1", vec![hank.id.clone(), gina.email.clone()]),
        ],
    )
    .await;
    invalid(&counted(&auth, &gina.email, &gina.password, ip(21)).await.0, "a moved name, the password");
    invalid(&counted(&auth, &gina.email, &gina_app, ip(21)).await.0, "a moved name, the app password");

    // The role of a hit comes from the validation read.
    let ivan = auth.make_user("member").await;
    filled(&auth, &ivan.email, &ivan.password, ip(22)).await;
    system_sql(&auth, vec![("UPDATE users SET role = 'admin' WHERE id = ?1", vec![ivan.id.clone()])]).await;
    let (hit, hashes) = counted(&auth, &ivan.email, &ivan.password, ip(22)).await;
    assert_eq!((hit.map(|verified| verified.role), hashes), (Ok("admin".to_string()), 0), "the new role at once");
    auth.user_changes_settled().await;
}

/// V3: after R12, the new password passes with one hash, then with none.
#[tokio::test]
async fn a_new_password_after_a_change_passes_with_one_hash() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    filled(&auth, &member.email, &member.password, ip(1)).await;
    let new = "a new long password of the member";
    change_password(&auth, &member, new).await;
    let (first, hashes) = counted(&auth, &member.email, new, ip(1)).await;
    assert_eq!((method(&first), hashes), (Ok(BasicMethod::Password), 1), "the new password, the first time");
    let (second, hashes) = counted(&auth, &member.email, new, ip(1)).await;
    assert_eq!((method(&second), hashes), (Ok(BasicMethod::Password), 0), "the new password, from the cache");
}

/// V4: an entry lives 5 minutes: 1 ms before, a call runs no hash; at 5 minutes, one hash. With the bound lowered to
/// 3, the success of a 4th user evicts the oldest entry.
#[tokio::test]
async fn an_entry_lives_five_minutes_and_the_cache_has_a_bound() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    filled(&auth, &member.email, &member.password, ip(1)).await;
    let life = u64::try_from(BASIC_CACHE_LIFE_MS).unwrap_or(u64::MAX);
    auth.clock().advance(Duration::from_millis(life - 1));
    let (young, hashes) = counted(&auth, &member.email, &member.password, ip(1)).await;
    assert_eq!((method(&young), hashes), (Ok(BasicMethod::Password), 0), "1 ms before the end of its life");
    auth.clock().advance(Duration::from_millis(1));
    let (old, hashes) = counted(&auth, &member.email, &member.password, ip(1)).await;
    assert_eq!((method(&old), hashes), (Ok(BasicMethod::Password), 1), "at the end of its life");
    let (again, hashes) = counted(&auth, &member.email, &member.password, ip(1)).await;
    assert_eq!((method(&again), hashes), (Ok(BasicMethod::Password), 0), "the new entry");

    let auth = TestAuth::start(SettingsPatch::default()).await;
    auth.auth().set_basic_cache_max(3);
    let mut users = Vec::new();
    for _ in 0..4 {
        users.push(auth.make_user("member").await);
    }
    for user in &users[..3] {
        filled(&auth, &user.email, &user.password, ip(1)).await;
    }
    assert_eq!(auth.auth().basic_cache_len(), 3);
    filled(&auth, &users[3].email, &users[3].password, ip(1)).await;
    assert_eq!(auth.auth().basic_cache_len(), 3, "the bound");
    for user in &users[1..] {
        let (kept, hashes) = counted(&auth, &user.email, &user.password, ip(1)).await;
        assert_eq!((method(&kept), hashes), (Ok(BasicMethod::Password), 0), "a newer entry stays");
    }
    let (evicted, hashes) = counted(&auth, &users[0].email, &users[0].password, ip(1)).await;
    assert_eq!((method(&evicted), hashes), (Ok(BasicMethod::Password), 1), "the oldest entry went");
}

/// V5: after `key.rotate_master` the cache is empty and the cached app password is `Invalid`. The twins: the account
/// password passes, and a new app password made after the rotation passes.
#[tokio::test]
async fn a_master_key_rotation_ends_each_entry() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    let (_, app) = app_password(&auth, &member).await;
    filled(&auth, &member.email, &app, ip(1)).await;
    filled(&auth, &member.email, &member.password, ip(1)).await;
    assert_eq!(auth.auth().basic_cache_len(), 2);
    let rotated = auth.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
    assert_eq!(auth.auth().basic_cache_len(), 0, "the rotation empties the cache");
    assert_eq!(counted(&auth, &member.email, &app, ip(1)).await.0, Err(BasicRefusal::Invalid), "the cached app password");
    let (passed, hashes) = counted(&auth, &member.email, &member.password, ip(1)).await;
    assert_eq!((method(&passed), hashes), (Ok(BasicMethod::Password), 1), "the account password, with one hash");
    auth.user_changes_settled().await;
    let (id, new) = app_password(&auth, &member).await;
    let (passed, hashes) = counted(&auth, &member.email, &new, ip(1)).await;
    assert_eq!((method(&passed), hashes), (Ok(BasicMethod::AppPassword { id }), 0), "a new app password");
}

/// V6: a blocked address and a blocked name are `Throttled` also with a ready entry, with no hash. The twins: the
/// entry passes from another address, and the entry of another name passes from the address of the blocked name.
#[tokio::test]
async fn a_throttled_address_is_refused_with_a_ready_entry() {
    let patch = SettingsPatch::default().set("auth.throttle.accountFailures", "5").set("auth.throttle.addressFailures", "7");
    let auth = TestAuth::start(patch).await;
    let (member, other) = (auth.make_user("member").await, auth.make_user("member").await);
    filled(&auth, &member.email, &member.password, ip(1)).await;
    filled(&auth, &other.email, &other.password, ip(9)).await;
    for n in 0..7 {
        let name = format!("nobody{n}@example.test");
        assert_eq!(counted(&auth, &name, WRONG, ip(1)).await.0, Err(BasicRefusal::Invalid), "failure {n} of address 1");
    }
    let (blocked, hashes) = counted(&auth, &member.email, &member.password, ip(1)).await;
    assert!(matches!(blocked, Err(BasicRefusal::Throttled { retry_after }) if retry_after > 0), "address 1: {:?}", method(&blocked));
    assert_eq!(hashes, 0);
    let (twin, hashes) = counted(&auth, &member.email, &member.password, ip(2)).await;
    assert_eq!((method(&twin), hashes), (Ok(BasicMethod::Password), 0), "the twin: another address");
    // The name: 5 failures from addresses 3-7 block it.
    for n in 0..5 {
        assert_eq!(counted(&auth, &member.email, WRONG, ip(3 + n)).await.0, Err(BasicRefusal::Invalid), "failure {n} of the name");
    }
    let (blocked, hashes) = counted(&auth, &member.email, &member.password, ip(9)).await;
    assert!(matches!(blocked, Err(BasicRefusal::Throttled { .. })), "the name: {:?}", method(&blocked));
    assert_eq!(hashes, 0);
    let (twin, hashes) = counted(&auth, &other.email, &other.password, ip(9)).await;
    assert_eq!((method(&twin), hashes), (Ok(BasicMethod::Password), 0), "the twin: another name");
}

/// Q2 (B3): a flight held at the gate is dropped; the call that waits on it then runs its own check (one more hash
/// reaches the gate) and passes.
#[tokio::test]
async fn a_dropped_flight_frees_its_waiters() {
    // The hash of the dropped flight keeps one slot while the gate is closed, so the waiter's own hash needs a second
    // slot: the patch names two and does not rely on the default.
    let auth = TestAuth::start(SettingsPatch::default().set("auth.hashConcurrency", "2")).await;
    let member = auth.make_user("member").await;
    let mut hold = auth.hold_hashes();
    let mut waits = auth.auth().basic_cache_waits();
    let start = *waits.borrow();
    let before = hashes(&auth);
    let call = || {
        let (service, name, password) = (auth.auth().clone(), member.email.clone(), member.password.clone());
        ferrobase_spawn::spawn(async move { service.verify_basic(&name, &password, BasicProtocol::Dav, ip(1)).await })
    };
    let flight = call();
    tokio::time::timeout(HANG_GUARD, hold.reached()).await.expect("the flight's hash reaches the gate");
    let waiter = call();
    tokio::time::timeout(HANG_GUARD, waits.wait_for(|count| *count > start)).await.expect("the call waits").expect("the waits");
    flight.abort();
    assert!(flight.await.is_err_and(|error| error.is_cancelled()), "the flight is dropped");
    tokio::time::timeout(HANG_GUARD, hold.reached()).await.expect("the waiter runs its own hash");
    hold.open();
    let result = tokio::time::timeout(HANG_GUARD, waiter).await.expect("the waiter ends").expect("the task");
    assert_eq!(method(&result), Ok(BasicMethod::Password));
    assert_eq!(auth.auth().basic_cache_len(), 1, "the waiter's own flight stored its entry");
    // The waiter's own hash ran; the hash of the dropped flight can end later.
    assert!(hashes(&auth) > before, "the waiter ran a hash");
}
