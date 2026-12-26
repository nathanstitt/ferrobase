//! The capture transport of part 1e-7 (Task 5): the file, its mode, the ring, and no device token.
//!
//! Test rules: no sleep, no poll with a deadline, no upper bound on time (the one time bound is `HANG_GUARD`, on a
//! failure path), no random input. Each data directory is a 0700 tempdir; the clock is a `TestClock`. The umask is 002
//! (the Linux build machine): the mode is set on create.
#![cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::Path;
use std::sync::Arc;

use ferrobase_data::TestClock;
use ferrobase_push::capture::{CAPTURE_FILE, Capture, CapturedPush, KEPT};
use ferrobase_push::message::{MessageParts, PushMessage};
use ferrobase_push::pusher::{PushLimits, PushTarget, Pusher, Transport};
use ferrobase_push::{Delivery, Environment, Platform};
use ferrobase_sync::test_support::HANG_GUARD;
use nix::sys::stat::{Mode, umask};
use nix::unistd::mkfifo;
use serde_json::{Value, json};
use zeroize::Zeroizing;

const T0: i64 = 1_700_000_000_000;
const IOS_TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ANDROID_TOKEN: &str = "tok-c1";
const M3_BODY: &str = r#"{"message":{"token":"tok-c1","notification":{"title":"Hi","body":"There"},"data":{"room":"r1"},"android":{"priority":"HIGH","ttl":"60s","collapse_key":"c1","notification":{"sound":"ping.caf","notification_count":3}}}}"#;

fn with_umask_002() {
    umask(Mode::from_bits_truncate(0o002));
}

fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).expect("the metadata").permissions().mode() & 0o777
}

fn message() -> PushMessage {
    PushMessage::new(MessageParts {
        title: Some("Hi".into()),
        body: Some("There".into()),
        data: [("room".to_owned(), "r1".to_owned())].into_iter().collect(),
        badge: Some(3),
        sound: Some("ping.caf".into()),
        collapse_key: Some("c1".into()),
        tag: None,
        ttl_seconds: Some(60),
    })
    .expect("the message of M1 and M3")
}

fn target(id: &str, platform: Platform, environment: Environment, token: &str) -> PushTarget {
    PushTarget {
        id: id.into(),
        user: "u1".into(),
        platform,
        environment,
        bundle: "org.example.app".into(),
        token: Zeroizing::new(token.into()),
    }
}

fn pusher(capture: &Arc<Capture>) -> Pusher {
    Pusher::new(Transport::Capture(Arc::clone(capture)), Arc::new(TestClock::at(T0)), PushLimits::default())
}

fn lines_of(capture: &Capture) -> Vec<String> {
    let text = std::fs::read_to_string(capture.path()).expect("the capture file");
    text.lines().map(str::to_owned).collect()
}

#[tokio::test]
async fn c1_a_capture_line_for_each_device_and_no_token() {
    with_umask_002();
    let dir = ferrobase_testlog::private_tempdir();
    let capture = Arc::new(Capture::open(dir.path()).expect("the capture"));
    let outcomes = pusher(&capture)
        .push(
            &message(),
            vec![
                target("d-ios", Platform::Ios, Environment::Sandbox, IOS_TOKEN),
                target("d-android", Platform::Android, Environment::Production, ANDROID_TOKEN),
            ],
        )
        .await;
    assert_eq!(outcomes.iter().map(|outcome| outcome.delivery).collect::<Vec<_>>(), [Delivery::Sent, Delivery::Sent]);
    assert_eq!(capture.path(), dir.path().join(CAPTURE_FILE));
    assert_eq!(mode_of(capture.path()), 0o600);

    let lines = lines_of(&capture);
    assert_eq!(lines.len(), 2);
    // The devices of one send are delivered at the same time, so the order of their lines is not a contract: each line
    // is found by its device.
    let parsed: Vec<Value> = lines.iter().map(|line| serde_json::from_str(line).expect("a JSON line")).collect();
    let by_device = |device: &str| parsed.iter().find(|line| line["device"] == device).expect("a line of the device").clone();
    let (ios, android) = (by_device("d-ios"), by_device("d-android"));
    let apns_body: Value =
        serde_json::from_str(r#"{"aps":{"alert":{"title":"Hi","body":"There"},"badge":3,"sound":"ping.caf"},"room":"r1"}"#).expect("M1");
    assert_eq!(
        ios,
        json!({
            "at": T0, "device": "d-ios", "user": "u1", "platform": "ios", "environment": "sandbox", "bundle": "org.example.app",
            "payload": {
                "headers": {
                    "apns-push-type": "alert", "apns-priority": "10", "apns-expiration": "1700000060", "apns-collapse-id": "c1"
                },
                "body": apns_body,
            },
        })
    );
    let mut fcm: Value = serde_json::from_str(M3_BODY).expect("M3");
    let fcm_message = fcm["message"].take();
    let mut expected_message = fcm_message.clone();
    expected_message.as_object_mut().expect("an object").remove("token");
    assert_eq!(android["payload"], expected_message);
    assert_eq!(android["platform"], "android");
    assert_eq!(android["environment"], "production");

    let kept = capture.last();
    assert_eq!(kept.len(), 2);
    for text in lines.iter().cloned().chain(kept.iter().map(|push| serde_json::to_string(push).expect("JSON"))) {
        assert!(!text.contains("aaaa"), "an iOS token in a capture");
        assert!(!text.contains(ANDROID_TOKEN), "an Android token in a capture");
    }
    // `Debug` of a captured push shows no payload value. The kept pushes have the order of the lines (not a contract), so
    // the iOS push is found by its device.
    let kept_ios = kept.iter().find(|push| push.device == "d-ios").expect("the kept push of the device");
    let debug = format!("{kept_ios:?}");
    assert!(debug.contains("d-ios"));
    assert!(!debug.contains("There") && !debug.contains("Hi\"") && !debug.contains("r1"), "a payload value in Debug: {debug}");
}

#[tokio::test]
async fn c2_the_ring_keeps_100() {
    with_umask_002();
    let dir = ferrobase_testlog::private_tempdir();
    let capture = Arc::new(Capture::open(dir.path()).expect("the capture"));
    let pusher = pusher(&capture);
    let message = message();
    for number in 0..=KEPT {
        let outcomes = pusher.push(&message, vec![target(&format!("d{number}"), Platform::Ios, Environment::Production, IOS_TOKEN)]).await;
        assert_eq!(outcomes[0].delivery, Delivery::Sent);
    }
    let kept = capture.last();
    assert_eq!(kept.len(), KEPT);
    assert_eq!(kept[0].device, "d1");
    assert_eq!(kept[KEPT - 1].device, format!("d{KEPT}"));
    assert_eq!(lines_of(&capture).len(), KEPT + 1);
    assert_eq!(pusher.captured(), kept);
    assert_eq!(pusher.transport_name(), "capture");
}

#[test]
fn c3_a_link_is_refused_and_a_mode_is_set() {
    with_umask_002();
    let dir = ferrobase_testlog::private_tempdir();
    let real = dir.path().join("elsewhere");
    std::fs::write(&real, "").expect("a real file");
    symlink(&real, dir.path().join(CAPTURE_FILE)).expect("a link");
    assert!(Capture::open(dir.path()).is_err(), "a link must be refused");
    assert_eq!(std::fs::read_to_string(&real).expect("the target"), "", "the target of the link stays as it was");

    let other = ferrobase_testlog::private_tempdir();
    let path = other.path().join(CAPTURE_FILE);
    std::fs::write(&path, "").expect("an existing file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("mode 0644");
    assert_eq!(mode_of(&path), 0o644);
    let capture = Capture::open(other.path()).expect("an existing file opens");
    assert_eq!(mode_of(capture.path()), 0o600);

    let fresh = ferrobase_testlog::private_tempdir();
    let capture = Capture::open(fresh.path()).expect("a new file");
    assert_eq!(mode_of(capture.path()), 0o600, "a new file gets 0600 under umask 002");
}

#[test]
fn c4_a_write_goes_to_the_file_and_to_the_ring() {
    let dir = ferrobase_testlog::private_tempdir();
    let capture = Capture::open(dir.path()).expect("the capture");
    let push = CapturedPush {
        at: T0,
        device: "d1".into(),
        user: "u1".into(),
        platform: "ios",
        environment: "production",
        bundle: "b".into(),
        payload: json!({}),
    };
    capture.write(push.clone()).expect("a write");
    assert_eq!(capture.last(), vec![push]);
    assert_eq!(lines_of(&capture).len(), 1);
}

fn short(id: &str) -> CapturedPush {
    CapturedPush {
        at: T0,
        device: id.into(),
        user: "u1".into(),
        platform: "ios",
        environment: "production",
        bundle: "b".into(),
        payload: json!({}),
    }
}

fn line_size() -> u64 {
    serde_json::to_string(&short("d1")).expect("JSON").len() as u64 + 1
}

#[test]
fn c5_a_file_that_is_not_regular_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let path = dir.path().join(CAPTURE_FILE);
    mkfifo(&path, Mode::from_bits_truncate(0o600)).expect("a FIFO");
    // A reader makes the open of a FIFO succeed: only the check of the file type refuses it. The reader goes first.
    let reader = std::fs::OpenOptions::new().read(true).custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits()).open(&path).expect("a reader");
    assert!(Capture::open(dir.path()).is_err(), "a FIFO with a reader");
    drop(reader);

    // With no reader a blocking open would wait for ever: the open must return, and refuse.
    let (sender, receiver) = std::sync::mpsc::channel();
    let data = dir.path().to_owned();
    ferrobase_spawn::spawn_thread(move || {
        let _ = sender.send(Capture::open(&data).is_err());
    });
    let refused = receiver.recv_timeout(HANG_GUARD).expect("the open of a FIFO returned");
    assert!(refused, "a FIFO with no reader");

    let other = ferrobase_testlog::private_tempdir();
    std::fs::create_dir(other.path().join(CAPTURE_FILE)).expect("a directory");
    assert!(Capture::open(other.path()).is_err(), "a directory");
}

#[test]
fn c5_a_hard_link_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let outside = ferrobase_testlog::private_tempdir();
    let target = outside.path().join("elsewhere.txt");
    std::fs::write(&target, "kept\n").expect("a file");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).expect("mode");
    std::fs::hard_link(&target, dir.path().join(CAPTURE_FILE)).expect("a hard link");
    assert!(Capture::open(dir.path()).is_err(), "a file with two links");
    assert_eq!(std::fs::read_to_string(&target).expect("the text"), "kept\n");
    assert_eq!(mode_of(&target), 0o644, "the mode of the linked file did not change");

    // The twin: a file with one link is opened.
    let other = ferrobase_testlog::private_tempdir();
    std::fs::write(other.path().join(CAPTURE_FILE), "").expect("a file");
    assert!(Capture::open(other.path()).is_ok(), "a file with one link");
}

#[test]
fn c6_the_file_rotates_at_the_cap() {
    with_umask_002();
    let dir = ferrobase_testlog::private_tempdir();
    let capture = Capture::open_with_cap(dir.path(), line_size() * 2).expect("the capture");
    let old = dir.path().join(format!("{CAPTURE_FILE}.1"));
    let devices = |path: &Path| -> Vec<String> {
        std::fs::read_to_string(path)
            .expect("a file")
            .lines()
            .map(|text| serde_json::from_str::<Value>(text).expect("JSON")["device"].as_str().expect("a device").to_owned())
            .collect()
    };
    for id in ["d1", "d2"] {
        capture.write(short(id)).expect("a write");
    }
    assert!(!old.exists(), "two lines fit the cap");
    capture.write(short("d3")).expect("a write that rotates");
    assert_eq!(devices(&old), ["d1", "d2"]);
    assert_eq!(devices(capture.path()), ["d3"]);
    assert_eq!(mode_of(&old), 0o600);
    assert_eq!(mode_of(capture.path()), 0o600, "the new file gets 0600 under umask 002");
    for id in ["d4", "d5"] {
        capture.write(short(id)).expect("a write");
    }
    assert_eq!(devices(&old), ["d3", "d4"], "the old .1 is replaced");
    assert_eq!(devices(capture.path()), ["d5"]);
    assert_eq!(capture.last().len(), 5, "the ring does not follow the files");
}

#[tokio::test]
async fn c7_a_failed_write_is_a_failed_capture() {
    let dir = ferrobase_testlog::private_tempdir();
    let capture = Arc::new(Capture::open_with_cap(dir.path(), line_size()).expect("the capture"));
    // A directory at the old-file path makes the rotation fail.
    std::fs::create_dir(dir.path().join(format!("{CAPTURE_FILE}.1"))).expect("a directory");
    let pusher = pusher(&capture);
    let message = message();
    let first = pusher.push(&message, vec![target("d1", Platform::Ios, Environment::Production, IOS_TOKEN)]).await;
    assert_eq!(first[0].delivery, Delivery::Sent);
    let second = pusher.push(&message, vec![target("d2", Platform::Ios, Environment::Production, IOS_TOKEN)]).await;
    assert_eq!(second[0].delivery, Delivery::Failed("capture"));
    assert_eq!(capture.last().len(), 1, "a push that was not written is not kept");
}
