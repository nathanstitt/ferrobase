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

fn has(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|window| window == part)
}

#[test]
fn c6_each_control_character_is_escaped_in_text() {
    let data = filled(now_ms(), |_| {
        tracing::warn!(bs = "a\u{8}b", "c6\rcr\u{8}bs\u{9b}c1\u{202e}bidi\u{2028}ls\u{2029}ps\\forged\u{7f}del");
        tracing::warn!("c6-second \\u{{1b}} literal");
    });
    let output = logs(data.path(), &[]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let out = &output.stdout;
    for (name, bytes) in [
        ("CR", &b"\r"[..]),
        ("BS", &b"\x08"[..]),
        ("DEL", &b"\x7f"[..]),
        ("C1", "\u{9b}".as_bytes()),
        ("bidi", "\u{202e}".as_bytes()),
        ("U+2028", "\u{2028}".as_bytes()),
        ("U+2029", "\u{2029}".as_bytes()),
    ] {
        assert!(!has(out, bytes), "{name} is printed raw: {}", text(out));
    }
    let printed = text(out);
    assert_eq!(printed.lines().count(), 2, "{printed}");
    assert!(printed.contains("ps\\\\forged"), "a backslash is doubled: {printed}");
    assert!(printed.contains("c6-second \\\\u{1b} literal"), "a literal escape text differs from an escaped control: {printed}");
    assert!(printed.contains("\\u{2028}") && printed.contains("\\u{9b}") && printed.contains("\\r"), "{printed}");
}

#[test]
fn c7_json_escapes_control_characters() {
    let data = filled(now_ms(), |_| tracing::warn!(t = "f\u{1}g", "c7\u{1}ctl\u{7f}del\u{9b}c1\u{2028}ls"));
    let output = logs(data.path(), &["--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    for raw in [&b"\x01"[..], &b"\x7f"[..], "\u{9b}".as_bytes(), "\u{2028}".as_bytes()] {
        assert!(!has(&output.stdout, raw), "a control character is printed raw: {}", text(&output.stdout));
    }
    let printed = text(&output.stdout);
    assert!(printed.contains("\\u0001") && printed.contains("\\u007f") && printed.contains("\\u2028"), "{printed}");
    let value: serde_json::Value = serde_json::from_str(&printed).unwrap();
    assert_eq!(value["lines"][0]["message"], "c7\u{1}ctl\u{7f}del\u{9b}c1\u{2028}ls");
}

#[test]
fn c8_since_takes_only_the_named_forms() {
    let data = filled(now_ms(), four);
    for since in ["now", "2026-12-13", "2460000", "10x"] {
        let output = logs(data.path(), &["--since", since]);
        assert_eq!(output.status.code(), Some(1), "{since}");
        assert!(text(&output.stderr).contains("--since"), "{since}: {}", text(&output.stderr));
        assert!(output.stdout.is_empty());
    }
    let output = logs(data.path(), &["--since", "2020-01-01T00:00:00Z"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout).lines().count(), 4);
}

#[test]
fn c9_a_db_directory_that_others_can_write() {
    let data = filled(now_ms(), |_| tracing::warn!("c9-secret-marker"));
    let db = data.path().join("db");
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o777)).unwrap();
    let output = logs(data.path(), &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("db"), "{}", text(&output.stderr));
    assert!(!text(&output.stdout).contains("c9-secret-marker"));
}
