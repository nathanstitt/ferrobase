//! `ops::seed_user_reset` (plan 4d, Task 6, ruling 35): the one auth op that sets a seeded user back to the values of its
//! seed. It sets email, name, role, superuser and `disabled: false`, resets the MFA, and sets the password only when the
//! stored one does not accept the seed password. No test waits on real time.
use ferrobase_auth::{
    ops::{SeedUserValues, seed_user_reset},
    test_support::{NewTestUser, SettingsPatch, TestAuth, TestUser},
};
use zeroize::Zeroizing;

const PASSWORD: &str = "seed-password";

fn tinycld() -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,admin,member,guest")
        .set("auth.managerRoles", "owner,admin")
        .set("auth.firstRole", "owner")
}

fn values(email: &str, role: &str) -> SeedUserValues {
    SeedUserValues {
        email: email.to_string(),
        name: Some("Ann".to_string()),
        username: None,
        role: role.to_string(),
        superuser: false,
        password: Some(Zeroizing::new(PASSWORD.to_string())),
    }
}

/// A user whose password is the seed password, made as a seed makes it.
async fn seeded(auth: &TestAuth, email: &str) -> TestUser {
    auth.make_user_with(NewTestUser {
        role: "member".to_string(),
        email: Some(email.to_string()),
        password: Some(PASSWORD.to_string()),
        ..NewTestUser::default()
    })
    .await
}

fn count(auth: &TestAuth, sql: &'static str, id: &str) -> i64 {
    let id = id.to_string();
    auth.database().auth_read(move |conn| conn.query_row(sql, [id], |row| row.get(0))).expect("a count")
}

fn credential_email(auth: &TestAuth, id: &str) -> Option<String> {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT email FROM _credentials WHERE user = ?1", [id], |row| row.get(0)))
        .expect("an email")
}

/// A visitor changed the email, name, role and the flags of the seeded user, and turned on MFA: one reset sets each back.
#[tokio::test]
async fn a_reset_sets_each_value_back() {
    let auth = TestAuth::start(tinycld()).await;
    let user = auth
        .make_user_with(NewTestUser {
            role: "guest".to_string(),
            email: Some("visitor@example.test".to_string()),
            password: Some(PASSWORD.to_string()),
            disabled: true,
            ..NewTestUser::default()
        })
        .await;
    auth.enrol_totp(&user.id).await;
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1", &user.id), 1);
    let reset = seed_user_reset(auth.auth(), &user.id, values("ann@example.test", "member")).await.expect("the reset");
    assert_eq!(reset.user.email.as_deref(), Some("ann@example.test"));
    assert_eq!(reset.user.name, "Ann");
    assert_eq!(reset.user.role, "member");
    assert_eq!(count(&auth, "SELECT disabled FROM users WHERE id = ?1", &user.id), 0, "enabled again");
    assert_eq!(credential_email(&auth, &user.id).as_deref(), Some("ann@example.test"), "the sign-in name follows");
    assert_eq!(count(&auth, "SELECT count(*) FROM _totp WHERE user = ?1", &user.id), 0, "the MFA is reset");
    assert!(!reset.password_set, "the stored password accepted the seed password");
}

/// The package-sessions design, R10 (fix round 1, item 4): a reset that gives a user with the demo marker a manager role,
/// the first role or the superuser flag is `demo_user_role` (409) inside the write, and the row does not change. The
/// positive control: a reset to `guest` passes.
#[tokio::test]
async fn a_reset_does_not_make_a_demo_user_a_manager() {
    let auth = TestAuth::start(tinycld()).await;
    let user = seeded(&auth, "ann@example.test").await;
    let (service, id) = (auth.auth().clone(), user.id.clone());
    let demo = ferrobase_data::PackageName::parse("demo").expect("a package name");
    ferrobase_spawn::spawn_blocking(move || service.set_demo_package(&ferrobase_auth::service::Actor::System, &id, Some(&demo)))
        .await
        .expect("the call ends")
        .expect("the marker");
    let row = |auth: &TestAuth| -> (String, bool, String) {
        let id = user.id.clone();
        auth.database()
            .auth_read(move |conn| {
                conn.query_row("SELECT role, superuser, email FROM users WHERE id = ?1", [&id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
            })
            .expect("the user row")
    };
    let before = row(&auth);
    let mut superuser = values("new@example.test", "member");
    superuser.superuser = true;
    for (name, given) in
        [("admin", values("new@example.test", "admin")), ("owner", values("new@example.test", "owner")), ("superuser", superuser)]
    {
        let refused = seed_user_reset(auth.auth(), &user.id, given).await.expect_err(name);
        assert_eq!((refused.code, refused.status), ("demo_user_role", 409), "{name}");
        assert_eq!(row(&auth), before, "{name}: the row does not change");
    }
    seed_user_reset(auth.auth(), &user.id, values("ann@example.test", "guest")).await.expect("the positive control");
    assert_eq!(row(&auth).0, "guest");
}

/// The twin: a user that already has the values changes nothing, and its sessions stay.
#[tokio::test]
async fn a_second_reset_changes_nothing() {
    let auth = TestAuth::start(tinycld()).await;
    let user = seeded(&auth, "ann@example.test").await;
    let signed = auth.sign_in(&user).await;
    let before = auth.stored_password(&user.id);
    let reset = seed_user_reset(auth.auth(), &user.id, values("ann@example.test", "member")).await.expect("the reset");
    assert!(!reset.password_set);
    assert_eq!(auth.stored_password(&user.id), before, "the hash is not written again");
    let after = auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await;
    assert_eq!(after.status, 200, "the session of an unchanged user stays: {after:?}");
}

/// A password that the stored hash does not accept is set, and the sessions of the user end.
#[tokio::test]
async fn a_changed_password_is_set_and_ends_the_sessions() {
    let auth = TestAuth::start(tinycld()).await;
    let user = auth
        .make_user_with(NewTestUser {
            email: Some("ann@example.test".to_string()),
            password: Some("a visitor chose this password".to_string()),
            ..NewTestUser::default()
        })
        .await;
    let signed = auth.sign_in(&user).await;
    let before = auth.stored_password(&user.id);
    let reset = seed_user_reset(auth.auth(), &user.id, values("ann@example.test", "member")).await.expect("the reset");
    assert!(reset.password_set);
    assert_ne!(auth.stored_password(&user.id), before);
    let after = auth.http().with_bearer(&signed.access_token).get("/api/auth/me").await;
    assert_eq!(after.status, 401, "the old session ended: {after:?}");
    let again = seed_user_reset(auth.auth(), &user.id, values("ann@example.test", "member")).await.expect("the second reset");
    assert!(!again.password_set, "the new hash accepts the seed password");
}

#[tokio::test]
async fn refusals() {
    let auth = TestAuth::start(tinycld()).await;
    let user = auth
        .make_user_with(NewTestUser {
            email: Some("ann@example.test".to_string()),
            username: Some("ann".to_string()),
            password: Some(PASSWORD.to_string()),
            ..NewTestUser::default()
        })
        .await;
    let other = ferrobase_data::test_id("nobody");
    assert_eq!(seed_user_reset(auth.auth(), &other, values("x@example.test", "member")).await.expect_err("no user").code, "not_found");
    let mut different = values("ann@example.test", "member");
    different.username = Some("annie".to_string());
    assert_eq!(seed_user_reset(auth.auth(), &user.id, different).await.expect_err("another username").code, "conflict");
    let mut weak = values("ann@example.test", "member");
    weak.password = Some(Zeroizing::new("password".to_string()));
    assert_eq!(seed_user_reset(auth.auth(), &user.id, weak).await.expect_err("a weak password").code, "weak_password");
    assert_eq!(
        seed_user_reset(auth.auth(), &user.id, values("not an email", "member")).await.expect_err("bad email").code,
        "invalid_email"
    );
    let mut taken = values("ann@example.test", "member");
    let bob = seeded(&auth, "bob@example.test").await;
    taken.email = "bob@example.test".to_string();
    assert_eq!(seed_user_reset(auth.auth(), &user.id, taken).await.expect_err("an address in use").code, "conflict");
    assert_eq!(auth.auth().user_view(&bob.id).expect("bob").email.as_deref(), Some("bob@example.test"));
    let same = values("ann@example.test", "member");
    seed_user_reset(auth.auth(), &user.id, same).await.expect("no username keeps the username");
}

/// The `Debug` text of the values shows no password.
#[test]
fn debug_shows_no_password() {
    let text = format!("{:?}", values("ann@example.test", "member"));
    assert!(!text.contains(PASSWORD), "{text}");
    assert!(text.contains("ann@example.test"));
}
