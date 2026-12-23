//! The users handle of a Rust package (plan mail-1b, Task 4; spec 8.4): a package disables a user with a reason, never
//! the last enabled user of the owner role (`auth.firstRole`), and lists the enabled managers (`auth.managerRoles`).
//! The package actor (`Actor::Package`) passes the act `Disable` only. The tests call the auth layer directly with the
//! actor `package:fbtest` (controller ruling R4: `ferrobase-auth` cannot depend on `ferrobase-packages`).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A refused call changes nothing: no row, no event.
use ferrobase_auth::{
    Actor,
    manage::Act,
    ops::{SeedUserValues, seed_user_reset},
    test_support::{NewTestUser, Reply, SettingsPatch, TestAuth, TestEvent, TestUser},
};
use ferrobase_data::{Origin, SqlValue};
use serde_json::{Value, json};
use zeroize::Zeroizing;

const REASON: &str = "five hard bounces";

fn package() -> Actor {
    Actor::Package { name: "fbtest".to_string() }
}

/// The settings of most tests: `owner, admin, member`, the managers `owner, admin`, the owner role `owner`.
fn settings() -> SettingsPatch {
    SettingsPatch::default().set("auth.roles", "owner,admin,member").set("auth.managerRoles", "owner,admin").set("auth.firstRole", "owner")
}

fn disabled(auth: &TestAuth, id: &str) -> bool {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT disabled FROM users WHERE id = ?1", [id], |row| row.get(0)))
        .expect("the row")
}

/// The events `user.disabled` of `id`.
fn disable_events(auth: &TestAuth, id: &str) -> Vec<TestEvent> {
    auth.events().into_iter().filter(|event| event.event == "user.disabled" && event.user.as_deref() == Some(id)).collect()
}

async fn disable(auth: &TestAuth, user: &TestUser, reason: &str) -> Result<bool, String> {
    auth.auth().disable_with_reason(&package(), &user.id, reason).await.map_err(|error| error.code.to_string())
}

/// U1 `a_package_disables_a_user_with_an_event`: the disable gives `true`, the user is disabled, one event
/// `user.disabled` names the actor `package:fbtest` and the reason, and the user's sessions end.
#[tokio::test]
async fn a_package_disables_a_user_with_an_event() {
    let auth = TestAuth::start(settings()).await;
    auth.make_user("owner").await;
    let bob = auth.make_user("member").await;
    let signed = auth.sign_in(&bob).await;
    let before = auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await;
    assert_eq!(before.status, 200, "the positive control: the session works before the disable");
    assert_eq!(disable(&auth, &bob, REASON).await, Ok(true));
    auth.user_changes_settled().await;
    assert!(disabled(&auth, &bob.id), "bob is disabled");
    let events = disable_events(&auth, &bob.id);
    assert_eq!(events.len(), 1, "one event");
    assert_eq!(events[0].actor.as_deref(), Some("package:fbtest"));
    assert_eq!(events[0].detail, json!({"reason": REASON}));
    let after = auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await;
    assert_eq!(after.json()["error"]["code"], "session_ended", "the session of bob ended");
}

/// U2 `a_second_disable_changes_nothing`: a disable of a disabled user gives `false` and writes no second event.
#[tokio::test]
async fn a_second_disable_changes_nothing() {
    let auth = TestAuth::start(settings()).await;
    auth.make_user("owner").await;
    let bob = auth.make_user("member").await;
    assert_eq!(disable(&auth, &bob, REASON).await, Ok(true));
    assert_eq!(disable(&auth, &bob, "again").await, Ok(false));
    assert!(disabled(&auth, &bob.id));
    assert_eq!(disable_events(&auth, &bob.id).len(), 1, "no second event");
}

/// U3 `the_last_owner_is_kept`: the last enabled user of `auth.firstRole` is `last_owner` and stays enabled, for the
/// package and for an operator on the control socket; a second owner can go. The twin of the setting: with the roles
/// `chief, staff` and the owner role `chief`, the last `chief` is kept and the last `staff` goes.
#[tokio::test]
async fn the_last_owner_is_kept() {
    let auth = TestAuth::start(settings()).await;
    let first = auth.make_user("owner").await;
    let events = auth.events().len();
    assert_eq!(disable(&auth, &first, REASON).await, Err("last_owner".to_string()));
    assert!(!disabled(&auth, &first.id), "the last owner stays enabled");
    assert_eq!(auth.events().len(), events, "a refusal writes no event");
    let answer = auth.control(&json!({"v": 1, "op": "user.disable", "args": {"user": first.id}})).await;
    assert_eq!(answer["error"]["code"], "last_owner", "the operator is refused too: {answer}");
    assert!(!disabled(&auth, &first.id));
    // Two owners: the first disable passes, the second is the last owner.
    let second = auth.make_user("owner").await;
    assert_eq!(disable(&auth, &first, REASON).await, Ok(true), "a second owner stays: the first can go");
    assert_eq!(disable(&auth, &second, REASON).await, Err("last_owner".to_string()));
    assert!(!disabled(&auth, &second.id));
    let answer = auth.control(&json!({"v": 1, "op": "user.disable", "args": {"user": second.id}})).await;
    assert_eq!(answer["error"]["code"], "last_owner", "{answer}");

    // The twin of the setting: the owner role is the setting, not the text `owner`.
    let other = SettingsPatch::default().set("auth.roles", "chief,staff").set("auth.firstRole", "chief");
    let auth = TestAuth::start(other).await;
    let chief = auth.make_user("chief").await;
    let staff = auth.make_user("staff").await;
    assert_eq!(disable(&auth, &chief, REASON).await, Err("last_owner".to_string()), "the last chief is kept");
    assert!(!disabled(&auth, &chief.id));
    assert_eq!(disable(&auth, &staff, REASON).await, Ok(true), "the last staff user goes");
}

/// U4 `the_package_actor_is_narrow`: the package actor passes `Disable` and no other act, in `Auth::permit` and in the
/// ops; a refused op changes nothing.
#[tokio::test]
async fn the_package_actor_is_narrow() {
    let auth = TestAuth::start(settings()).await;
    auth.make_user("owner").await;
    let bob = auth.make_user("member").await;
    let acts = [
        Act::Read,
        Act::Change,
        Act::GiveRole("member"),
        Act::SetSuperuser,
        Act::Delete,
        Act::EndSessions,
        Act::ResetPassword,
        Act::ResetMfa,
        Act::Invite { role: "member" },
        Act::Reinvite,
    ];
    for act in acts {
        let refused = auth.auth().permit_for_tests(&package(), &bob.id, act).map_err(|error| error.code);
        assert_eq!(refused, Err("not_allowed"), "{act:?}");
    }
    let passed = auth.auth().permit_for_tests(&package(), &bob.id, Act::Disable).map_err(|error| error.code);
    assert_eq!(passed, Ok(()), "the twin: Disable passes");
    let events = auth.events().len();
    let code = |result: Result<(), ferrobase_auth::AuthError>| result.map_err(|error| error.code);
    let a = auth.auth();
    assert_eq!(code(ferrobase_auth::ops::user_delete(a, &package(), &bob.id)), Err("not_allowed"), "delete");
    assert_eq!(code(ferrobase_auth::ops::user_set_role(a, &package(), &bob.id, "admin").map(|_| ())), Err("not_allowed"), "role");
    assert_eq!(code(ferrobase_auth::ops::user_set_superuser(a, &package(), &bob.id, true).map(|_| ())), Err("not_allowed"), "superuser");
    assert_eq!(code(ferrobase_auth::ops::user_end_sessions(a, &package(), &bob.id).map(|_| ())), Err("not_allowed"), "end sessions");
    assert_eq!(auth.events().len(), events, "a refusal writes no event");
    assert!(!disabled(&auth, &bob.id));
    let role: String = {
        let id = bob.id.clone();
        auth.database().auth_read(move |conn| conn.query_row("SELECT role FROM users WHERE id = ?1", [id], |row| row.get(0))).expect("bob")
    };
    assert_eq!(role, "member", "the role did not change");
    // The twin through the op: a disable passes.
    assert_eq!(disable(&auth, &bob, REASON).await, Ok(true));
    // A package never enables.
    let enable = ferrobase_auth::ops::user_set_disabled(a, &package(), &bob.id, false).map(|_| ());
    assert_eq!(code(enable), Err("not_allowed"), "enable");
    assert!(disabled(&auth, &bob.id));
}

async fn admins(auth: &TestAuth) -> Vec<String> {
    auth.auth().manager_ids().await.expect("the managers")
}

/// U5 `admins_lists_the_managers`: the enabled users whose role is in `auth.managerRoles`, sorted by id. The twins: the
/// setting `staff` lists the enabled `staff` users only; the empty default lists none.
#[tokio::test]
async fn admins_lists_the_managers() {
    let auth = TestAuth::start(settings()).await;
    let owners = [auth.make_user("owner").await, auth.make_user("owner").await];
    let admin = auth.make_user("admin").await;
    auth.make_user("member").await;
    let gone = auth.make_user("admin").await;
    assert_eq!(disable(&auth, &gone, REASON).await, Ok(true));
    let mut expected = vec![owners[0].id.clone(), owners[1].id.clone(), admin.id.clone()];
    expected.sort();
    let listed = admins(&auth).await;
    assert!(!listed.is_empty());
    assert_eq!(listed, expected);

    let staff_only = SettingsPatch::default().set("auth.roles", "chief,staff,member").set("auth.managerRoles", "staff");
    let auth = TestAuth::start(staff_only).await;
    auth.make_user("chief").await;
    let staff = [auth.make_user("staff").await, auth.make_user("staff").await];
    auth.make_user("member").await;
    assert_eq!(disable(&auth, &staff[1], REASON).await, Ok(true));
    let listed = admins(&auth).await;
    assert_eq!(listed, vec![staff[0].id.clone()], "the enabled staff users only");

    let none = SettingsPatch::default().set("auth.roles", "owner,admin,member");
    let auth = TestAuth::start(none).await;
    auth.make_user("owner").await;
    auth.make_user("admin").await;
    assert_eq!(admins(&auth).await, Vec::<String>::new(), "the empty default lists no manager");
}

/// Spec 6a ("Lists"): a manager deleted through the op is not in `admins`; its row stays in the state "deleted". The twin:
/// the manager is listed before the delete.
#[tokio::test]
async fn admins_leaves_out_a_deleted_manager() {
    let auth = TestAuth::start(settings()).await;
    let owner = auth.make_user("owner").await;
    let admin = auth.make_user("admin").await;
    let mut both = vec![owner.id.clone(), admin.id.clone()];
    both.sort();
    assert_eq!(admins(&auth).await, both, "the positive control: the admin is listed before the delete");
    let (service, id) = (auth.auth().clone(), admin.id.clone());
    ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_delete(&service, &Actor::System, &id))
        .await
        .expect("the delete ends")
        .expect("the delete passes");
    auth.user_changes_settled().await;
    let id = admin.id.clone();
    let kept: bool = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT deleted FROM users WHERE id = ?1", [id], |row| row.get(0)))
        .expect("the row stays");
    assert!(kept, "the row is in the state deleted");
    assert_eq!(admins(&auth).await, vec![owner.id.clone()], "the deleted admin is not listed");
}

/// U6 `a_reason_is_checked`: a reason is 1 to 200 characters with no control character; a refused reason changes
/// nothing. The twin: 200 characters pass.
#[tokio::test]
async fn a_reason_is_checked() {
    let auth = TestAuth::start(settings()).await;
    auth.make_user("owner").await;
    let bob = auth.make_user("member").await;
    let events = auth.events().len();
    for (what, reason) in [
        ("empty", String::new()),
        ("201 characters", "é".repeat(201)),
        ("a line break", "a\nb".to_string()),
        ("a right-to-left override (Cf)", "bounce\u{202E}gnp.exe".to_string()),
        ("a zero-width space (Cf)", "a\u{200B}b".to_string()),
    ] {
        assert_eq!(disable(&auth, &bob, &reason).await, Err("invalid_request".to_string()), "{what}");
    }
    assert!(!disabled(&auth, &bob.id), "a refused reason changes nothing");
    assert_eq!(auth.events().len(), events, "and writes no event");
    let longest = "é".repeat(200);
    assert_eq!(disable(&auth, &bob, &longest).await, Ok(true), "200 characters pass");
    assert_eq!(disable_events(&auth, &bob.id)[0].detail, json!({"reason": longest}));
}

// Fix round 1 (rulings R19, R20; items M4, M5, M9).

/// What a test reads of a user: the role, `disabled`, and whether the row exists.
fn state(auth: &TestAuth, id: &str) -> Option<(String, bool)> {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| {
            use rusqlite::OptionalExtension as _;
            conn.query_row("SELECT role, disabled FROM users WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?))).optional()
        })
        .expect("the read")
}

fn code_of(reply: &Reply) -> String {
    reply.json()["error"]["code"].as_str().unwrap_or_default().to_string()
}

/// The paths of R19 that can take the owner role away from a user: R43 `role`, R44, the socket `user.set_role` and
/// `user.delete`, raw SQL of server code (`UPDATE users SET role`), the seed reset of a user and the delete of the
/// system (a seed clean). Raw SQL cannot delete a user at all (spec 6a): `raw_sql_cannot_delete_an_owner`.
const PATHS: [&str; 7] = ["R43 role", "R44 delete", "socket set_role", "socket delete", "raw role", "seed reset", "system delete"];

/// The path `what` on the user `id` (`token`: a superuser's): `None` when it passed, else the error.
async fn run_path(auth: &TestAuth, what: &str, id: &str, token: &str) -> Option<String> {
    let admin_path = format!("/api/auth/admin/users/{id}");
    match what {
        "R43 role" => {
            let body = serde_json::to_vec(&json!({"role": "admin"})).expect("json");
            let reply = auth.http().with_bearer(token).send("PATCH", &admin_path, Some("application/json"), body).await;
            (reply.status != 200).then(|| format!("{} {}", reply.status, code_of(&reply)))
        }
        "R44 delete" => {
            let reply = auth.http().with_bearer(token).send("DELETE", &admin_path, Some("application/json"), Vec::new()).await;
            (reply.status != 200 && reply.status != 204).then(|| format!("{} {}", reply.status, code_of(&reply)))
        }
        "socket set_role" => {
            let answer = auth.control(&json!({"v": 1, "op": "user.set_role", "args": {"user": id, "role": "member"}})).await;
            answer["error"]["code"].as_str().map(str::to_string)
        }
        "socket delete" => {
            let answer = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": id}})).await;
            answer["error"]["code"].as_str().map(str::to_string)
        }
        "raw role" => raw(auth, "UPDATE users SET role = 'member' WHERE id = ?", id).await,
        "seed reset" => {
            let email = auth.auth().user_view(id).expect("the user").email.expect("an email");
            let values = SeedUserValues {
                email,
                name: None,
                username: None,
                role: "member".to_string(),
                superuser: false,
                password: Some(Zeroizing::new("a long test password of this user".to_string())),
            };
            seed_user_reset(auth.auth(), id, values).await.err().map(|error| error.code.to_string())
        }
        _ => {
            let (service, id) = (auth.auth().clone(), id.to_string());
            ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_delete(&service, &Actor::System, &id))
                .await
                .expect("the delete ends")
                .err()
                .map(|error| error.code.to_string())
        }
    }
}

/// Raw SQL of server code (`Database::sql`, the path of JS raw SQL and of `cx.system()` raw writes) on the user `id`:
/// `None` when it passed, else the code and the message of the error.
async fn raw(auth: &TestAuth, sql: &'static str, id: &str) -> Option<String> {
    let (database, id) = (auth.database().clone(), id.to_string());
    ferrobase_spawn::spawn_blocking(move || {
        let origin = Origin { request_id: "raw".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None };
        database.sql(origin, sql, &[SqlValue::Text(id)]).err().map(|error| format!("{} {}", error.code, error.message))
    })
    .await
    .expect("the statement ends")
}

/// U7 `no_path_removes_the_last_owner` (R19): each path that takes the owner role from a user (a role change, a
/// delete) passes while another accepted owner stays, and is `last_owner` on the last one, which then keeps its role
/// and its row; the refusal writes no event.
#[tokio::test]
async fn no_path_removes_the_last_owner() {
    for what in PATHS {
        let auth = TestAuth::start(settings()).await;
        let root = auth.make_user_with(NewTestUser { role: "admin".into(), superuser: true, ..NewTestUser::default() }).await;
        let token = auth.sign_in(&root).await.access_token;
        let (first, second) = (auth.make_user("owner").await, auth.make_user("owner").await);
        assert_eq!(run_path(&auth, what, &first.id, &token).await, None, "{what}: the twin: another owner stays, so the first one goes");
        assert_ne!(state(&auth, &first.id), Some(("owner".to_string(), false)), "{what}: the first owner lost the role");
        let events = auth.events().len();
        let refused = run_path(&auth, what, &second.id, &token).await.unwrap_or_else(|| panic!("{what}: the last owner must be refused"));
        assert!(refused.contains("last_owner"), "{what}: {refused}");
        assert_eq!(state(&auth, &second.id), Some(("owner".to_string(), false)), "{what}: the last owner is as it was");
        assert_eq!(auth.events().len(), events, "{what}: a refusal writes no event");
    }
}

/// Spec 6a (plan 2026-12-22, Q3): raw SQL of server code cannot delete a user, so it cannot delete an owner either,
/// also when another accepted owner stays: `user_delete_refused`, and the owner keeps the role and the row.
#[tokio::test]
async fn raw_sql_cannot_delete_an_owner() {
    let auth = TestAuth::start(settings()).await;
    let (first, second) = (auth.make_user("owner").await, auth.make_user("owner").await);
    for owner in [&first, &second] {
        let refused = raw(&auth, "DELETE FROM users WHERE id = ?", &owner.id).await.expect("a raw delete is refused");
        assert!(refused.contains("user_delete_refused"), "{refused}");
        assert_eq!(state(&auth, &owner.id), Some(("owner".to_string(), false)));
    }
}

/// U8 `the_rule_needs_an_explicit_owner_role` (R20): with no `auth.firstRole` in the settings the rule is off: the only
/// member is disabled, its role changes and it is deleted, and the last-superuser guard stays. The twin: with
/// `auth.firstRole = member`, the only member is `last_owner`.
#[tokio::test]
async fn the_rule_needs_an_explicit_owner_role() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.roles", "member,guest")).await;
    let only = auth.make_user("member").await;
    assert_eq!(disable(&auth, &only, REASON).await, Ok(true), "the only member is disabled");
    let role = auth.control(&json!({"v": 1, "op": "user.set_role", "args": {"user": only.id, "role": "guest"}})).await;
    assert_eq!(role["ok"], true, "{role}");
    let deleted = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": only.id}})).await;
    assert_eq!(deleted["ok"], true, "{deleted}");
    let root = auth.make_superuser().await;
    let kept = auth.control(&json!({"v": 1, "op": "user.disable", "args": {"user": root.id}})).await;
    assert_eq!(kept["error"]["code"], "last_superuser", "the last-superuser guard stays: {kept}");

    let auth = TestAuth::start(SettingsPatch::default().set("auth.roles", "member,guest").set("auth.firstRole", "member")).await;
    let only = auth.make_user("member").await;
    assert_eq!(disable(&auth, &only, REASON).await, Err("last_owner".to_string()), "the twin: an explicit owner role");
}

/// U9 `an_invited_owner_does_not_count` (M9): an owner who has not accepted the invite (no password, no provider) does
/// not keep the org: the last accepted owner is `last_owner`. The twin: when the second owner accepted, the first goes.
#[tokio::test]
async fn an_invited_owner_does_not_count() {
    let auth = TestAuth::start(settings()).await;
    let accepted = auth.make_user("owner").await;
    let invited = auth.make_user_with(NewTestUser { role: "owner".into(), password: None, ..NewTestUser::default() }).await;
    assert_eq!(disable(&auth, &accepted, REASON).await, Err("last_owner".to_string()), "an invited owner does not count");
    assert!(!disabled(&auth, &accepted.id));
    assert!(!disabled(&auth, &invited.id));
    auth.make_user("owner").await;
    assert_eq!(disable(&auth, &accepted, REASON).await, Ok(true), "the twin: another accepted owner");
}

/// U12 `a_pending_owner_invite_can_go` (ruling R21): an owner who has not accepted the invite is not guarded, also when
/// no accepted owner exists: an org with only pending owner invites can delete one, give another a new role, and
/// disable the last. The twin: the last accepted owner is still `last_owner` on each of these paths.
#[tokio::test]
async fn a_pending_owner_invite_can_go() {
    let auth = TestAuth::start(settings()).await;
    let invite = || auth.make_user_with(NewTestUser { role: "owner".into(), password: None, ..NewTestUser::default() });
    let (first, second, third) = (invite().await, invite().await, invite().await);
    let deleted = auth.control(&json!({"v": 1, "op": "user.delete", "args": {"user": first.id}})).await;
    assert_eq!(deleted["ok"], true, "a pending owner invite is deleted: {deleted}");
    // The row stays in the state "deleted" (spec 6a): no role, disabled.
    assert_eq!(state(&auth, &first.id), Some((String::new(), true)));
    let role = auth.control(&json!({"v": 1, "op": "user.set_role", "args": {"user": second.id, "role": "member"}})).await;
    assert_eq!(role["ok"], true, "a pending owner invite gets another role: {role}");
    assert_eq!(disable(&auth, &third, REASON).await, Ok(true), "the last pending owner invite is disabled");

    let auth = TestAuth::start(settings()).await;
    let accepted = auth.make_user("owner").await;
    for (op, args) in [
        ("user.delete", json!({"user": accepted.id})),
        ("user.set_role", json!({"user": accepted.id, "role": "member"})),
        ("user.disable", json!({"user": accepted.id})),
    ] {
        let answer = auth.control(&json!({"v": 1, "op": op, "args": args})).await;
        assert_eq!(answer["error"]["code"], "last_owner", "the twin: the last accepted owner ({op}): {answer}");
    }
    assert_eq!(state(&auth, &accepted.id), Some(("owner".to_string(), false)), "the last accepted owner is as it was");
}

/// R43 of `root` on `id` with `body`, held after its reads while `meanwhile` (the CLI disable of `id`) runs.
async fn raced_patch(auth: &TestAuth, token: &str, id: &str, body: Value) -> Reply {
    let (reached, release) = auth.auth().hold_admin_write();
    let request = {
        let (http, path) = (auth.http().with_bearer(token), format!("/api/auth/admin/users/{id}"));
        let body = serde_json::to_vec(&body).expect("json");
        ferrobase_spawn::spawn(async move { http.send("PATCH", &path, Some("application/json"), body).await })
    };
    ferrobase_spawn::spawn_blocking(move || reached.recv()).await.expect("the wait ends").expect("the op reached its write");
    let (service, target) = (auth.auth().clone(), id.to_string());
    ferrobase_spawn::spawn_blocking(move || ferrobase_auth::ops::user_set_disabled(&service, &Actor::Cli { uid: 0 }, &target, true))
        .await
        .expect("the disable ends")
        .expect("the disable of the CLI");
    release.send(()).expect("the op waits");
    request.await.expect("the request ends")
}

fn name_of(auth: &TestAuth, id: &str) -> String {
    auth.auth().user_view(id).expect("the user").name
}

/// U10 `a_lost_race_keeps_the_other_fields` (M4): a patch of a name and a disable whose user another write disabled
/// after the first read is `conflict` (409), and the name does not change. The twin: a disable-only patch that loses
/// the same race answers 200 and changes nothing more.
#[tokio::test]
async fn a_lost_race_keeps_the_other_fields() {
    let auth = TestAuth::start(settings()).await;
    auth.make_user("owner").await;
    let root = auth.make_user_with(NewTestUser { role: "admin".into(), superuser: true, ..NewTestUser::default() }).await;
    let token = auth.sign_in(&root).await.access_token;
    let bob = auth.make_user("member").await;
    let reply = raced_patch(&auth, &token, &bob.id, json!({"name": "Robert", "disabled": true})).await;
    assert_eq!((reply.status, code_of(&reply).as_str()), (409, "conflict"), "{reply:?}");
    assert_eq!(name_of(&auth, &bob.id), "", "the name did not change");
    assert!(disabled(&auth, &bob.id));

    let carol = auth.make_user("member").await;
    let events = disable_events(&auth, &carol.id).len();
    let reply = raced_patch(&auth, &token, &carol.id, json!({"disabled": true})).await;
    assert_eq!(reply.status, 200, "the twin: a disable-only patch: {reply:?}");
    assert_eq!(disable_events(&auth, &carol.id).len(), events + 1, "one event: the disable of the CLI");
}

/// U11 `a_package_changes_no_setting_and_no_key` (M5): the package actor is `not_allowed` on `settings.set`,
/// `key.rotate`, `key.rotate_master` and the provider ops; nothing changes. The twin: the CLI passes `settings.set`.
#[tokio::test]
async fn a_package_changes_no_setting_and_no_key() {
    let auth = TestAuth::start(settings()).await;
    let a = auth.auth();
    let events = auth.events().len();
    let code = |result: Result<(), ferrobase_auth::AuthError>| result.map_err(|error| error.code);
    let set = ferrobase_auth::ops::settings_set(a, &package(), "requireMfa", json!(true)).map(|_| ());
    assert_eq!(code(set), Err("not_allowed"), "settings.set");
    assert_eq!(code(ferrobase_auth::ops::key_rotate(a, &package()).map(|_| ())), Err("not_allowed"), "key.rotate");
    assert_eq!(code(ferrobase_auth::ops::key_rotate_master(a, &package(), None).map(|_| ())), Err("not_allowed"), "key.rotate_master");
    assert_eq!(code(a.provider_remove(&package(), "github", false)), Err("not_allowed"), "provider.remove");
    assert_eq!(auth.events().len(), events, "a refusal writes no event");
    let set = ferrobase_auth::ops::settings_set(a, &Actor::Cli { uid: 0 }, "requireMfa", json!(true)).map(|_| ());
    assert_eq!(code(set), Ok(()), "the twin: the CLI sets it");
}
