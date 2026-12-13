//! `ferrobase logs` with the real binary (Task 3 of part 1e-4).

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_log::database::DatabaseConfig;
use ferrobase_log::layer::Delivery;
use tempfile::TempDir;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;

fn data_dir() -> TempDir {
    tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap()
}

/// A data directory whose log database holds the lines of `work`, written by a delivery that is stopped.
fn filled(start_ms: i64, work: impl FnOnce(&TestClock)) -> TempDir {
    let data = data_dir();
    let clock = TestClock::at(start_ms);
    ferrobase_testlog::keep_call_sites_open();
    let (delivery, parts) = Delivery::new(Arc::new(clock.clone()));
    let subscriber = tracing_subscriber::registry().with(parts);
    tracing::subscriber::with_default(subscriber, || {
        delivery.open_database(data.path(), DatabaseConfig { level: LevelFilter::TRACE, keep_days: 14 }).unwrap();
        work(&clock);
        delivery.flush();
        delivery.stop();
    });
    data
}

fn four(clock: &TestClock) {
    tracing::info!("a1");
    clock.advance(Duration::from_secs(60));
    tracing::warn!(title = "grep-me", "a2");
    clock.advance(Duration::from_secs(60));
    tracing::error!("a3");
    clock.advance(Duration::from_secs(60));
    tracing::debug!("a4");
}

fn now_ms() -> i64 {
    i64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

fn logs(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ferrobase")).arg("logs").arg("--data").arg(data).args(args).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[test]
fn c1_text_with_escapes() {
    let data = filled(now_ms(), |_| {
        tracing::warn!(t = "x\u{7}y", "esc-\u{1b}[31m-marker\nsecond");
    });
    let output = logs(data.path(), &[]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(!output.stdout.contains(&0x1b), "no escape byte");
    assert!(!output.stdout.contains(&0x07), "no bell byte");
    let out = text(&output.stdout);
    assert!(out.contains("esc-") && out.contains("marker"), "{out}");
    let marked: Vec<&str> = out.lines().filter(|line| line.contains("marker")).collect();
    assert_eq!(marked.len(), 1, "one printed line: {out}");
    assert!(marked[0].contains("second"), "the whole message is on that line: {out}");
}

#[test]
fn c2_json_shape() {
    let data = filled(now_ms(), four);
    let output = logs(data.path(), &["--json", "--limit", "2"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["more"], true);
    let lines = value["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    for line in lines {
        let mut keys: Vec<&str> = line.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["at", "fields", "id", "level", "message", "requestId", "spans", "target"]);
    }
    assert_eq!(lines[0]["message"], "a3");
    assert_eq!(lines[1]["message"], "a4");
}

#[test]
fn c3_no_log_database() {
    let data = data_dir();
    let output = logs(data.path(), &[]);
    assert_eq!(output.status.code(), Some(1));
    let err = text(&output.stderr);
    assert!(err.contains("no log database at") && err.contains(&data.path().display().to_string()), "{err}");
    assert!(!data.path().join("db").exists(), "the command made no db directory");

    let json = logs(data.path(), &["--json"]);
    assert_eq!(json.status.code(), Some(1));
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "logs_failed");

    let gone = data.path().join("not-here");
    let output = logs(&gone, &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!gone.exists(), "the command made no data directory");
}

#[test]
fn c4_the_flags() {
    let data = filled(now_ms(), four);
    let output = logs(data.path(), &["--level", "warn", "--grep", "grep-me", "--since", "7d"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let out = text(&output.stdout);
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains("a2") && out.contains("title=\"grep-me\""), "{out}");

    let output = logs(data.path(), &["--level", "off"]);
    assert!(matches!(output.status.code(), Some(1 | 2)));
    assert!(text(&output.stderr).contains("--level takes error, warn, info, debug or trace"), "{}", text(&output.stderr));

    let output = logs(data.path(), &["--limit", "0"]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn c5_a_file_that_others_can_read() {
    let data = filled(now_ms(), |_| tracing::warn!("c5-secret-marker"));
    let file = data.path().join("db").join("logs.sqlite");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let output = logs(data.path(), &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("logs.sqlite"), "{}", text(&output.stderr));
    assert!(!text(&output.stdout).contains("c5-secret-marker"));
    assert!(!text(&output.stderr).contains("c5-secret-marker"));
}
