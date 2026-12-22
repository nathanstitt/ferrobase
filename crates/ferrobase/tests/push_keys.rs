//! The keys `push.*` (plan 1e-7, Task 7, a security task): the values and their refusals, the env names, and the two
//! secrets that never reach a file, a message or a `Debug` text.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time, no random input.
use std::{os::unix::fs::PermissionsExt as _, path::Path, process::Command};

use ferrobase::{
    AuthStart,
    push_settings::{PushSettings, PushTransport},
    serve_settings,
};
use ferrobase_push::apns::ApnsConfig;

/// A start whose data directory holds `ferrobase.toml` with `text` (mode 0600).
fn config(dir: &Path, text: &str) -> AuthStart {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], env_file: None, config: None, ..Default::default() }
}

fn resolve(data: &Path, text: &str) -> anyhow::Result<PushSettings> {
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(data, None, None, &config(data, text))?;
    layers.check(&registry)?;
    PushSettings::resolve(&layers, &registry)
}

const APNS: &str = "[push.apns]\nteamId = \"ABCDE12345\"\nkeyId = \"KEYID12345\"\ntopic = \"org.example.app\"\n";

/// K1: with no key the transport is capture, there are no APNs keys, and the rate is 600.
#[test]
fn the_defaults() {
    let dir = ferrobase_testlog::private_tempdir();
    let settings = resolve(dir.path(), "").unwrap();
    assert_eq!(settings.transport, PushTransport::Capture);
    assert_eq!(settings.apns, None);
    assert_eq!(settings.sends_per_minute, 600);
    assert_eq!(settings, PushSettings::default());
    assert_eq!(settings.apns_topic(), None);
}

/// K2: the three keys of APNs go together; each bad value is refused with the key and its source, and no value.
#[test]
fn apns_keys_go_together() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path();
    let all = resolve(data, APNS).unwrap();
    assert_eq!(all.apns, Some(ApnsConfig { team_id: "ABCDE12345".into(), key_id: "KEYID12345".into(), topic: "org.example.app".into() }));
    assert_eq!(all.apns_topic(), Some("org.example.app"));

    let error = format!("{:#}", resolve(data, "[push.apns]\nteamId = \"ABCDE12345\"\n").unwrap_err());
    assert!(error.contains("push.apns.keyId"), "the first missing key: {error}");
    assert!(error.contains("push.apns.teamId") && error.contains("ferrobase.toml"), "the source of a key that is set: {error}");
    assert!(!error.contains("ABCDE12345"), "no value: {error}");
    let error = format!("{:#}", resolve(data, "[push.apns]\nkeyId = \"KEYID12345\"\ntopic = \"org.example.app\"\n").unwrap_err());
    assert!(error.contains("push.apns.teamId"), "{error}");

    let bad = [
        // Lower case; the value is not `team`, as the name of the key holds that word.
        (APNS.replace("ABCDE12345", "abcde12345"), "push.apns.teamId", "abcde12345"),
        (APNS.replace("KEYID12345", "KEYID123456"), "push.apns.keyId", "KEYID123456"),
        (APNS.replace("org.example.app", "a/b"), "push.apns.topic", "a/b"),
    ];
    for (text, key, value) in &bad {
        let error = format!("{:#}", resolve(data, text).expect_err(key));
        assert!(error.contains(key), "{key}: {error}");
        assert!(error.contains("ferrobase.toml"), "the source of {key}: {error}");
        assert!(!error.contains(value), "a value in the message of {key}: {error}");
    }
}

/// K3: the transport and the rate; `send` with no APNs key is accepted (the keys are checked at the start).
#[test]
fn transport_and_rate() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path();
    let error = format!("{:#}", resolve(data, "[push]\ntransport = \"fax\"\n").unwrap_err());
    assert!(error.contains("push.transport") && error.contains("ferrobase.toml") && !error.contains("fax"), "{error}");
    for rate in ["0", "100001"] {
        let error = format!("{:#}", resolve(data, &format!("[push]\nsendsPerMinute = {rate}\n")).expect_err(rate));
        assert!(error.contains("push.sendsPerMinute") && error.contains("ferrobase.toml"), "{rate}: {error}");
    }
    let send = resolve(data, "[push]\ntransport = \"send\"\nsendsPerMinute = 100000\n").unwrap();
    assert_eq!((send.transport, send.apns, send.sends_per_minute), (PushTransport::Send, None, 100_000));
    let capture = resolve(data, "[push]\ntransport = \"capture\"\nsendsPerMinute = 1\n").unwrap();
    assert_eq!((capture.transport, capture.sends_per_minute), (PushTransport::Capture, 1));
}

/// K4: a secret in the file stops `config show` with the message of 1e-1, and not with the value.
#[test]
fn a_secret_in_the_file_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    for (text, key, env_name) in [
        ("[push.apns]\nkey = \"mk-k4-x\"\n", "push.apns.key", "FERROBASE_PUSH_APNS_KEY"),
        ("[push.fcm]\nserviceAccount = \"mk-k4-x\"\n", "push.fcm.serviceAccount", "FERROBASE_PUSH_FCM_SERVICE_ACCOUNT"),
    ] {
        config(&data, text);
        let output = Command::new(env!("CARGO_BIN_EXE_ferrobase"))
            .args(["config", "show", "--config"])
            .arg(data.join("ferrobase.toml"))
            .arg("--data")
            .arg(&data)
            .args(["--public-url", "https://a.example"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{key}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(key) && stderr.contains(env_name) && stderr.contains("ferrobase config secret set"), "{key}: {stderr}");
        assert!(!stderr.contains("mk-k4-x") && !String::from_utf8_lossy(&output.stdout).contains("mk-k4-x"), "{key}: {stderr}");
    }
}

/// K5: the env names of the keys; a near name is refused and named; the value of a secret is never printed.
#[test]
fn the_env_names() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let show = |name: &str, value: &str| {
        Command::new(env!("CARGO_BIN_EXE_ferrobase"))
            .args(["config", "show", "--data"])
            .arg(&data)
            .args(["--public-url", "https://a.example"])
            .env(name, value)
            .output()
            .unwrap()
    };
    let output = show("FERROBASE_PUSH_TRANSPORT", "send");
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|line| line == "push.transport = \"send\"  # FERROBASE_PUSH_TRANSPORT of the process environment"),
        "{stdout}"
    );
    let output = show("FERROBASE_PUSH_TRANSPORTS", "send");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("FERROBASE_PUSH_TRANSPORTS"), "{}", String::from_utf8_lossy(&output.stderr));
    let output = show("FERROBASE_PUSH_APNS_KEY", "mk-k5-value");
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.lines().any(|line| line.starts_with("push.apns.key: secret  # FERROBASE_PUSH_APNS_KEY")), "{stdout}");
    assert!(!stdout.contains("mk-k5") && !String::from_utf8_lossy(&output.stderr).contains("mk-k5"));
}

/// `Debug` holds the transport and the rate only.
#[test]
fn debug_holds_no_value() {
    let dir = ferrobase_testlog::private_tempdir();
    let settings = resolve(dir.path(), APNS).unwrap();
    let text = format!("{settings:?}");
    assert!(text.contains("Capture") && text.contains("600"), "{text}");
    for value in ["ABCDE12345", "KEYID12345", "org.example.app"] {
        assert!(!text.contains(value), "{text}");
    }
}
