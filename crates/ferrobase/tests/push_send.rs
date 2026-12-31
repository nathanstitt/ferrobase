//! The push service of a backend (part 1e-7, Task 10, a security task): one send reaches the devices of users through
//! the one `Pusher`, a device that a service calls invalid is disabled in the same call (and a re-registration during the
//! send is not undone), the bounds are checked before any request, a secret that is set while the server runs reaches the
//! next send, a disabled user gets nothing, and no secret, token or value is in a log line.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time (`HANG_GUARD` is a failure path only), no
//! random input. Time moves on the `TestClock` of `TestAuth`. The APNs server has a certificate of the dev CA; the FCM
//! server is plain HTTP on `127.0.0.1`.
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::Duration;

use ferrobase::dev::ca::{DevCa, ServerName};
use ferrobase::dev::tls::server_config;
use ferrobase::push_service::{AuthPushSecret, PushSecrets, PushService};
use ferrobase::push_settings::{PushSettings, PushTransport};
use ferrobase_auth::push_devices::NewPushDevice;
use ferrobase_auth::test_support::{NewTestUser, SettingsPatch, Signed, TestAuth, TestUser};
use ferrobase_data::Clock as _;
use ferrobase_js::push::{AppPush as _, AppPushCounts, AppPushDevice, AppPushRefusal, AppPushRequest, AppPushTarget, PushResult};
use ferrobase_push::apns::ApnsConfig;
use ferrobase_push::endpoints::{Endpoints, Roots};
use ferrobase_push::pusher::PushLimits;
use ferrobase_push::secret::StaticSecret;
use ferrobase_push::test_server::{ApnsAnswer, ApnsServer, FcmAnswer, FcmServer, pkcs1_public_of_pkcs8_pem, sec1_of_pkcs8_pem};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_testlog::Capturing;
use serde_json::json;
use tempfile::TempDir;
use time::OffsetDateTime;
use zeroize::Zeroizing;

const P256: &str = include_str!("../../ferrobase-push/tests/fixtures/test-only-p256.pem");
const P256_B: &str = include_str!("../../ferrobase-push/tests/fixtures/test-only-p256-b.pem");
const RSA: &str = include_str!("../../ferrobase-push/tests/fixtures/test-only-rsa-2048.pem");
const TEAM: &str = "TEAM123456";
const KEY: &str = "KEY1234567";
const TOPIC: &str = "org.example.app";
const EMAIL: &str = "push@demo-project.iam.gserviceaccount.com";
/// The one secret key of the test registry of auth (fact F20a of the facts of 1e-3).
const SECRET_KEY: &str = "probe.secret";

async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what} did not end"))
}

/// The 64 hex characters of an iOS token.
fn hex(number: usize) -> String {
    format!("{number:064x}")
}

fn request(target: AppPushTarget) -> AppPushRequest {
    AppPushRequest {
        target,
        title: Some("Hi".to_owned()),
        body: None,
        data: BTreeMap::new(),
        badge: None,
        sound: None,
        collapse_key: None,
        tag: None,
        ttl_seconds: None,
    }
}

fn users(ids: &[&str]) -> AppPushTarget {
    AppPushTarget::Users(ids.iter().map(|id| (*id).to_owned()).collect())
}

fn counts(sent: u32, failed: u32, disabled: u32) -> AppPushCounts {
    AppPushCounts { sent, failed, disabled, devices: Vec::new() }
}

/// The answer with its three numbers only, for the tests that do not read the devices.
fn totals(answer: Result<AppPushCounts, AppPushRefusal>) -> Result<AppPushCounts, AppPushRefusal> {
    answer.map(|answer| AppPushCounts { devices: Vec::new(), ..answer })
}

/// The entry of a device in the answer.
fn entry(id: &str, user: &str, platform: &'static str, result: PushResult, reason: Option<&'static str>, disabled: bool) -> AppPushDevice {
    AppPushDevice { id: id.to_owned(), user: user.to_owned(), platform, result, reason, disabled }
}

fn set_secret(auth: &TestAuth, value: &str) {
    let actor = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    auth.auth().secrets().set(auth.auth(), &actor, SECRET_KEY, Zeroizing::new(value.to_owned())).expect("a set");
}

fn register(auth: &TestAuth, user: &str, platform: &str, token: &str) -> String {
    let device = NewPushDevice {
        platform: platform.to_owned(),
        token: token.to_owned(),
        bundle: TOPIC.to_owned(),
        environment: "production".to_owned(),
    };
    let id = auth.register_device(user, device, None).expect("a device").id;
    // A send starts after the registration: a disable keeps a row that was seen in the millisecond of the start.
    auth.clock().advance(Duration::from_millis(1));
    id
}

async fn member(auth: &TestAuth) -> String {
    auth.make_user_with(NewTestUser { password: None, ..NewTestUser::default() }).await.id
}

/// The services of the tests of the transport `send`: the APNs server with a certificate of the dev CA, the FCM server,
/// and the service over them. The secret of APNs is `probe.secret` of the auth service.
struct Rig {
    auth: TestAuth,
    apns: ApnsServer,
    fcm: FcmServer,
    service: Arc<PushService>,
    _ca: TempDir,
    _data: TempDir,
}

impl Rig {
    async fn start(sends_per_minute: u32) -> Rig {
        let ca_dir = ferrobase_testlog::private_tempdir();
        let now = OffsetDateTime::now_utc();
        let ca = DevCa::load_or_create(&ca_dir.path().join("dev-ca"), now).unwrap();
        let certificate = ca.server_certificate(&[ServerName::Dns("localhost".to_owned())], now).unwrap();
        let apns =
            ApnsServer::start(server_config(certificate).unwrap(), TEAM, KEY, sec1_of_pkcs8_pem(P256)).await.expect("an APNs server");
        let fcm = FcmServer::start(EMAIL, pkcs1_public_of_pkcs8_pem(RSA)).await.expect("an FCM server");
        let mut endpoints = Endpoints::apple_and_google().expect("the endpoints");
        endpoints.apns_production = apns.url();
        endpoints.apns_sandbox = apns.url();
        endpoints.fcm_token = fcm.token_url();
        endpoints.fcm_send = fcm.send_url();
        endpoints.roots = Roots::Only(vec![ca.cert_der().clone()]);

        let auth = TestAuth::start(SettingsPatch::default()).await;
        set_secret(&auth, P256);
        let account =
            json!({ "type": "service_account", "project_id": "demo-project", "client_email": EMAIL, "private_key": RSA }).to_string();
        let secrets = PushSecrets { apns: AuthPushSecret::of(auth.auth(), SECRET_KEY), fcm: StaticSecret::new(Some(&account)) };
        let settings = PushSettings {
            transport: PushTransport::Send,
            apns: Some(ApnsConfig { team_id: TEAM.to_owned(), key_id: KEY.to_owned(), topic: TOPIC.to_owned() }),
            sends_per_minute,
        };
        let data = ferrobase_testlog::private_tempdir();
        let clock = Arc::new(auth.clock().clone());
        let service = PushService::open_with(&settings, data.path(), auth.auth(), clock, endpoints, secrets, PushLimits::default())
            .expect("the service opens");
        Rig { auth, apns, fcm, service, _ca: ca_dir, _data: data }
    }

    async fn send(&self, request: AppPushRequest) -> Result<AppPushCounts, AppPushRefusal> {
        totals(guarded("the send", self.service.send(request)).await)
    }

    async fn member(&self) -> String {
        member(&self.auth).await
    }

    fn devices(&self, user: &str) -> Vec<ferrobase_auth::push_devices::PushDeviceView> {
        self.auth.auth().push_devices(user).expect("the devices")
    }
}

/// P1: a send to users reaches both services: iOS over HTTP/2 with the chain of the dev CA, Android over HTTP/1.
#[tokio::test]
async fn a_send_to_users_reaches_both_services() {
    let rig = Rig::start(600).await;
    let (a, b) = (rig.member().await, rig.member().await);
    register(&rig.auth, &a, "ios", &hex(1));
    register(&rig.auth, &a, "android", "tok-a-android");
    register(&rig.auth, &b, "ios", &hex(2));

    let answer = rig.send(request(users(&[&a, &b]))).await;
    assert_eq!(answer, Ok(counts(3, 0, 0)));
    let seen = rig.apns.requests();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|request| request.version == hyper::Version::HTTP_2), "{seen:?}");
    assert_eq!(rig.fcm.sends().len(), 1);
    // The twin: a user with no device is no error and no request.
    let nobody = rig.member().await;
    assert_eq!(rig.send(request(users(&[&nobody]))).await, Ok(counts(0, 0, 0)));
    assert_eq!((rig.apns.requests().len(), rig.fcm.sends().len()), (2, 1));
}

/// P2: a `410` disables the device in the same call: the row is disabled before the answer, and a second send reaches
/// only the other device. A `BadDeviceToken` is `bad_token`; an FCM `UNREGISTERED` disables the Android row.
#[tokio::test]
async fn a_410_disables_the_device_in_the_same_call() {
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    let ios = register(&rig.auth, &a, "ios", &hex(1));
    let android = register(&rig.auth, &a, "android", "tok-a-android");
    rig.apns.answer(&hex(1), ApnsAnswer::Status { status: 410, reason: "Unregistered" });

    let answer = rig.send(request(users(&[&a]))).await;
    assert_eq!(answer, Ok(counts(1, 0, 1)));
    let rows = rig.devices(&a);
    let row = |id: &str| rows.iter().find(|row| row.id == id).unwrap_or_else(|| panic!("no row {id}: {rows:?}")).clone();
    assert_eq!(row(&ios).disabled_reason.as_deref(), Some("unregistered"));
    assert!(row(&ios).disabled_at.is_some());
    assert_eq!(row(&android).disabled_at, None, "the twin: the device that was sent stays live");
    assert_eq!(rig.send(request(users(&[&a]))).await, Ok(counts(1, 0, 0)));
    assert_eq!(rig.apns.requests().len(), 1, "the disabled device gets no second request");
    assert_eq!(rig.fcm.sends().len(), 2);

    let b = rig.member().await;
    let bad = register(&rig.auth, &b, "ios", &hex(2));
    let gone = register(&rig.auth, &b, "android", "tok-b-android");
    rig.apns.answer(&hex(2), ApnsAnswer::Status { status: 400, reason: "BadDeviceToken" });
    rig.fcm.answer("tok-b-android", FcmAnswer::Error { status: 404, error_code: Some("UNREGISTERED") });
    assert_eq!(rig.send(request(users(&[&b]))).await, Ok(counts(0, 0, 2)));
    let rows = rig.devices(&b);
    let reason = |id: &str| rows.iter().find(|row| row.id == id).and_then(|row| row.disabled_reason.clone());
    assert_eq!(reason(&bad).as_deref(), Some("bad_token"));
    assert_eq!(reason(&gone).as_deref(), Some("unregistered"));
}

/// P3: a re-registration during the send is not undone: the answer counts the `410`, the row stays live.
#[tokio::test]
async fn a_re_registration_during_the_send_is_kept() {
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    register(&rig.auth, &a, "ios", &hex(1));
    // The server decides its answer when the request comes; the hold keeps the answer from the client.
    rig.apns.answer(&hex(1), ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    rig.apns.hold();
    let task = ferrobase_log::spawn({
        let service = rig.service.clone();
        let target = users(&[&a]);
        async move { totals(service.send(request(target)).await) }
    });
    guarded("the request", rig.apns.held_reach(1)).await;
    // The clock does not move: the registration is in the millisecond of the start of the send.
    register(&rig.auth, &a, "ios", &hex(1));
    rig.apns.release();
    let answer = guarded("the send", task).await.expect("the send task");
    assert_eq!(answer, Ok(counts(0, 0, 0)), "the row that the registration kept is not counted as disabled");
    let rows = rig.devices(&a);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].disabled_at, rows[0].disabled_reason.as_deref()), (None, None), "the new registration is kept");

    // The twin: with no registration during the send the same `410` disables the row.
    let b = rig.member().await;
    register(&rig.auth, &b, "ios", &hex(1 + 1));
    rig.apns.answer(&hex(2), ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    assert_eq!(rig.send(request(users(&[&b]))).await, Ok(counts(0, 0, 1)));
    assert!(rig.devices(&b)[0].disabled_at.is_some());
}

/// G110: the answer lists each device that the send tried, in the order of the ids, with its result.
#[tokio::test]
async fn the_answer_lists_each_device_with_its_result() {
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    let sent = register(&rig.auth, &a, "ios", &hex(1));
    let gone = register(&rig.auth, &a, "android", "tok-a-android");
    let failed = register(&rig.auth, &a, "ios", &hex(2));
    rig.fcm.answer("tok-a-android", FcmAnswer::Error { status: 404, error_code: Some("UNREGISTERED") });
    rig.apns.answer(&hex(2), ApnsAnswer::Status { status: 500, reason: "InternalServerError" });

    let answer = guarded("the send", rig.service.send(request(users(&[&a])))).await.expect("an answer");
    assert_eq!((answer.sent, answer.failed, answer.disabled), (1, 1, 1));
    let mut expected = vec![
        entry(&sent, &a, "ios", PushResult::Sent, None, false),
        entry(&gone, &a, "android", PushResult::Gone, Some("unregistered"), true),
        entry(&failed, &a, "ios", PushResult::Failed, Some("unavailable"), false),
    ];
    expected.sort_by(|left, right| left.id.cmp(&right.id));
    assert_eq!(answer.devices, expected);
    let nobody = rig.member().await;
    let answer = guarded("the send", rig.service.send(request(users(&[&nobody])))).await.expect("an answer");
    assert_eq!(answer.devices, Vec::new(), "an empty target");
}

/// G110: a `410` for a row that a new registration keeps: the device is `gone` and not `disabled`.
#[tokio::test]
async fn a_device_kept_by_a_new_registration_is_gone_but_not_disabled() {
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    let id = register(&rig.auth, &a, "ios", &hex(1));
    rig.apns.answer(&hex(1), ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    rig.apns.hold();
    let task = ferrobase_log::spawn({
        let service = rig.service.clone();
        let target = users(&[&a]);
        async move { service.send(request(target)).await }
    });
    guarded("the request", rig.apns.held_reach(1)).await;
    register(&rig.auth, &a, "ios", &hex(1));
    rig.apns.release();
    let answer = guarded("the send", task).await.expect("the send task").expect("an answer");
    assert_eq!(answer.devices, vec![entry(&id, &a, "ios", PushResult::Gone, Some("unregistered"), false)]);
}

/// P4: a token that moves to another user follows it: the old user has nothing to reach.
#[tokio::test]
async fn a_moved_token_follows_its_new_user() {
    let rig = Rig::start(600).await;
    let (a, b) = (rig.member().await, rig.member().await);
    register(&rig.auth, &a, "ios", &hex(1));
    register(&rig.auth, &b, "ios", &hex(1));
    assert_eq!(rig.send(request(users(&[&a]))).await, Ok(counts(0, 0, 0)));
    assert!(rig.apns.requests().is_empty(), "the old owner reached nothing");
    assert_eq!(rig.send(request(users(&[&b]))).await, Ok(counts(1, 0, 0)));
    assert_eq!(rig.apns.requests().len(), 1);
}

/// A service with the transport `capture` in a private directory, over `auth`.
fn capture_service(auth: &TestAuth, sends_per_minute: u32) -> (Arc<PushService>, TempDir) {
    let dir = ferrobase_testlog::private_tempdir();
    let settings = PushSettings { sends_per_minute, ..PushSettings::default() };
    let clock = Arc::new(auth.clock().clone());
    (PushService::open(&settings, dir.path(), auth.auth(), clock).expect("the capture service opens"), dir)
}

/// P5: the bounds are checked before any request: 500 devices go, 501 do not; the rate counts devices, all or nothing;
/// a message that the checks refuse touches neither the window nor the devices.
#[tokio::test]
async fn limits_and_rate() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (service, _dir) = capture_service(&auth, 3);
    let (many, _many_dir) = capture_service(&auth, 100_000);

    let mut ids = Vec::new();
    for number in 0..26 {
        let user = member(&auth).await;
        for device in 0..20 {
            register(&auth, &user, "android", &format!("tok-{number}-{device}"));
        }
        ids.push(user);
    }
    let send = |service: &Arc<PushService>, users: &[String]| {
        let service = service.clone();
        let request = request(AppPushTarget::Users(users.to_vec()));
        async move { totals(guarded("the send", service.send(request)).await) }
    };
    let refused = send(&many, &ids).await.expect_err("520 devices are over the limit");
    assert_eq!(refused.code, "limit_exceeded");
    assert!(refused.message.contains("500"), "{refused:?}");
    assert!(many.captured().is_empty(), "nothing was sent");
    // The twin: 25 users, 500 devices.
    assert_eq!(send(&many, &ids[..25]).await, Ok(counts(500, 0, 0)));
    assert_eq!(many.captured().len(), 100, "the last 100 are kept");

    // The rate: 3 device notifications a minute, counted by device, all or none.
    let user = member(&auth).await;
    let devices: Vec<String> = (0..3).map(|number| register(&auth, &user, "android", &format!("tok-rate-{number}"))).collect();
    let two = AppPushTarget::Devices(devices[..2].to_vec());
    let call = |target: &AppPushTarget| {
        let service = service.clone();
        let request = request(target.clone());
        async move { totals(guarded("the send", service.send(request)).await) }
    };
    assert_eq!(call(&two).await, Ok(counts(2, 0, 0)));
    let limited = call(&two).await.expect_err("2 and 2 are 4 of 3");
    assert_eq!(limited.code, "rate_limited");
    assert!(limited.message.contains("push.sendsPerMinute"), "{limited:?}");
    assert_eq!(service.captured().len(), 2, "the refused call sent nothing");
    auth.clock().advance(Duration::from_secs(60));
    assert_eq!(call(&two).await, Ok(counts(2, 0, 0)), "a new window");

    // A message that the checks refuse counts nothing: after it the whole window is still there.
    auth.clock().advance(Duration::from_secs(60));
    let mut big = request(AppPushTarget::Users(vec![user.clone()]));
    big.body = Some("x".repeat(5_000));
    let refused = guarded("the send", service.send(big)).await.expect_err("a body of 5 000 bytes");
    assert_eq!(refused.code, "invalid_request");
    // A tag with no title and no body: FCM would drop it with no error, so the service refuses it.
    let mut silent = request(AppPushTarget::Users(vec![user.clone()]));
    (silent.title, silent.tag) = (None, Some("chat-1".to_owned()));
    silent.data.insert("k".to_owned(), "v".to_owned());
    let refused = guarded("the send", service.send(silent)).await.expect_err("a tag with no title and no body");
    assert_eq!((refused.code, refused.message.as_str()), ("invalid_request", "tag needs a title or a body"));
    assert_eq!(service.captured().len(), 4, "no push of the refused message");
    assert_eq!(call(&AppPushTarget::Users(vec![user])).await, Ok(counts(3, 0, 0)), "3 devices fit: the refusal counted none");
}

/// P6: a secret that is set while the server runs reaches the next send: a new provider token, signed by the new key.
#[tokio::test]
async fn a_secret_set_while_running() {
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    register(&rig.auth, &a, "ios", &hex(1));
    assert_eq!(rig.send(request(users(&[&a]))).await, Ok(counts(1, 0, 0)));

    set_secret(&rig.auth, P256_B);
    rig.apns.set_key(KEY, sec1_of_pkcs8_pem(P256_B));
    assert_eq!(rig.send(request(users(&[&a]))).await, Ok(counts(1, 0, 0)), "a token of the new key, with the same kid");
    let seen = rig.apns.requests();
    assert_eq!(seen.len(), 2);
    assert_eq!((seen[0].kid.as_str(), seen[1].kid.as_str()), (KEY, KEY));
    assert_ne!(seen[0].provider_token, seen[1].provider_token, "the old token is not used again");

    // The twin: with the old key in the secret and the new key in the server the send fails (the server answers 403).
    set_secret(&rig.auth, P256);
    let answer = rig.send(request(users(&[&a]))).await;
    assert_eq!(answer, Ok(counts(0, 1, 0)), "{answer:?}");
}

/// A write that leaves the push secret as it is (the registry of the test has one key; a write of another secret takes
/// the same path, the generation of all secrets) does not make a new provider token: Apple refuses a renewal within 20
/// minutes.
#[tokio::test]
async fn a_write_that_does_not_change_the_push_secret_keeps_the_provider_token() {
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    register(&rig.auth, &a, "ios", &hex(1));
    assert_eq!(rig.send(request(users(&[&a]))).await, Ok(counts(1, 0, 0)));
    set_secret(&rig.auth, P256);
    // A new token would carry another `iat`: the same text proves the token was kept.
    rig.auth.clock().advance(Duration::from_secs(1));
    assert_eq!(rig.send(request(users(&[&a]))).await, Ok(counts(1, 0, 0)));
    let seen = rig.apns.requests();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].provider_token, seen[1].provider_token, "the same token");
}

/// P7: a disabled user gets nothing; the twin: before the disable the same send reaches the device.
#[tokio::test]
async fn disabled_users_get_nothing() {
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    register(&rig.auth, &a, "ios", &hex(1));
    assert_eq!(rig.send(request(users(&[&a]))).await, Ok(counts(1, 0, 0)));
    let database = rig.auth.database().clone();
    let id = a.clone();
    ferrobase_log::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET disabled = 1 WHERE id = ?1", [&id])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
    })
    .await
    .unwrap()
    .expect("the user is disabled");
    assert_eq!(rig.send(request(users(&[&a]))).await, Ok(counts(0, 0, 0)));
    assert_eq!(rig.apns.requests().len(), 1, "no second request");
}

fn devices(ids: &[&str]) -> AppPushTarget {
    AppPushTarget::Devices(ids.iter().map(|id| (*id).to_owned()).collect())
}

/// P7b: a send to device ids reaches a live device only: not the device of a disabled user, not a disabled device, not an
/// unknown id.
#[tokio::test]
async fn device_targets_skip_disabled_users_disabled_devices_and_unknown_ids() {
    let rig = Rig::start(600).await;
    let (live_user, off_user, gone_user) = (rig.member().await, rig.member().await, rig.member().await);
    let live = register(&rig.auth, &live_user, "ios", &hex(1));
    let of_disabled_user = register(&rig.auth, &off_user, "ios", &hex(2));
    let disabled_device = register(&rig.auth, &gone_user, "ios", &hex(3));
    assert_eq!(rig.send(request(devices(&[&live]))).await, Ok(counts(1, 0, 0)), "the twin: a live device is reached");

    rig.apns.answer(&hex(3), ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    assert_eq!(rig.send(request(devices(&[&disabled_device]))).await, Ok(counts(0, 0, 1)));
    let database = rig.auth.database().clone();
    let id = off_user.clone();
    ferrobase_log::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET disabled = 1 WHERE id = ?1", [&id])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
    })
    .await
    .unwrap()
    .expect("the user is disabled");
    let before = rig.apns.requests().len();

    assert_eq!(rig.send(request(devices(&[&disabled_device]))).await, Ok(counts(0, 0, 0)), "a disabled device");
    assert_eq!(rig.send(request(devices(&[&of_disabled_user]))).await, Ok(counts(0, 0, 0)), "the device of a disabled user");
    assert_eq!(rig.send(request(devices(&["01ARZ3NDEKTSV4RRFFQ69G5FAV"]))).await, Ok(counts(0, 0, 0)), "an unknown id");
    assert_eq!(rig.apns.requests().len(), before, "no request for any of them");
}

/// P10: a fault of the device read is one `error` line with its cause (no value), and the send is refused.
#[tokio::test]
async fn a_device_read_fault_logs_its_cause() {
    ferrobase_testlog::keep_call_sites_open();
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    register(&rig.auth, &a, "ios", &hex(1));
    assert_eq!(rig.send(request(users(&[&a]))).await, Ok(counts(1, 0, 0)), "the twin");
    rig.auth
        .database()
        .system_write(Vec::new(), |tx| {
            tx.execute("DROP TABLE _push_devices", [])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the table is dropped");
    let log = Capturing::start();
    let refused = rig.send(request(users(&[&a]))).await;
    assert_eq!(refused.map_err(|refusal| refusal.code), Err("unavailable_here"));
    let lines: Vec<_> = log.all().into_iter().filter(|line| line.field("event") == Some("push_devices_failed")).collect();
    assert_eq!(lines.len(), 1, "{:?}", log.all());
    let cause = lines[0].field("cause").unwrap_or_default();
    assert!(cause.contains("no such table"), "the cause is kept: {cause}");
}

/// A send that a stop cuts writes no error line (an orderly stop is no Sentry event); a disable that fails with the service
/// running is a `warn` line (the rows stay, and the next send disables them).
#[tokio::test]
async fn a_disable_that_a_stop_cuts_is_no_error() {
    ferrobase_testlog::keep_call_sites_open();
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    register(&rig.auth, &a, "ios", &hex(1));
    rig.apns.answer(&hex(1), ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    rig.apns.hold();
    let log = Capturing::start();
    let task = ferrobase_log::spawn({
        let service = rig.service.clone();
        let target = users(&[&a]);
        async move { totals(service.send(request(target)).await) }
    });
    guarded("the request", rig.apns.held_reach(1)).await;
    let Rig { auth, apns, .. } = rig;
    drop(auth);
    apns.release();
    assert_eq!(guarded("the send", task).await.expect("the send task"), Ok(counts(0, 0, 0)));
    let lines: Vec<_> = log.all().into_iter().filter(|line| line.field("event") == Some("push_disable_failed")).collect();
    assert!(lines.is_empty(), "a stop is no fault: {lines:?}");

    // The twin: the service runs and the write fails: one `warn` line.
    let rig = Rig::start(600).await;
    let b = rig.member().await;
    register(&rig.auth, &b, "ios", &hex(2));
    rig.apns.answer(&hex(2), ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    rig.apns.hold();
    let log = Capturing::start();
    let task = ferrobase_log::spawn({
        let service = rig.service.clone();
        let target = users(&[&b]);
        async move { service.send(request(target)).await }
    });
    guarded("the request", rig.apns.held_reach(1)).await;
    rig.auth
        .database()
        .system_write(Vec::new(), |tx| {
            tx.execute("DROP TABLE _push_devices", [])?;
            Ok::<(), ferrobase_data::WriteError>(())
        })
        .expect("the table is dropped");
    rig.apns.release();
    let answer = guarded("the send", task).await.expect("the send task").expect("an answer");
    assert_eq!((answer.sent, answer.failed, answer.disabled), (0, 0, 0));
    assert_eq!(answer.devices.len(), 1, "{answer:?}");
    assert_eq!((answer.devices[0].result, answer.devices[0].disabled), (PushResult::Gone, false), "the write failed");
    let lines: Vec<_> = log.all().into_iter().filter(|line| line.field("event") == Some("push_disable_failed")).collect();
    assert_eq!(lines.len(), 1, "{:?}", log.all());
    assert_eq!(lines[0].level, tracing::Level::WARN);
}

/// An operator that removes a device or sends a test push leaves one `info` line with fixed fields (no id, token or text),
/// the answer of `push.test` names the transport, and the error of an unknown argument does not echo its name.
#[tokio::test]
async fn the_operator_ops_leave_a_line_and_a_fixed_error() {
    use ferrobase::server_ops::ServerOps;
    use ferrobase_auth::control::ExtraOps as _;

    ferrobase_testlog::keep_call_sites_open();
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (service, _dir) = capture_service(&auth, 600);
    let ops = ServerOps::without_operations(None, Some(service), None, None);
    let actor = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    let user = member(&auth).await;
    let id = register(&auth, &user, "android", "tok-ops-secret-1");

    let log = Capturing::start();
    let tested = ops.run(&actor, "push.test", json!({ "user": user })).await.expect("a test push");
    assert_eq!(tested, json!({ "transport": "capture", "sent": 1, "failed": 0, "disabled": 0 }));
    let removed = ops.run(&actor, "push.remove", json!({ "id": id })).await.expect("a removal");
    assert_eq!(removed, json!({ "removed": true }));
    let missing = ops.run(&actor, "push.remove", json!({ "id": id })).await.expect("a second removal");
    assert_eq!(missing, json!({ "removed": false }));

    let line = |event: &str| log.all().into_iter().filter(|line| line.field("event") == Some(event)).collect::<Vec<_>>();
    let tests = line("push_operator_test");
    assert_eq!(tests.len(), 1, "{:?}", log.all());
    assert_eq!(tests[0].level, tracing::Level::INFO);
    assert_eq!((tests[0].field("sent"), tests[0].field("failed"), tests[0].field("disabled")), (Some("1"), Some("0"), Some("0")));
    let removals = line("push_operator_remove");
    assert_eq!(removals.len(), 2, "{:?}", log.all());
    assert_eq!(removals[0].level, tracing::Level::INFO);
    assert_eq!((removals[0].field("removed"), removals[1].field("removed")), (Some("true"), Some("false")));
    for line in log.all() {
        let text = format!("{} {:?}", line.message, line.fields);
        for value in ["tok-ops-secret-1", id.as_str(), user.as_str(), "A test push"] {
            assert!(!text.contains(value), "{value} in {text}");
        }
    }

    let refused =
        ops.run(&actor, "push.devices", json!({ "user": user, "mk-unknown-argument": 1 })).await.expect_err("an unknown argument");
    assert_eq!(refused.code, "invalid_request");
    assert!(!refused.message.contains("mk-unknown-argument"), "{}", refused.message);
}

/// P8: no secret, token or value is in a log line, and a failed call is one `warn` line with fixed fields.
#[tokio::test]
async fn no_secret_or_value_in_the_log() {
    ferrobase_testlog::keep_call_sites_open();
    let rig = Rig::start(600).await;
    let a = rig.member().await;
    let token = "ab".repeat(32);
    register(&rig.auth, &a, "ios", &token);
    register(&rig.auth, &a, "android", "tok-a-android");
    let b = rig.member().await;
    register(&rig.auth, &b, "android", "tok-b-android");

    let log = Capturing::start();
    let mut clean = request(users(&[&b]));
    clean.title = Some("mk-p8-title".to_owned());
    assert_eq!(rig.send(clean).await, Ok(counts(1, 0, 0)));
    let failed_lines = || log.all().into_iter().filter(|line| line.field("event") == Some("push_failed")).collect::<Vec<_>>();
    assert!(failed_lines().is_empty(), "the twin: a clean send writes no failure line: {:?}", log.all());

    rig.apns.answer(&token, ApnsAnswer::Status { status: 410, reason: "Unregistered" });
    let mut failing = request(users(&[&a]));
    failing.title = Some("mk-p8-title".to_owned());
    failing.data.insert("k".to_owned(), "mk-p8-data".to_owned());
    assert_eq!(rig.send(failing).await, Ok(counts(1, 0, 1)));

    let lines = failed_lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].level, tracing::Level::WARN);
    assert_eq!((lines[0].field("disabled"), lines[0].field("failed")), (Some("1"), Some("0")), "{:?}", lines[0].fields);
    assert_eq!((lines[0].field("platform"), lines[0].field("code")), (Some("ios"), Some("unregistered")), "{:?}", lines[0].fields);
    for line in log.all() {
        let text = format!("{} {:?}", line.message, line.fields);
        for secret in ["mk-p8", "abab", "BEGIN", "https://", "fcm-access-"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
}

/// A session of a new sign-in of `user`, with one iOS device of the token `hex(number)`: the access token, the refresh
/// token, the session id and the device id.
async fn phone(rig: &Rig, user: &TestUser, number: usize) -> (Signed, String) {
    let signed = rig.auth.sign_in(user).await;
    let id = rig.auth.auth().push_device_register(&user.id, &signed.session, ios_device(number), None).expect("a device").id;
    rig.auth.clock().advance(Duration::from_millis(1));
    (signed, id)
}

fn ios_device(number: usize) -> NewPushDevice {
    NewPushDevice { platform: "ios".to_owned(), token: hex(number), bundle: TOPIC.to_owned(), environment: "production".to_owned() }
}

fn device_ids(rig: &Rig, user: &TestUser) -> BTreeSet<String> {
    rig.devices(&user.id).into_iter().map(|device| device.id).collect()
}

/// A send to `user` reaches no device and makes no request to a push service.
async fn assert_unreached(rig: &Rig, user: &TestUser) {
    let before = (rig.apns.requests().len(), rig.fcm.sends().len());
    assert_eq!(rig.send(request(users(&[&user.id]))).await, Ok(counts(0, 0, 0)));
    assert_eq!((rig.apns.requests().len(), rig.fcm.sends().len()), before);
}

/// Uses the refresh token that a rotation gave. This confirms it, so a use of the token before it, after the late
/// window, is a reuse.
async fn confirm_successor(rig: &Rig, refresh_token: &serde_json::Value) {
    let reply = rig.auth.http().post("/api/auth/refresh", &json!({"refreshToken": refresh_token})).await;
    assert_eq!(reply.status, 200, "{reply:?}");
}

/// Sign-out, with the bearer or with the refresh token, removes the devices of that session only.
#[tokio::test]
async fn a_signed_out_session_has_no_device() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    let (first, of_first) = phone(&rig, &user, 1).await;
    let (second, _) = phone(&rig, &user, 2).await;

    let out = rig.auth.http().with_bearer(&second.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_eq!(device_ids(&rig, &user), BTreeSet::from([of_first]), "the other session keeps its device");

    let out = rig.auth.http().post("/api/auth/sign-out", &json!({"refreshToken": first.refresh_token})).await;
    assert_eq!(out.status, 204, "{out:?}");
    assert_eq!(device_ids(&rig, &user), BTreeSet::new());
    assert_unreached(&rig, &user).await;
}

#[tokio::test]
async fn a_session_ended_from_another_device_has_no_device() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    let (first, of_first) = phone(&rig, &user, 1).await;
    let (lost, _) = phone(&rig, &user, 2).await;

    let path = format!("/api/auth/sessions/{}", lost.session);
    let ended = rig.auth.http().with_bearer(&first.access_token).send("DELETE", &path, Some("application/json"), Vec::new()).await;
    assert_eq!(ended.status, 204, "{ended:?}");
    assert_eq!(device_ids(&rig, &user), BTreeSet::from([of_first]));
    assert_eq!(rig.send(request(users(&[&user.id]))).await, Ok(counts(1, 0, 0)));
}

/// The ways that a session, or an API token, with a device ends.
#[derive(Debug, Clone, Copy)]
enum End {
    SignOut,
    SignOutWithRefreshToken,
    FromAnotherDevice,
    PasswordChange,
    RefreshReuse,
    Impersonation,
    AdminOfOneSession,
    AdminOfEachSession,
    TokenRevoke,
    Disable,
    Sweep,
}

/// After each end, the device of the ended session is gone and a send reaches only the devices of the live ones. A
/// secrets reset needs a stopped server; `ferrobase-auth` tests it.
#[tokio::test]
async fn each_end_stops_the_pushes_of_its_session() {
    use End::*;
    let ends = [
        SignOut,
        SignOutWithRefreshToken,
        FromAnotherDevice,
        PasswordChange,
        RefreshReuse,
        Impersonation,
        AdminOfOneSession,
        AdminOfEachSession,
        TokenRevoke,
        Disable,
        Sweep,
    ];
    let rig = Rig::start(600).await;
    let actor = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    for (row, end) in ends.into_iter().enumerate() {
        let user = rig.auth.make_user("member").await;
        // The session that ends, or whose user loses it, and its device.
        let lost = match end {
            Impersonation => {
                let admin = rig.auth.make_user("member").await;
                rig.auth.impersonation_session(&user, &admin).await
            }
            _ => rig.auth.sign_in(&user).await,
        };
        let bound = match end {
            TokenRevoke => {
                let token = rig.auth.api_token(&user, &["read", "write"]).await;
                rig.auth.auth().bearer(Some(&token)).await.expect("the token").session
            }
            _ => lost.session.clone(),
        };
        rig.auth.auth().push_device_register(&user.id, &bound, ios_device(2 * row), None).expect("a device");
        rig.auth.clock().advance(Duration::from_millis(1));
        // A second session that stays, but for an end of each session of the user.
        let (kept, of_kept) = phone(&rig, &user, 2 * row + 1).await;
        assert_eq!(rig.send(request(users(&[&user.id]))).await.map(|answer| answer.sent + answer.failed), Ok(2), "{end:?}");

        let http = rig.auth.http();
        match end {
            SignOut => {
                let out = http.with_bearer(&lost.access_token).post("/api/auth/sign-out", &json!({})).await;
                assert_eq!(out.status, 204, "{out:?}");
            }
            SignOutWithRefreshToken => {
                let out = http.post("/api/auth/sign-out", &json!({"refreshToken": lost.refresh_token})).await;
                assert_eq!(out.status, 204, "{out:?}");
            }
            FromAnotherDevice => {
                let path = format!("/api/auth/sessions/{}", lost.session);
                let out = http.with_bearer(&kept.access_token).send("DELETE", &path, Some("application/json"), Vec::new()).await;
                assert_eq!(out.status, 204, "{out:?}");
            }
            PasswordChange => {
                let body = json!({"password": "a new password of the changer"});
                let out = http.with_bearer(&kept.access_token).post("/api/auth/password/change", &body).await;
                assert_eq!(out.status, 204, "{out:?}");
            }
            RefreshReuse => {
                let body = json!({"refreshToken": lost.refresh_token});
                let first = http.post("/api/auth/refresh", &body).await;
                assert_eq!(first.status, 200, "{first:?}");
                confirm_successor(&rig, &first.json()["refreshToken"]).await;
                rig.auth.clock().advance(Duration::from_secs(61));
                assert_eq!(rig.auth.http().post("/api/auth/refresh", &body).await.status, 401);
            }
            Impersonation | AdminOfOneSession => {
                let which = ferrobase_auth::sessions::Which::One(&lost.session);
                assert_eq!(rig.auth.auth().end_sessions(which, "sign_out", &actor, None).expect("the end"), 1);
            }
            AdminOfEachSession => {
                ferrobase_auth::ops::user_end_sessions(rig.auth.auth(), &actor, &user.id).expect("the end");
            }
            TokenRevoke => {
                ferrobase_auth::ops::api_token_revoke(rig.auth.auth(), &actor, &user.id, Some(&bound)).expect("the revoke");
            }
            Disable => {
                rig.auth.patch_user(&actor, &user.id, &json!({"disabled": true})).await.expect("a disable");
            }
            Sweep => {
                set_time(&rig, EXPIRE_SESSION, &lost.session, rig.auth.clock().now_ms());
                rig.auth.auth().trim().expect("the sweep");
            }
        }

        let (left, sent) = match end {
            AdminOfEachSession | Disable => (BTreeSet::new(), 0),
            _ => (BTreeSet::from([of_kept]), 1),
        };
        assert_eq!(device_ids(&rig, &user), left, "{end:?}");
        assert_eq!(rig.send(request(users(&[&user.id]))).await, Ok(counts(sent, 0, 0)), "{end:?}");
    }
}

/// Writes one time of the row of a session or of an API token (`sql` binds the id and the time), with no move of the
/// clock: a move would wake the sweep, which could end the session before the send reads its devices.
fn set_time(rig: &Rig, sql: &'static str, id: &str, at: i64) {
    let id = id.to_owned();
    let written = rig.auth.database().system_write(Vec::new(), move |tx| Ok::<_, ferrobase_data::WriteError>(tx.execute(sql, (id, at))?));
    assert_eq!(written.expect("the write").1, 1, "one row");
}

const EXPIRE_SESSION: &str = "UPDATE _sessions SET expires_at = ?2 WHERE id = ?1";
const LAST_USE: &str = "UPDATE _sessions SET last_used_at = ?2 WHERE id = ?1";
const EXPIRE_TOKEN: &str = "UPDATE _api_tokens SET expires_at = ?2 WHERE id = ?1";

/// The last use of a session that is at the idle limit now (30 days).
fn idle_since(rig: &Rig) -> i64 {
    rig.auth.clock().now_ms() - 30 * 24 * 60 * 60 * 1000
}

/// A session past its idle limit gets no push at once: no refresh and no sweep ended it yet. It registers no device.
#[tokio::test]
async fn a_session_past_its_idle_limit_gets_no_push() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    let (idle, of_idle) = phone(&rig, &user, 1).await;
    assert_eq!(rig.send(request(users(&[&user.id]))).await, Ok(counts(1, 0, 0)));
    set_time(&rig, LAST_USE, &idle.session, idle_since(&rig));

    assert_unreached(&rig, &user).await;
    assert_eq!(device_ids(&rig, &user), BTreeSet::from([of_idle]), "nothing ended the session");
    let refused = rig.auth.auth().push_device_register(&user.id, &idle.session, ios_device(2), None);
    assert_eq!(refused.expect_err("an idle session").code, "session_ended");
}

/// A use that is in memory and not yet in the row keeps the session live.
#[tokio::test]
async fn a_session_with_a_use_that_is_not_written_gets_the_push() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    let (used, _) = phone(&rig, &user, 1).await;
    let reply = rig.auth.http().with_bearer(&used.access_token).get("/api/auth/sessions").await;
    assert_eq!(reply.status, 200, "{reply:?}");
    // The row alone is at the idle limit; the use of the request above is in memory only.
    set_time(&rig, LAST_USE, &used.session, idle_since(&rig));

    assert_eq!(rig.send(request(users(&[&user.id]))).await, Ok(counts(1, 0, 0)));
}

/// A session past its absolute limit, but just used, gets no push at once.
#[tokio::test]
async fn a_session_past_its_absolute_limit_gets_no_push() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    let (old, of_old) = phone(&rig, &user, 1).await;
    assert_eq!(rig.send(request(users(&[&user.id]))).await, Ok(counts(1, 0, 0)));
    set_time(&rig, EXPIRE_SESSION, &old.session, rig.auth.clock().now_ms());

    assert_unreached(&rig, &user).await;
    assert_eq!(device_ids(&rig, &user), BTreeSet::from([of_old]), "nothing ended the session");
}

/// An expired API token gets no push at once, before any sweep.
#[tokio::test]
async fn an_expired_api_token_gets_no_push_before_the_sweep() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    let token = rig.auth.api_token(&user, &["read", "write"]).await;
    let id = rig.auth.auth().bearer(Some(&token)).await.expect("the token").session;
    rig.auth.auth().push_device_register(&user.id, &id, ios_device(1), None).expect("a device");
    rig.auth.clock().advance(Duration::from_millis(1));
    assert_eq!(rig.send(request(users(&[&user.id]))).await, Ok(counts(1, 0, 0)));
    set_time(&rig, EXPIRE_TOKEN, &id, rig.auth.clock().now_ms());

    assert_unreached(&rig, &user).await;
    assert_eq!(device_ids(&rig, &user).len(), 1, "no sweep ran");
}

/// A session past its limit ends at its next refresh, or at the sweep (the trim): both remove its devices.
#[tokio::test]
async fn an_expired_session_has_no_device() {
    let rig = Rig::start(600).await;
    let (refreshed, swept) = (rig.auth.make_user("member").await, rig.auth.make_user("member").await);
    let (late, _) = phone(&rig, &refreshed, 1).await;
    phone(&rig, &swept, 2).await;
    rig.auth.clock().advance(Duration::from_secs(400 * 24 * 60 * 60));

    let reply = rig.auth.http().post("/api/auth/refresh", &json!({"refreshToken": late.refresh_token})).await;
    assert_eq!(reply.status, 401, "{reply:?}");
    assert_eq!(device_ids(&rig, &refreshed), BTreeSet::new(), "the refresh ends the session");
    rig.auth.auth().trim().expect("the sweep");
    assert_eq!(device_ids(&rig, &swept), BTreeSet::new(), "the sweep ends the session");
    assert_unreached(&rig, &refreshed).await;
    assert_unreached(&rig, &swept).await;
}

/// The reuse of an old refresh token ends the session of that token family, and its devices go.
#[tokio::test]
async fn a_refresh_reuse_ends_the_devices_of_the_family() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    let (stolen, _) = phone(&rig, &user, 1).await;
    let (_, of_other) = phone(&rig, &user, 2).await;
    let body = json!({"refreshToken": stolen.refresh_token});
    let first = rig.auth.http().post("/api/auth/refresh", &body).await;
    assert_eq!(first.status, 200, "{first:?}");
    assert_eq!(device_ids(&rig, &user).len(), 2, "a refresh keeps the device");
    confirm_successor(&rig, &first.json()["refreshToken"]).await;
    rig.auth.clock().advance(Duration::from_secs(61));

    let reuse = rig.auth.http().post("/api/auth/refresh", &body).await;
    assert_eq!(reuse.status, 401, "{reuse:?}");
    assert_eq!(device_ids(&rig, &user), BTreeSet::from([of_other]));
}

/// A registration whose session ended between the check of the bearer and the write is refused.
#[tokio::test]
async fn a_device_of_an_ended_session_is_refused() {
    let rig = Rig::start(600).await;
    let (user, other) = (rig.auth.make_user("member").await, rig.auth.make_user("member").await);
    let gone = rig.auth.sign_in(&user).await;
    let live = rig.auth.sign_in(&user).await;
    let foreign = rig.auth.sign_in(&other).await;
    let out = rig.auth.http().with_bearer(&gone.access_token).post("/api/auth/sign-out", &json!({})).await;
    assert_eq!(out.status, 204, "{out:?}");

    for session in [&gone.session, &foreign.session] {
        let refused = rig.auth.auth().push_device_register(&user.id, session, ios_device(1), None);
        let refused = refused.expect_err("no live session of the user");
        assert_eq!((refused.code, refused.status), ("session_ended", 401));
    }
    assert_eq!(device_ids(&rig, &user), BTreeSet::new());
    rig.auth.auth().push_device_register(&user.id, &live.session, ios_device(1), None).expect("a live session registers");
}

/// A password change ends the other sessions of the user and keeps the one that made the change.
#[tokio::test]
async fn a_password_change_removes_the_devices_of_the_other_sessions() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    let (a, of_a) = phone(&rig, &user, 1).await;
    phone(&rig, &user, 2).await;

    let body = json!({"password": "a new password of the changer"});
    let changed = rig.auth.http().with_bearer(&a.access_token).post("/api/auth/password/change", &body).await;
    assert_eq!(changed.status, 204, "{changed:?}");
    assert_eq!(device_ids(&rig, &user), BTreeSet::from([of_a]), "B's device is gone, A's stays");
    assert_eq!(rig.send(request(users(&[&user.id]))).await, Ok(counts(1, 0, 0)));
}

/// A disable ends each session: the devices go, and an enable does not bring them back.
#[tokio::test]
async fn a_disabled_user_has_no_device() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    phone(&rig, &user, 1).await;
    let actor = ferrobase_auth::Actor::Cli { uid: ferrobase_auth::control::own_uid() };
    rig.auth.patch_user(&actor, &user.id, &json!({"disabled": true})).await.expect("a disable");
    assert_eq!(device_ids(&rig, &user), BTreeSet::new());
    rig.auth.patch_user(&actor, &user.id, &json!({"disabled": false})).await.expect("an enable");
    rig.auth.user_changes_settled().await;
    assert_unreached(&rig, &user).await;
}

/// An API token is the session of its caller: its devices go when it expires (at the sweep).
#[tokio::test]
async fn an_expired_api_token_has_no_device() {
    let rig = Rig::start(600).await;
    let user = rig.auth.make_user("member").await;
    let token = rig.auth.api_token(&user, &["read", "write"]).await;
    let id = rig.auth.auth().bearer(Some(&token)).await.expect("the token").session;
    rig.auth.auth().push_device_register(&user.id, &id, ios_device(1), None).expect("a device");
    rig.auth.auth().trim().expect("a sweep before the end");
    assert_eq!(device_ids(&rig, &user).len(), 1);
    rig.auth.clock().advance(Duration::from_secs(31 * 24 * 60 * 60));

    let refused = rig.auth.auth().push_device_register(&user.id, &id, ios_device(2), None).expect_err("an expired token");
    assert_eq!(refused.code, "session_ended");
    rig.auth.auth().trim().expect("the sweep");
    assert_eq!(device_ids(&rig, &user), BTreeSet::new());
}

/// `push.removeDevices` in the service: by user, and by device id; the other devices stay.
#[tokio::test]
async fn push_remove_devices_removes_by_user_and_by_id() {
    let rig = Rig::start(600).await;
    let (a, b) = (rig.member().await, rig.member().await);
    register(&rig.auth, &a, "ios", &hex(1));
    register(&rig.auth, &a, "android", "tok-a-android");
    let gone = register(&rig.auth, &b, "ios", &hex(2));
    let kept = register(&rig.auth, &b, "android", "tok-b-android");

    assert_eq!(guarded("the remove", rig.service.remove(users(&[&a]))).await, Ok(2));
    assert!(rig.devices(&a).is_empty());
    assert_eq!(rig.devices(&b).len(), 2);
    let unknown = "01ARZ3NDEKTSV4RRFFQ69G5FAV".to_owned();
    assert_eq!(guarded("the remove", rig.service.remove(AppPushTarget::Devices(vec![gone, unknown]))).await, Ok(1));
    let left: Vec<String> = rig.devices(&b).into_iter().map(|device| device.id).collect();
    assert_eq!(left, vec![kept]);
    assert_eq!(guarded("the remove", rig.service.remove(users(&[&a]))).await, Ok(0));
}

/// P9: the transport `capture` keeps the last 100 and writes one line for each device, with no token.
#[tokio::test]
async fn capture_keeps_the_last_100() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let (service, dir) = capture_service(&auth, 600);
    let a = member(&auth).await;
    let ios = register(&auth, &a, "ios", &hex(1));
    let android = register(&auth, &a, "android", "tok-a-android");
    assert_eq!(service.transport(), "capture");

    let answer = totals(guarded("the send", service.send(request(users(&[&a])))).await);
    assert_eq!(answer, Ok(counts(2, 0, 0)));
    let captured = service.captured();
    let mut devices: Vec<&str> = captured.iter().map(|push| push.device.as_str()).collect();
    devices.sort_unstable();
    let mut expected = [ios.as_str(), android.as_str()];
    expected.sort_unstable();
    assert_eq!(devices, expected);
    assert!(captured.iter().all(|push| push.user == a));
    let file = dir.path().join("captured-push.jsonl");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 2);
    assert!(!text.contains(&hex(1)) && !text.contains("tok-a-android"), "no token in the file: {text}");
    assert!(!serde_json::to_string(&captured).unwrap().contains("tok-a-android"));
}
