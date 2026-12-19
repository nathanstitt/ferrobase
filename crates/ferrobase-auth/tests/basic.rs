//! The Basic verify handle (the spec of the DAV package, section 8.1; plan dav-1a, Task 4): `Auth::verify_basic` with
//! an app password or the account password, the throttle of class A, the hash queue, the rules of the second factor,
//! the events and `last_used`. No test waits on real time: the server's clock is a `TestClock` that only the test
//! moves, a held hash is a gate of the hasher that the test opens, and a test waits on a channel or on the count of
//! calls that the queue let in. `HANG_GUARD` bounds a wait only on a failure path.
use std::{
    net::IpAddr,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use ferrobase_auth::{
    app_passwords::{BasicProtocol, normal_text},
    basic::{BasicMethod, BasicRefusal, VerifiedUser},
    test_support::{NewTestUser, SettingsPatch, TestAuth, TestEvent, TestUser},
};
use ferrobase_data::{Clock as _, SessionKindValue};
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use rusqlite::OptionalExtension as _;
use serde_json::{Value, json};

/// A password that no user of these tests has.
const WRONG: &str = "a wrong password that no user has";

/// A text in the form of an app password that the server did not make.
const OTHER_APP_PASSWORD: &str = "abcd-efgh-jkmn-pqrs-tuvw";

/// One hour in milliseconds.
const HOUR_MS: u64 = 60 * 60 * 1000;

/// The log lines of this test binary: one subscriber for the whole process, so that the lines of the blocking threads
/// are in it too.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn log_lines() -> &'static Lines {
    static LINES: OnceLock<Lines> = OnceLock::new();
    LINES.get_or_init(|| {
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::TRACE)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one subscriber for the process");
        lines
    })
}

/// The address `198.51.100.<last>`.
fn ip(last: u8) -> IpAddr {
    IpAddr::from([198, 51, 100, last])
}

/// `verify_basic` for the protocol `dav`, and the count of hashes that it ran.
async fn counted(auth: &TestAuth, name: &str, password: &str, peer: IpAddr) -> (Result<VerifiedUser, BasicRefusal>, u64) {
    counted_for(auth, name, password, BasicProtocol::Dav, peer).await
}

/// `verify_basic` for `protocol`, and the count of hashes that it ran.
async fn counted_for(
    auth: &TestAuth,
    name: &str,
    password: &str,
    protocol: BasicProtocol,
    peer: IpAddr,
) -> (Result<VerifiedUser, BasicRefusal>, u64) {
    let before = auth.auth().hasher().hashes_run();
    let result = auth.auth().verify_basic(name, password, protocol, peer).await;
    (result, auth.auth().hasher().hashes_run() - before)
}

/// The id and the text of a new app password of `user` (R54, with a new session of the user). `scopes` is the body
/// field; `None` leaves it out.
async fn app_password(auth: &TestAuth, user: &TestUser, scopes: Option<&[&str]>) -> (String, String) {
    let signed = auth.sign_in(user).await;
    let mut body = json!({"name": "a phone"});
    if let Some(scopes) = scopes {
        body["scopes"] = json!(scopes);
    }
    let reply = auth.http().with_bearer(&signed.access_token).post("/api/auth/app-passwords", &body).await;
    assert_eq!(reply.status, 200, "R54 answers 200 (status {})", reply.status);
    let answer = reply.json();
    let text = |field: &str| answer[field].as_str().unwrap_or_else(|| panic!("the answer of R54 has no {field}")).to_string();
    (text("id"), text("password"))
}

/// The upper-case form of an app password with no `-`: a person types it so on a phone.
fn typed(password: &str) -> String {
    password.chars().filter(|character| *character != '-').map(|character| character.to_ascii_uppercase()).collect()
}

/// Sets the org setting `requireMfa` through the control socket.
async fn require_mfa(auth: &TestAuth, on: bool) {
    let set = auth.control(&json!({"v": 1, "op": "settings.set", "args": {"key": "requireMfa", "value": on}})).await;
    assert_eq!(set["ok"], true, "{set}");
}

/// The events of the name `event`.
fn events_named(auth: &TestAuth, event: &str) -> Vec<TestEvent> {
    auth.events().into_iter().filter(|row| row.event == event).collect()
}

/// The `last_used` of the collection row `id` of `app_passwords`.
fn last_used(auth: &TestAuth, id: &str) -> Option<i64> {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT last_used FROM app_passwords WHERE id = ?1", [id], |row| row.get(0)).optional())
        .expect("the read")
        .flatten()
}

/// The users of the refusals of Q1 and B4.
struct Cast {
    /// A member with a password, no TOTP.
    member: TestUser,
    /// A member with a confirmed TOTP.
    totp: TestUser,
    /// A disabled member.
    disabled: TestUser,
    /// An invited member: no password.
    invited: TestUser,
    /// A member for the case of `requireMfa`.
    plain: TestUser,
}

async fn cast(auth: &TestAuth) -> Cast {
    let member = auth.make_user("member").await;
    let totp = auth.make_user("member").await;
    auth.enrol_totp(&totp.id).await;
    let disabled = auth.make_user_with(NewTestUser { disabled: true, ..NewTestUser::default() }).await;
    let invited = auth.make_user_with(NewTestUser { password: None, ..NewTestUser::default() }).await;
    let plain = auth.make_user("member").await;
    Cast { member, totp, disabled, invited, plain }
}

/// The refusals of Q1 for a known user, with the reason of ruling 17, in their order. The last one needs `requireMfa`.
fn refusals(cast: &Cast) -> Vec<(&'static str, String, String)> {
    vec![
        ("wrong_password", cast.member.email.clone(), WRONG.to_string()),
        ("second_factor", cast.totp.email.clone(), cast.totp.password.clone()),
        ("user_disabled", cast.disabled.email.clone(), cast.disabled.password.clone()),
        ("no_password", cast.invited.email.clone(), WRONG.to_string()),
        ("mfa_required", cast.plain.email.clone(), cast.plain.password.clone()),
    ]
}

/// Q1 (fact B2): each refusal runs exactly one hash: an unknown name, a wrong password, a user with a confirmed TOTP
/// and the right password, `requireMfa` on and the right password, a disabled user and the right password, an invited
/// user with no password. The twin: the right password of a member passes with one hash.
#[tokio::test]
async fn each_refusal_runs_one_hash() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let cast = cast(&auth).await;
    let (unknown, hashes) = counted(&auth, "nobody@example.test", WRONG, ip(1)).await;
    assert_eq!((unknown, hashes), (Err(BasicRefusal::Invalid), 1), "an unknown name");
    for (reason, name, password) in refusals(&cast) {
        if reason == "mfa_required" {
            require_mfa(&auth, true).await;
        }
        let (result, hashes) = counted(&auth, &name, &password, ip(1)).await;
        assert_eq!((result, hashes), (Err(BasicRefusal::Invalid), 1), "{reason}");
    }
    require_mfa(&auth, false).await;
    let (passed, hashes) = counted(&auth, &cast.member.email, &cast.member.password, ip(1)).await;
    assert_eq!(passed.map(|verified| verified.method), Ok(BasicMethod::Password), "the twin");
    assert_eq!(hashes, 1, "the twin runs one hash");
}

/// B1: the right app password, as R54 gave it and as a person types it (upper case, no `-`), passes with no hash, with
/// the user's role. For a protocol that is not in its scopes it is refused with no hash (`wrong_scope`).
#[tokio::test]
async fn an_app_password_passes_with_no_hash() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let alice = auth.make_user("admin").await;
    let (id, password) = app_password(&auth, &alice, Some(&["dav"])).await;
    for text in [password.clone(), typed(&password)] {
        let (result, hashes) = counted(&auth, &alice.email, &text, ip(1)).await;
        let verified = result.unwrap_or_else(|refusal| panic!("the app password passes: {refusal:?}"));
        assert_eq!(verified.method, BasicMethod::AppPassword { id: id.clone() });
        assert_eq!((verified.id.as_str(), verified.role.as_str(), verified.protocol), (alice.id.as_str(), "admin", BasicProtocol::Dav));
        assert_eq!(hashes, 0, "an app password runs no hash");
    }
    let (result, hashes) = counted_for(&auth, &alice.email, &password, BasicProtocol::Mail, ip(1)).await;
    assert_eq!((result, hashes), (Err(BasicRefusal::Invalid), 0), "mail is not in the scopes");
    let reasons: Vec<Value> = events_named(&auth, "sign_in.failed").iter().map(|row| row.detail["reason"].clone()).collect();
    assert_eq!(reasons, [json!("wrong_scope")]);
}

/// B2: a member with no TOTP, with `requireMfa` off, passes with the account password; after a TOTP enrolment the same
/// password is refused.
#[tokio::test]
async fn the_account_password_passes_only_with_no_second_factor() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    let (passed, _) = counted(&auth, &member.email, &member.password, ip(1)).await;
    let verified = passed.unwrap_or_else(|refusal| panic!("the account password passes: {refusal:?}"));
    assert_eq!((verified.method, verified.role.as_str()), (BasicMethod::Password, "member"));
    auth.enrol_totp(&member.id).await;
    let (refused, hashes) = counted(&auth, &member.email, &member.password, ip(1)).await;
    assert_eq!((refused, hashes), (Err(BasicRefusal::Invalid), 1), "a user with a second factor");
}

/// B3: with `accountFailures` 5, 5 wrong passwords are `Invalid` and the 6th is `Throttled` with no hash (the name
/// counter); with `addressFailures` 7, the 8th failure of one address is `Throttled` for each name (the address
/// counter). After the window a right password passes, and it clears the counter of the name: 5 more failures of the
/// name are `Invalid`, the 6th is `Throttled`.
#[tokio::test]
async fn the_throttle_counts_and_blocks() {
    let patch = SettingsPatch::default().set("auth.throttle.accountFailures", "5").set("auth.throttle.addressFailures", "7");
    let auth = TestAuth::start(patch).await;
    let (x, y) = (auth.make_user("member").await, auth.make_user("member").await);
    for n in 0..5 {
        assert_eq!(counted(&auth, &x.email, WRONG, ip(1)).await.0, Err(BasicRefusal::Invalid), "failure {n} of x");
    }
    let (sixth, hashes) = counted(&auth, &x.email, &x.password, ip(2)).await;
    assert!(matches!(sixth, Err(BasicRefusal::Throttled { retry_after }) if retry_after > 0), "the 6th of x: {sixth:?}");
    assert_eq!(hashes, 0, "a throttled call runs no hash");
    // Address 1 has 5 failures; 2 more of y make 7.
    for n in 0..2 {
        assert_eq!(counted(&auth, &y.email, WRONG, ip(1)).await.0, Err(BasicRefusal::Invalid), "failure {n} of y");
    }
    let (blocked, hashes) = counted(&auth, &y.email, &y.password, ip(1)).await;
    assert!(matches!(blocked, Err(BasicRefusal::Throttled { retry_after }) if retry_after > 0), "address 1: {blocked:?}");
    assert_eq!(hashes, 0);
    assert!(counted(&auth, &y.email, &y.password, ip(3)).await.0.is_ok(), "the twin: y from another address");
    // After the window (15 minutes) the counters of x and of address 1 are empty.
    auth.clock().advance(Duration::from_secs(15 * 60 + 1));
    assert!(counted(&auth, &x.email, &x.password, ip(1)).await.0.is_ok(), "x after the window");
    for n in 0..4 {
        assert_eq!(counted(&auth, &x.email, WRONG, ip(4)).await.0, Err(BasicRefusal::Invalid), "failure {n} before the clear");
    }
    assert!(counted(&auth, &x.email, &x.password, ip(4)).await.0.is_ok(), "the right password clears the name counter");
    for n in 0..5 {
        assert_eq!(counted(&auth, &x.email, WRONG, ip(5)).await.0, Err(BasicRefusal::Invalid), "failure {n} after the clear");
    }
    let (sixth, _) = counted(&auth, &x.email, WRONG, ip(5)).await;
    assert!(matches!(sixth, Err(BasicRefusal::Throttled { .. })), "the 6th after the clear: {sixth:?}");
}

/// B4: each refusal of a known user writes one `sign_in.failed` with `method: "basic"`, the protocol and the reason of
/// ruling 17; an unknown name writes no event. A success writes `basic_signin` and `last_used` at most one time in an
/// hour for each credential and protocol.
#[tokio::test]
async fn events_name_the_reason() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let cast = cast(&auth).await;
    assert_eq!(counted(&auth, "nobody@example.test", WRONG, ip(1)).await.0, Err(BasicRefusal::Invalid));
    assert!(events_named(&auth, "sign_in.failed").is_empty(), "an unknown name writes no event");
    let mut expected = Vec::new();
    for (reason, name, password) in refusals(&cast) {
        if reason == "mfa_required" {
            require_mfa(&auth, true).await;
        }
        assert_eq!(counted(&auth, &name, &password, ip(1)).await.0, Err(BasicRefusal::Invalid), "{reason}");
        let user = [&cast.member, &cast.totp, &cast.disabled, &cast.invited, &cast.plain]
            .into_iter()
            .find(|user| user.email == name)
            .map(|user| user.id.clone());
        expected.push((user, json!({"method": "basic", "protocol": "dav", "reason": reason})));
    }
    require_mfa(&auth, false).await;
    let failed: Vec<(Option<String>, Value)> =
        events_named(&auth, "sign_in.failed").into_iter().map(|row| (row.user, row.detail)).collect();
    assert_eq!(failed, expected);

    // The successes: an app password and the account password of the member.
    let member = &cast.member;
    let (id, password) = app_password(&auth, member, None).await;
    let start = auth.clock().now_ms();
    let pass = |text: String| {
        let auth = &auth;
        async move { auth.auth().verify_basic(&member.email, &text, BasicProtocol::Dav, ip(1)).await.expect("a success") }
    };
    pass(password.clone()).await;
    pass(member.password.clone()).await;
    let app = json!({"method": "app_password", "protocol": "dav", "appPassword": id});
    let account = json!({"method": "password", "protocol": "dav", "appPassword": null});
    let signins = |auth: &TestAuth| -> Vec<(Option<String>, Value)> {
        events_named(auth, "basic_signin").into_iter().map(|row| (row.user, row.detail)).collect()
    };
    let user = Some(member.id.clone());
    assert_eq!(signins(&auth), [(user.clone(), app.clone()), (user.clone(), account.clone())]);
    assert_eq!(last_used(&auth, &id), Some(start), "the first success sets last_used");
    // 59 minutes later: no event and no write of last_used.
    auth.clock().advance(Duration::from_millis(HOUR_MS - 60_000));
    pass(password.clone()).await;
    pass(member.password.clone()).await;
    assert_eq!(signins(&auth).len(), 2, "a second success in the same hour writes no event");
    assert_eq!(last_used(&auth, &id), Some(start), "last_used stays in the hour");
    // One hour after the first: one more of each.
    auth.clock().advance(Duration::from_millis(60_000));
    pass(password.clone()).await;
    pass(member.password.clone()).await;
    assert_eq!(signins(&auth), [(user.clone(), app.clone()), (user.clone(), account.clone()), (user.clone(), app), (user, account)]);
    assert_eq!(last_used(&auth, &id), Some(start + i64::try_from(HOUR_MS).unwrap_or(i64::MAX)), "one hour later");
    // Another protocol of the same app password is another key: an event at once.
    auth.auth().verify_basic(&member.email, &password, BasicProtocol::Mail, ip(1)).await.expect("mail");
    assert_eq!(signins(&auth).len(), 5, "mail writes its own event");
}

/// True when `text` holds `secret`.
fn holds(text: &str, secret: &str) -> bool {
    text.contains(secret)
}

/// B5: no event and no log line holds the account password, the app password, its typed form or its normal form.
#[tokio::test]
async fn no_secret_in_events_or_logs() {
    let lines = log_lines();
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    let (_, password) = app_password(&auth, &member, Some(&["dav"])).await;
    let normal = normal_text(&password).expect("the normal form").to_string();
    // A success and a refusal of each kind.
    auth.auth().verify_basic(&member.email, &password, BasicProtocol::Dav, ip(1)).await.expect("the app password");
    auth.auth().verify_basic(&member.email, &member.password, BasicProtocol::Dav, ip(1)).await.expect("the password");
    let refused = [
        (member.email.clone(), password.clone(), BasicProtocol::Mail),
        (member.email.clone(), WRONG.to_string(), BasicProtocol::Dav),
        (member.email.clone(), OTHER_APP_PASSWORD.to_string(), BasicProtocol::Dav),
        ("nobody@example.test".to_string(), password.clone(), BasicProtocol::Dav),
    ];
    for (name, text, protocol) in refused {
        assert_eq!(auth.auth().verify_basic(&name, &text, protocol, ip(1)).await, Err(BasicRefusal::Invalid));
    }
    let events: Vec<String> = auth.events().iter().map(|row| format!("{row:?}")).collect();
    let logged = String::from_utf8_lossy(&lines.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)).into_owned();
    // The positive controls: the search reads rows and lines that exist.
    assert!(events.iter().any(|row| row.contains("basic_signin")), "the success events are read");
    assert!(events.iter().any(|row| row.contains("wrong_scope")), "the refusal events are read");
    assert!(logged.contains("an unknown name"), "the log line of the unknown name is read");
    let typed_form = typed(&password);
    let secrets = [
        ("the password", member.password.as_str()),
        ("the app password", password.as_str()),
        ("its typed form", typed_form.as_str()),
        ("its normal form", normal.as_str()),
        ("the wrong password", WRONG),
        ("the other app password", OTHER_APP_PASSWORD),
    ];
    for (label, secret) in secrets {
        for row in &events {
            assert!(!holds(row, secret), "{label} is in an event row");
        }
        assert!(!holds(&logged, secret), "{label} is in the log");
    }
}

/// B6 (fact A8): with 2 hashes held at the gate and 32 calls that wait (34 calls of other names and addresses), the
/// next call is `Busy { retry_after: 2 }`, and a third call of a name that has 2 calls in the queue is `Throttled`.
/// When the gate opens, the 34 calls end with `Invalid`.
#[tokio::test]
async fn a_full_queue_is_busy() {
    let auth = TestAuth::start(SettingsPatch::default().set("auth.hashConcurrency", "2")).await;
    let mut hold = auth.hold_hashes();
    let mut admitted = auth.auth().hasher().admits();
    let start = *admitted.borrow();
    let before = auth.auth().hasher().hashes_run();
    let (done_tx, mut done) = tokio::sync::mpsc::unbounded_channel();
    for n in 0..34_u8 {
        // Calls 0 and 1 have one name; each other call has a name of its own. Each call has its own address and its own
        // wrong password: one name and one password are one key of the credential cache, whose second call waits on
        // the flight of the first and takes no place in the queue (Task 5).
        let name = if n < 2 { "twice@example.test".to_string() } else { format!("nobody{n}@example.test") };
        let (service, done_tx) = (auth.auth().clone(), done_tx.clone());
        tokio::spawn(async move {
            let password = format!("{WRONG} {n}");
            let _ = done_tx.send(service.verify_basic(&name, &password, BasicProtocol::Dav, ip(n + 1)).await);
        });
    }
    drop(done_tx);
    for _ in 0..2 {
        tokio::time::timeout(HANG_GUARD, hold.reached()).await.expect("2 hashes reach the gate");
    }
    tokio::time::timeout(HANG_GUARD, admitted.wait_for(|count| *count >= start + 34)).await.expect("34 calls in").expect("admits");
    assert_eq!((auth.auth().hasher().running(), auth.auth().hasher().waiting()), (2, 32));
    let (busy, hashes) = counted(&auth, "another@example.test", WRONG, ip(100)).await;
    assert_eq!((busy, hashes), (Err(BasicRefusal::Busy { retry_after: 2 }), 0), "a full queue");
    let (third, hashes) = counted(&auth, "twice@example.test", &format!("{WRONG} 2"), ip(101)).await;
    assert_eq!((third, hashes), (Err(BasicRefusal::Throttled { retry_after: 2 }), 0), "a third call of one name");
    hold.open();
    let mut ended = 0;
    while let Some(result) = tokio::time::timeout(HANG_GUARD, done.recv()).await.expect("the calls end") {
        assert_eq!(result, Err(BasicRefusal::Invalid));
        ended += 1;
    }
    assert_eq!(ended, 34);
    assert_eq!(auth.auth().hasher().hashes_run() - before, 34);
}

/// B7 (ruling 15): the user of the rules is server code: the session kind `server` and no second factor.
#[tokio::test]
async fn the_user_is_server_code_for_the_rules() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    let verified =
        auth.auth().verify_basic(&member.email, &member.password, BasicProtocol::Dav, ip(1)).await.expect("the account password");
    let user = verified.user();
    assert_eq!((user.id.as_str(), user.role.as_str()), (member.id.as_str(), "member"));
    assert_eq!(user.session.kind, SessionKindValue::Server);
    assert!(!user.session.mfa);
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

/// B8 (Task 2, fact B8): after the owner's sync delete of the row, the app password is refused at once, before the
/// change worker ran. The twin: it passed before the delete.
#[tokio::test]
async fn a_deleted_row_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let alice = auth.make_user("member").await;
    let (id, password) = app_password(&auth, &alice, None).await;
    let verified = auth.auth().verify_basic(&alice.email, &password, BasicProtocol::Dav, ip(1)).await;
    assert_eq!(verified.map(|verified| verified.method), Ok(BasicMethod::AppPassword { id: id.clone() }), "the twin");
    let signed = auth.sign_in(&alice).await;
    let (mut client, ready) = auth.socket(&signed.access_token).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    let deleted = sync_delete(&mut client, &id).await;
    assert!(deleted["error"].is_null(), "the owner deletes the row: {deleted}");
    let (refused, hashes) = counted(&auth, &alice.email, &password, ip(1)).await;
    assert_eq!((refused, hashes), (Err(BasicRefusal::Invalid), 1), "a revoked app password runs the account check");
    auth.user_changes_settled().await;
}

/// The read of a success sees the collection row: a live secret whose row went (a delete in the moment after the read
/// of the secret) is refused, with no write of `last_used` and no event of a success. The state is made by a system
/// write that puts `revoked_at` back to null after the delete.
#[tokio::test]
async fn a_live_secret_with_no_row_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let alice = auth.make_user("member").await;
    let (id, password) = app_password(&auth, &alice, None).await;
    let database = auth.database().clone();
    let row = id.clone();
    tokio::task::spawn_blocking(move || {
        let delete = ferrobase_data::Op::Delete {
            collection: ferrobase_data::CollectionName::parse("app_passwords").expect("the name"),
            id: row.clone().into(),
        };
        database.system_write(vec![delete], move |tx| {
            tx.execute("UPDATE _api_tokens SET revoked_at = NULL WHERE id = ?1", [row])?;
            Ok(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the delete and the live secret");
    let (refused, hashes) = counted(&auth, &alice.email, &password, ip(1)).await;
    assert_eq!((refused, hashes), (Err(BasicRefusal::Invalid), 0), "the secret matched, its row is gone");
    let reasons: Vec<Value> = events_named(&auth, "sign_in.failed").iter().map(|row| row.detail["reason"].clone()).collect();
    assert_eq!(reasons, [json!("wrong_password")]);
    assert!(events_named(&auth, "basic_signin").is_empty(), "no event of a success");
    // The twin: the account password of alice passes.
    let (passed, _) = counted(&auth, &alice.email, &alice.password, ip(1)).await;
    assert_eq!(passed.map(|verified| verified.method), Ok(BasicMethod::Password));
}

/// Ruling 23: a password of more than 256 bytes and a name of more than 320 bytes are `Invalid` with no hash; the
/// password of a known user writes one `sign_in.failed`. The twin: a wrong password of 256 bytes runs one hash.
#[tokio::test]
async fn a_long_name_or_password_runs_no_hash() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let member = auth.make_user("member").await;
    let (long, hashes) = counted(&auth, &member.email, &"x".repeat(257), ip(1)).await;
    assert_eq!((long, hashes), (Err(BasicRefusal::Invalid), 0), "a password of 257 bytes");
    let reasons: Vec<(Option<String>, Value)> =
        events_named(&auth, "sign_in.failed").into_iter().map(|row| (row.user, row.detail["reason"].clone())).collect();
    assert_eq!(reasons, [(Some(member.id.clone()), json!("wrong_password"))], "one event for the known user");
    let name = format!("{}@example.test", "n".repeat(321 - "@example.test".len()));
    assert_eq!(name.len(), 321);
    let (long, hashes) = counted(&auth, &name, WRONG, ip(1)).await;
    assert_eq!((long, hashes), (Err(BasicRefusal::Invalid), 0), "a name of 321 bytes");
    let (twin, hashes) = counted(&auth, &member.email, &"x".repeat(256), ip(1)).await;
    assert_eq!((twin, hashes), (Err(BasicRefusal::Invalid), 1), "the twin: a wrong password of 256 bytes");
}

/// The read of the secrets takes only live ones (`revoked_at IS NULL`). A disable marks each secret of the user at its
/// commit; its rows stay until the change worker deletes them. With the worker held, an enable makes the user active
/// again while the row of the app password is still there and its secret is revoked: the app password is `Invalid`
/// with one hash (the account check) and a `wrong_password` event. The twin: an app password made after the enable
/// passes.
#[tokio::test]
async fn a_revoked_secret_with_its_row_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    // A second enabled user of the owner role (the default first role, `member`): alice is not the last owner, so her
    // disable passes (plan mail-1b, ruling 8).
    auth.make_user("member").await;
    let alice = auth.make_user("member").await;
    let (id, password) = app_password(&auth, &alice, None).await;
    let set_disabled = |disabled: bool| {
        let (service, user) = (auth.auth().clone(), alice.id.clone());
        tokio::task::spawn_blocking(move || {
            ferrobase_auth::ops::user_set_disabled(&service, &ferrobase_auth::Actor::Cli { uid: 0 }, &user, disabled)
        })
    };
    let (reached, release) = auth.auth().hold_user_change_end();
    set_disabled(true).await.expect("the disable ends").expect("the disable");
    let held = tokio::task::spawn_blocking(move || reached.recv_timeout(HANG_GUARD)).await.expect("the wait ends");
    assert!(held.is_ok(), "the worker holds on the effect of the disable");
    set_disabled(false).await.expect("the enable ends").expect("the enable");
    assert_eq!(row_count(&auth, &id), 1, "the row of the app password is still there");
    let (refused, hashes) = counted(&auth, &alice.email, &password, ip(1)).await;
    assert_eq!((refused, hashes), (Err(BasicRefusal::Invalid), 1), "a revoked secret runs the account check");
    let reasons: Vec<Value> = events_named(&auth, "sign_in.failed").iter().map(|row| row.detail["reason"].clone()).collect();
    assert_eq!(reasons, [json!("wrong_password")]);
    let (new, new_password) = app_password(&auth, &alice, None).await;
    let passed = auth.auth().verify_basic(&alice.email, &new_password, BasicProtocol::Dav, ip(1)).await;
    assert_eq!(passed.map(|verified| verified.method), Ok(BasicMethod::AppPassword { id: new }), "the twin");
    release.send(()).expect("the release");
    auth.user_changes_settled().await;
}

/// The count of rows of `app_passwords` with the id `id`.
fn row_count(auth: &TestAuth, id: &str) -> i64 {
    let id = id.to_string();
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT count(*) FROM app_passwords WHERE id = ?1", [id], |row| row.get(0)))
        .expect("the count")
}
