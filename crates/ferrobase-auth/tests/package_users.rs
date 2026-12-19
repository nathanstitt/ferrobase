//! The users handle of a Rust package (plan mail-1b, Task 4; spec 8.4): a package disables a user with a reason, never
//! the last enabled user of the owner role (`auth.firstRole`), and lists the enabled managers (`auth.managerRoles`).
//! The package actor (`Actor::Package`) passes the act `Disable` only. The tests call the auth layer directly with the
//! actor `package:fbtest` (controller ruling R4: `ferrobase-auth` cannot depend on `ferrobase-packages`).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. A refused call changes nothing: no row, no event.
use ferrobase_auth::{
    Actor,
    manage::Act,
    test_support::{SettingsPatch, TestAuth, TestEvent, TestUser},
};
use serde_json::json;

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
        let refused = auth.auth().permit(&package(), &bob.id, act).map_err(|error| error.code);
        assert_eq!(refused, Err("not_allowed"), "{act:?}");
    }
    assert_eq!(auth.auth().permit(&package(), &bob.id, Act::Disable).map_err(|error| error.code), Ok(()), "the twin: Disable passes");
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

/// U6 `a_reason_is_checked`: a reason is 1 to 200 characters with no control character; a refused reason changes
/// nothing. The twin: 200 characters pass.
#[tokio::test]
async fn a_reason_is_checked() {
    let auth = TestAuth::start(settings()).await;
    auth.make_user("owner").await;
    let bob = auth.make_user("member").await;
    let events = auth.events().len();
    for (what, reason) in [("empty", String::new()), ("201 characters", "é".repeat(201)), ("a line break", "a\nb".to_string())] {
        assert_eq!(disable(&auth, &bob, &reason).await, Err("invalid_request".to_string()), "{what}");
    }
    assert!(!disabled(&auth, &bob.id), "a refused reason changes nothing");
    assert_eq!(auth.events().len(), events, "and writes no event");
    let longest = "é".repeat(200);
    assert_eq!(disable(&auth, &bob, &longest).await, Ok(true), "200 characters pass");
    assert_eq!(disable_events(&auth, &bob.id)[0].detail, json!({"reason": longest}));
}
