//! The push devices (part 1e-7, Task 6): the private table `_push_devices` and the functions of `Auth` that use it.
//! Time moves on the `TestClock` only. The ids are random by design: a test checks their form and that two differ.
use std::{collections::BTreeSet, io::Write as _, os::unix::fs::OpenOptionsExt as _, time::Duration};

use ferrobase_auth::{
    AuthError,
    push_devices::{Disable, NewPushDevice, PushDeviceView, PushTargets},
    test_support::{SettingsPatch, TestAuth},
};
use ferrobase_data::Clock as _;
use zeroize::Zeroizing;

const SECOND: Duration = Duration::from_secs(1);

/// The iOS token of the tests: 64 lower-case hex characters.
fn t1() -> String {
    "ab".repeat(32)
}

fn ios(token: &str, environment: &str) -> NewPushDevice {
    NewPushDevice { platform: "ios".into(), token: token.into(), bundle: "org.example.app".into(), environment: environment.into() }
}

fn android(token: &str) -> NewPushDevice {
    NewPushDevice { platform: "android".into(), token: token.into(), bundle: "org.example.app".into(), environment: "production".into() }
}

/// The number of rows of `_push_devices`.
fn rows(auth: &TestAuth) -> i64 {
    auth.database().auth_read(|conn| conn.query_row("SELECT count(*) FROM _push_devices", [], |r| r.get(0))).expect("count")
}

/// The number of rows of `user`.
fn rows_of(auth: &TestAuth, user: &str) -> i64 {
    let user = user.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM _push_devices WHERE user = ?1", [user], |r| r.get(0)))
        .expect("count")
}

/// The tokens of the live devices of `user`.
fn tokens(auth: &TestAuth, user: &str) -> BTreeSet<String> {
    let users = [user.to_string()];
    let rows = auth.auth().push_targets(PushTargets::Users(&users), 100).expect("targets");
    rows.iter().map(|row| row.token.to_string()).collect()
}

fn view(auth: &TestAuth, user: &str, id: &str) -> PushDeviceView {
    auth.auth().push_devices(user).expect("list").into_iter().find(|view| view.id == id).expect("the device")
}

fn refusal(result: Result<PushDeviceView, AuthError>, field: &str, values: &[&str]) {
    let error = result.expect_err(field);
    assert_eq!((error.code, error.status), ("invalid_request", 400), "{field}: {error}");
    assert!(error.message.contains(field), "{field}: {}", error.message);
    for value in values {
        assert!(!error.message.contains(value), "{field}: the message holds a value of the request");
    }
}

/// D1: a registration, the list, no token in an answer, and the remove.
#[tokio::test]
async fn register_list_and_remove() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let a = auth.make_user("member").await;
    let now = auth.clock().now_ms();
    let made = auth.register_device(&a.id, ios(&t1(), "sandbox"), None).expect("register");
    assert_eq!(made.id.len(), 26);
    assert_eq!((made.platform.as_str(), made.environment.as_str()), ("ios", "sandbox"));
    assert_eq!((made.created_at, made.last_seen_at), (now, now));
    assert_eq!((made.disabled_at, made.disabled_reason.clone()), (None, None));
    let listed = auth.auth().push_devices(&a.id).expect("list");
    assert_eq!(listed, vec![made.clone()]);
    let json = serde_json::to_string(&listed).expect("json");
    assert!(json.contains("createdAt") && json.contains("lastSeenAt"), "{json}");
    assert!(!json.contains("abab") && !format!("{made:?}").contains("abab"), "no token in an answer: {json}");
    assert!(auth.auth().push_device_remove(Some(&a.id), &made.id).expect("remove"));
    assert!(!auth.auth().push_device_remove(Some(&a.id), &made.id).expect("remove again"));
    assert!(auth.auth().push_devices(&a.id).expect("list").is_empty());
}

/// D2: the same user and token keep the row.
#[tokio::test]
async fn the_same_token_keeps_its_row() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let a = auth.make_user("member").await;
    let first = auth.register_device(&a.id, ios(&t1(), "sandbox"), None).expect("register");
    auth.clock().advance(SECOND);
    let second = auth.register_device(&a.id, ios(&t1(), "production"), None).expect("again");
    assert_eq!(second.id, first.id);
    assert_eq!(second.created_at, first.created_at);
    assert_eq!(second.last_seen_at, first.last_seen_at + 1000);
    assert_eq!(second.environment, "production");
    assert_eq!(rows(&auth), 1);
}

/// D3: a token that another user registers moves with a new id.
#[tokio::test]
async fn a_token_moves_with_a_new_id() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (a, b) = (auth.make_user("member").await, auth.make_user("member").await);
    let old = auth.register_device(&a.id, ios(&t1(), "production"), None).expect("A");
    let new = auth.register_device(&b.id, ios(&t1(), "production"), None).expect("B");
    assert_ne!(new.id, old.id);
    assert!(auth.auth().push_devices(&a.id).expect("list").is_empty());
    assert!(!auth.auth().push_device_remove(Some(&a.id), &old.id).expect("A removes the old id"));
    assert!(!auth.auth().push_device_remove(Some(&b.id), &old.id).expect("B removes the old id"));
    assert!(tokens(&auth, &a.id).is_empty());
    let rows = auth.auth().push_targets(PushTargets::Users(std::slice::from_ref(&b.id)), 10).expect("targets");
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].id.as_str(), rows[0].user.as_str(), rows[0].token.as_str()), (new.id.as_str(), b.id.as_str(), t1().as_str()));
    assert_eq!(view(&auth, &b.id, &new.id).id, new.id);
}

/// D4: the 21st device of a user pushes out the oldest.
#[tokio::test]
async fn the_21st_device_pushes_out_the_oldest() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (a, b) = (auth.make_user("member").await, auth.make_user("member").await);
    // The rows of B are older than each row of A: a global "oldest" would take one of them.
    auth.register_device(&b.id, android("other-0"), None).expect("B one");
    auth.register_device(&b.id, android("other-1"), None).expect("B two");
    auth.clock().advance(SECOND);
    for n in 0..20 {
        auth.register_device(&a.id, android(&format!("tok-{n}")), None).expect("register");
        auth.clock().advance(SECOND);
    }
    assert_eq!(rows_of(&auth, &a.id), 20);
    auth.register_device(&a.id, android("tok-20"), None).expect("the 21st");
    assert_eq!(rows_of(&auth, &a.id), 20);
    assert_eq!(tokens(&auth, &b.id), BTreeSet::from(["other-0".to_string(), "other-1".to_string()]), "the rows of another user stay");
    let kept = tokens(&auth, &a.id);
    assert!(!kept.contains("tok-0"), "the oldest is gone");
    assert!(kept.contains("tok-1") && kept.contains("tok-20"));
    // The twin: a re-registration at the cap adds nothing and pushes nothing out.
    auth.register_device(&a.id, android("tok-1"), None).expect("again");
    assert_eq!(tokens(&auth, &a.id), kept);
}

/// D5: each check, in order, with a message that names the field and holds no value.
#[tokio::test]
async fn the_checks() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let a = auth.make_user("member").await;
    let register = |device: NewPushDevice, topic: Option<&str>| auth.register_device(&a.id, device, topic);
    let with = |platform: &str, token: &str, bundle: &str, environment: &str| NewPushDevice {
        platform: platform.into(),
        token: token.into(),
        bundle: bundle.into(),
        environment: environment.into(),
    };
    refusal(register(with("web", &t1(), "org.example.app", "production"), None), "platform", &["web"]);
    refusal(register(with("ios", &t1(), "org.example.app", "staging"), None), "environment", &["staging"]);
    refusal(register(with("android", "tok-1", "org.example.app", "sandbox"), None), "environment", &["sandbox"]);
    refusal(register(with("ios", &t1(), "../x", "production"), None), "bundle", &["../x"]);
    let long_bundle = "a".repeat(156);
    refusal(register(with("ios", &t1(), &long_bundle, "production"), None), "bundle", &[&long_bundle]);
    let hex63 = "a".repeat(63);
    refusal(register(ios(&hex63, "production"), None), "token", &[&hex63]);
    let hex201 = "a".repeat(201);
    refusal(register(ios(&hex201, "production"), None), "token", &[&hex201]);
    let not_hex = format!("{}g", "a".repeat(63));
    refusal(register(ios(&not_hex, "production"), None), "token", &[&not_hex]);
    refusal(register(android("tok 1"), None), "token", &["tok 1"]);
    let long_token = "a".repeat(1025);
    refusal(register(android(&long_token), None), "token", &[&long_token]);
    refusal(register(android(""), None), "token", &[]);
    refusal(register(with("ios", &t1(), "org.other", "production"), Some("org.example.app")), "bundle", &["org.other", "org.example.app"]);
    // The order of the checks: platform, environment, bundle, token.
    refusal(register(with("web", "!", "../x", "staging"), None), "platform", &[]);
    refusal(register(with("ios", "!", "../x", "staging"), None), "environment", &[]);
    refusal(register(with("ios", "!", "../x", "production"), None), "bundle", &[]);
    assert_eq!(rows(&auth), 0, "a refusal writes nothing");
    // The twins: the limit lengths pass.
    for device in [
        with("ios", &"a".repeat(64), &format!("a{}", "b".repeat(154)), "production"),
        with("ios", &"a".repeat(200), "org.example.app", "sandbox"),
        android("a"),
        android(&"a".repeat(1024)),
        android("A_b:c-9"),
    ] {
        register(device, None).expect("a limit passes");
    }
    // The twin of the topic: the same bundle passes, and the topic binds iOS only.
    register(with("ios", &t1(), "org.example.app", "production"), Some("org.example.app")).expect("the topic");
    register(with("android", "tok-9", "org.other", "production"), Some("org.example.app")).expect("android has no topic");
}

/// D10: a token is stored in lower case; the two cases are one device.
#[tokio::test]
async fn an_upper_case_ios_token_is_stored_in_lower_case() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (a, b) = (auth.make_user("member").await, auth.make_user("member").await);
    let upper = "AB".repeat(32);
    let first = auth.register_device(&a.id, ios(&upper, "production"), None).expect("upper");
    assert_eq!(tokens(&auth, &a.id), BTreeSet::from([t1()]));
    let second = auth.register_device(&a.id, ios(&t1(), "production"), None).expect("lower");
    assert_eq!(second.id, first.id, "the two cases are one device");
    assert_eq!(rows(&auth), 1);
    let moved = auth.register_device(&b.id, ios(&upper, "production"), None).expect("moved by the other case");
    assert_ne!(moved.id, first.id);
    assert!(tokens(&auth, &a.id).is_empty());
    assert_eq!(tokens(&auth, &b.id), BTreeSet::from([t1()]));
    // An Android token keeps its case: the two are two devices.
    auth.register_device(&a.id, android("Tok"), None).expect("android");
    auth.register_device(&a.id, android("tok"), None).expect("android");
    assert_eq!(rows_of(&auth, &a.id), 2);
}

/// D6: a disabled device and a disabled user get nothing.
#[tokio::test]
async fn targets_skip_disabled_devices_and_users() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let a = auth.make_user("member").await;
    let first = auth.register_device(&a.id, ios(&t1(), "production"), None).expect("one");
    let second = auth.register_device(&a.id, android("tok-1"), None).expect("two");
    let users = [a.id.clone()];
    assert_eq!(auth.auth().push_targets(PushTargets::Users(&users), 10).expect("targets").len(), 2);
    assert_eq!(auth.auth().push_targets(PushTargets::Users(&users), 1).expect("limit").len(), 1);
    let by_id = auth.auth().push_targets(PushTargets::Users(&users), 10).expect("targets");
    assert!(by_id.windows(2).all(|pair| pair[0].id < pair[1].id), "by id");
    auth.clock().advance(SECOND);
    let now = auth.clock().now_ms();
    let one = Disable { id: first.id.clone(), token: Zeroizing::new(t1()), reason: "bad_token" };
    assert_eq!(auth.auth().push_disable(now, &[one]).expect("disable").len(), 1);
    let live = auth.auth().push_targets(PushTargets::Users(&users), 10).expect("targets");
    assert_eq!(live.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec![second.id.as_str()]);
    assert!(auth.auth().push_targets(PushTargets::Devices(std::slice::from_ref(&first.id)), 10).expect("by id").is_empty());
    assert_eq!(auth.auth().push_targets(PushTargets::Devices(std::slice::from_ref(&second.id)), 10).expect("by id").len(), 1);
    // An unknown user and an unknown device add nothing.
    let unknown = ["01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string()];
    assert!(auth.auth().push_targets(PushTargets::Users(&unknown), 10).expect("unknown").is_empty());
    assert!(auth.auth().push_targets(PushTargets::Devices(&unknown), 10).expect("unknown").is_empty());
    // A disabled user: a superuser write of the table `users`.
    let user = a.id.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET disabled = 1 WHERE id = ?1", [user])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("disable the user");
    assert!(auth.auth().push_targets(PushTargets::Users(&users), 10).expect("targets").is_empty());
    assert!(auth.auth().push_targets(PushTargets::Devices(std::slice::from_ref(&second.id)), 10).expect("by id").is_empty());
}

/// D7: a disable does not undo a registration that came after the start of the send.
#[tokio::test]
async fn a_disable_does_not_undo_a_new_registration() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let a = auth.make_user("member").await;
    let device = auth.register_device(&a.id, ios(&t1(), "production"), None).expect("register");
    let started = auth.clock().now_ms();
    auth.clock().advance(SECOND);
    auth.register_device(&a.id, ios(&t1(), "production"), None).expect("again");
    let disable = |token: &str| Disable { id: device.id.clone(), token: Zeroizing::new(token.to_string()), reason: "unregistered" };
    assert_eq!(auth.auth().push_disable(started, &[disable(&t1())]).expect("disable").len(), 0);
    assert_eq!(view(&auth, &a.id, &device.id).disabled_at, None, "the row is live");
    // The twin: with no registration after the start, it is disabled; another token disables nothing.
    auth.clock().advance(SECOND);
    let later = auth.clock().now_ms();
    assert_eq!(auth.auth().push_disable(later, &[disable(&"cd".repeat(32))]).expect("another token").len(), 0);
    assert_eq!(auth.auth().push_disable(later, &[disable(&t1())]).expect("disable").len(), 1);
    let after = view(&auth, &a.id, &device.id);
    assert_eq!((after.disabled_at, after.disabled_reason.as_deref()), (Some(later), Some("unregistered")));
    assert_eq!(auth.auth().push_disable(later, &[disable(&t1())]).expect("twice").len(), 0, "a disabled row is not disabled again");
}

/// D7b: a registration in the same millisecond as the start of the send is not undone; the twin: one millisecond before
/// the start it is disabled.
#[tokio::test]
async fn a_disable_does_not_undo_a_registration_of_the_same_millisecond() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let a = auth.make_user("member").await;
    let device = auth.register_device(&a.id, ios(&t1(), "production"), None).expect("register");
    let started = auth.clock().now_ms();
    auth.register_device(&a.id, ios(&t1(), "production"), None).expect("again");
    let disable = Disable { id: device.id.clone(), token: Zeroizing::new(t1()), reason: "unregistered" };
    assert_eq!(auth.auth().push_disable(started, std::slice::from_ref(&disable)).expect("disable").len(), 0);
    assert_eq!(view(&auth, &a.id, &device.id).disabled_at, None, "the row is live");
    assert_eq!(auth.auth().push_disable(started + 1, &[disable]).expect("twin").len(), 1);
}

/// D8: a registration clears a disable.
#[tokio::test]
async fn a_registration_clears_a_disable() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let a = auth.make_user("member").await;
    let device = auth.register_device(&a.id, ios(&t1(), "production"), None).expect("register");
    auth.clock().advance(SECOND);
    let now = auth.clock().now_ms();
    let disable = Disable { id: device.id.clone(), token: Zeroizing::new(t1()), reason: "bad_token" };
    assert_eq!(auth.auth().push_disable(now, &[disable]).expect("disable").len(), 1);
    assert!(view(&auth, &a.id, &device.id).disabled_at.is_some());
    auth.register_device(&a.id, ios(&t1(), "production"), None).expect("again");
    let after = view(&auth, &a.id, &device.id);
    assert_eq!((after.disabled_at, after.disabled_reason), (None, None));
    assert_eq!(auth.auth().push_targets(PushTargets::Users(std::slice::from_ref(&a.id)), 10).expect("targets").len(), 1);
}

/// D9 and spec 6a: the delete of a user (the state "deleted", through the trigger `users_auth_change_deleted`) removes
/// its devices, and no device of the user is a push target. Another user keeps its device.
#[tokio::test]
async fn a_deleted_user_loses_the_devices() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (a, b) = (auth.make_user("member").await, auth.make_user("member").await);
    auth.register_device(&a.id, ios(&t1(), "production"), None).expect("A one");
    auth.register_device(&a.id, android("tok-1"), None).expect("A two");
    auth.register_device(&b.id, android("tok-2"), None).expect("B");
    assert_eq!((rows_of(&auth, &a.id), rows_of(&auth, &b.id)), (2, 1));
    let cli = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    ferrobase_auth::ops::user_delete(auth.auth(), &cli, &a.id).expect("delete the user");
    assert_eq!((rows_of(&auth, &a.id), rows_of(&auth, &b.id)), (0, 1));
    assert!(auth.auth().push_targets(PushTargets::Users(std::slice::from_ref(&a.id)), 10).expect("targets").is_empty());
    assert_eq!(auth.auth().push_targets(PushTargets::Users(std::slice::from_ref(&b.id)), 10).expect("targets").len(), 1);
}

/// A sign-out everywhere (R5) and the sign-out of a user by a manager (R47) delete the devices of the user in the same
/// transaction: a phone that an intruder registered gets no more titles. Another user keeps its devices.
#[tokio::test]
async fn signing_out_everywhere_deletes_the_devices() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (a, b, c) = (auth.make_user("member").await, auth.make_user("member").await, auth.make_user("member").await);
    for (number, user) in [&a, &b, &c].into_iter().enumerate() {
        auth.register_device(&user.id, android(&format!("tok-{number}")), None).expect("a device");
        auth.register_device(&user.id, ios(&format!("{number:064x}"), "production"), None).expect("a device");
    }
    assert_eq!((rows_of(&auth, &a.id), rows_of(&auth, &b.id), rows_of(&auth, &c.id)), (2, 2, 2));

    let signed = auth.sign_in(&a).await;
    let out = auth.http().with_bearer(&signed.access_token).post("/api/auth/sign-out-all", &serde_json::json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_eq!((rows_of(&auth, &a.id), rows_of(&auth, &b.id), rows_of(&auth, &c.id)), (0, 2, 2));

    let cli = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    ferrobase_auth::ops::user_end_sessions(auth.auth(), &cli, &b.id).expect("a manager signs the user out");
    assert_eq!((rows_of(&auth, &b.id), rows_of(&auth, &c.id)), (0, 2));
}

/// The operator password set and the MFA reset take an account back, as a reset does: they delete the user's devices and no
/// other user's.
#[tokio::test]
async fn account_recovery_by_an_operator_deletes_the_devices() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (a, b, c) = (auth.make_user("member").await, auth.make_user("member").await, auth.make_user("member").await);
    for (number, user) in [&a, &b, &c].into_iter().enumerate() {
        auth.register_device(&user.id, android(&format!("tok-{number}")), None).expect("a device");
    }
    let cli = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    ferrobase_auth::ops::user_set_password(auth.auth(), &cli, &a.id, "a new long password of the user").await.expect("a password");
    assert_eq!((rows_of(&auth, &a.id), rows_of(&auth, &b.id), rows_of(&auth, &c.id)), (0, 1, 1));
    ferrobase_auth::ops::user_reset_mfa(auth.auth(), &cli, &b.id).expect("an MFA reset");
    assert_eq!((rows_of(&auth, &b.id), rows_of(&auth, &c.id)), (0, 1));
}

/// The secrets reset of a stopped server ends each session: each device goes with them.
#[tokio::test]
async fn a_secrets_reset_removes_the_devices() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let a = auth.make_user("member").await;
    auth.register_device(&a.id, android("tok-1"), None).expect("a device");
    assert_eq!(rows(&auth), 1);
    let stopped = auth.stop().await;
    let key = stopped.data_dir().join("secret.key");
    std::fs::remove_file(&key).expect("the old key file goes");
    {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&key).expect("the key file");
        file.write_all(&[3_u8; 32]).expect("another key: the key is lost");
    }
    let (db, clock) = stopped.open_database();
    ferrobase_auth::ops::reset_secrets(stopped.data_dir(), &db, &clock, &[]).expect("the reset");
    let left: i64 = db.auth_read(|conn| conn.query_row("SELECT count(*) FROM _push_devices", [], |r| r.get(0))).expect("the count");
    assert_eq!(left, 0);
}

/// The hand-written `Debug` of the input and the rows holds no token.
#[tokio::test]
async fn debug_texts_hold_no_token() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let a = auth.make_user("member").await;
    let device = ios(&t1(), "production");
    let shown = format!("{device:?}");
    assert!(shown.contains("NewPushDevice") && !shown.contains("abab"), "{shown}");
    let registered = auth.register_device(&a.id, device, None).expect("register");
    let rows = auth.auth().push_targets(PushTargets::Users(std::slice::from_ref(&a.id)), 10).expect("targets");
    assert_eq!(rows.len(), 1);
    let shown = format!("{:?}", rows[0]);
    assert!(shown.contains(&registered.id) && !shown.contains("abab"), "{shown}");
    let disable = Disable { id: registered.id, token: Zeroizing::new(t1()), reason: "bad_token" };
    let shown = format!("{disable:?}");
    assert!(shown.contains("Disable") && !shown.contains("abab"), "{shown}");
}

/// The operator removes a row of any user; a user removes its own only.
#[tokio::test]
async fn the_operator_removes_any_row() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (a, b) = (auth.make_user("member").await, auth.make_user("member").await);
    let device = auth.register_device(&a.id, android("tok-1"), None).expect("register");
    assert!(!auth.auth().push_device_remove(Some(&b.id), &device.id).expect("another user"));
    assert_eq!(rows(&auth), 1);
    assert!(auth.auth().push_device_remove(None, &device.id).expect("operator"));
    assert_eq!(rows(&auth), 0);
}
