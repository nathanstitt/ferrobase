//! The keys `upgrades.*` and the windows that they name (Task 2 of lane D). Each time is a value of the test.
use std::{os::unix::fs::PermissionsExt as _, path::Path};

use chrono::{TimeZone as _, Utc};
use ferrobase::{
    AuthStart, ServerCodeFlags, SyncSettings,
    serve_settings::{self, ServeGiven},
    upgrade_settings::{ResultJob, UpgradeSettings, Window, WindowAt},
};

use crate::dev_server::{dev_command, dev_copy, start_dev_command};

/// One start: an app with `upgrades` as `ferrobase.upgrades` of its `package.json`, an empty data directory, and the
/// flags of the public URL.
struct Scene {
    dir: tempfile::TempDir,
    start: AuthStart,
}

impl Scene {
    fn new(upgrades: Option<serde_json::Value>) -> Scene {
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::create_dir(dir.path().join("app")).unwrap();
        std::fs::create_dir(dir.path().join("data")).unwrap();
        let package = match upgrades {
            Some(upgrades) => serde_json::json!({ "ferrobase": { "upgrades": upgrades } }),
            None => serde_json::json!({}),
        };
        std::fs::write(dir.path().join("app/package.json"), package.to_string()).unwrap();
        let start = AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], ..Default::default() };
        Scene { dir, start }
    }

    fn private_file(&self, name: &str, text: &str) {
        let path = self.dir.path().join("data").join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn set(&mut self, key: &str, value: &str) {
        self.start.set.push((key.into(), value.into()));
    }

    /// The settings, as a start reads them.
    fn read(&self) -> anyhow::Result<UpgradeSettings> {
        let app = self.dir.path().join("app");
        let data = self.dir.path().join("data");
        let read = serve_settings::read(
            &ServeGiven::default(),
            ServerCodeFlags::default(),
            self.start.clone(),
            (&data, Path::new(&app), None),
            serve_settings::registry().unwrap(),
            SyncSettings::default(),
        )?;
        Ok(read.settings.upgrades)
    }

    fn refusal(&self) -> String {
        format!("{:#}", self.read().expect_err("the start refuses the value"))
    }
}

fn window(text: &str) -> Window {
    Window::parse(text).unwrap_or_else(|| panic!("{text} is a window"))
}

fn settings(text: &str, zone: chrono_tz::Tz) -> UpgradeSettings {
    UpgradeSettings { window: window(text), zone, ..UpgradeSettings::default() }
}

fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, 0).unwrap().timestamp_millis()
}

fn all_set() -> UpgradeSettings {
    UpgradeSettings {
        auto: true,
        window: window("22:30-01:15"),
        zone: chrono_tz::Europe::Berlin,
        result_job: Some(ResultJob { package: "crm".into(), job: "upgraded".into() }),
    }
}

const ALL: [(&str, &str); 4] = [
    ("upgrades.auto", "on"),
    ("upgrades.window", "22:30-01:15"),
    ("upgrades.timeZone", "Europe/Berlin"),
    ("upgrades.resultJob", "crm.upgraded"),
];

#[test]
fn the_defaults_are_off_three_to_five_utc() {
    let read = Scene::new(None).read().unwrap();
    assert_eq!(read, UpgradeSettings::default());
    assert!(!read.auto);
    assert_eq!(read.window, window("03:00-05:00"));
    assert_eq!(read.zone, chrono_tz::UTC);
    assert_eq!(read.result_job, None);
    assert_eq!(
        read.window_at(utc(2027, 1, 10, 4, 0)),
        WindowAt::Inside { start_ms: utc(2027, 1, 10, 3, 0), end_ms: utc(2027, 1, 10, 5, 0) }
    );
}

#[test]
fn each_value_parses_from_each_source() {
    let mut flag = Scene::new(None);
    for (key, value) in ALL {
        flag.set(key, value);
    }
    assert_eq!(flag.read().unwrap(), all_set(), "flag");

    let env = Scene::new(None);
    env.private_file(
        ".env",
        "FERROBASE_UPGRADES_AUTO=on\nFERROBASE_UPGRADES_WINDOW=22:30-01:15\nFERROBASE_UPGRADES_TIME_ZONE=Europe/Berlin\nFERROBASE_UPGRADES_RESULT_JOB=crm.upgraded\n",
    );
    assert_eq!(env.read().unwrap(), all_set(), "env");

    let file = Scene::new(None);
    file.private_file(
        "ferrobase.toml",
        "[upgrades]\nauto = \"on\"\nwindow = \"22:30-01:15\"\ntimeZone = \"Europe/Berlin\"\nresultJob = \"crm.upgraded\"\n",
    );
    assert_eq!(file.read().unwrap(), all_set(), "file");

    let package = Scene::new(Some(serde_json::json!({
        "auto": "on", "window": "22:30-01:15", "timeZone": "Europe/Berlin", "resultJob": "crm.upgraded"
    })));
    assert_eq!(package.read().unwrap(), all_set(), "package.json");

    let mut off = Scene::new(Some(serde_json::json!({ "auto": "on" })));
    off.set("upgrades.auto", "off");
    assert!(!off.read().unwrap().auto, "a flag wins over package.json");
}

#[test]
fn a_wrong_value_is_invalid_config_and_names_no_value() {
    let too_long = format!("crm.{}", "a".repeat(65));
    let wrong = [
        ("auto", "yes"),
        ("window", "03:00-03:00"),
        ("window", "3-5"),
        ("window", "24:00-01:00"),
        ("window", "01:60-02:00"),
        ("timeZone", "Mars/Base"),
        ("resultJob", "crm"),
        ("resultJob", "Bad.x"),
        ("resultJob", "crm.Done"),
        ("resultJob", "crm."),
        ("resultJob", &too_long),
    ];
    for (name, value) in wrong {
        let key = format!("upgrades.{name}");
        let error = Scene::new(Some(serde_json::json!({ name: value }))).refusal();
        assert!(error.starts_with("invalid_config: ") && error.contains(&key) && error.contains("package.json"), "{key}={value}: {error}");
        assert!(!error.contains(&format!("{value:?}")) && !error.contains(&format!(" {value} ")), "{key}={value}: {error}");
        let mut flag = Scene::new(None);
        flag.set(&key, value);
        let error = flag.refusal();
        assert!(error.contains(&key) && error.contains("--set"), "{key}={value}: {error}");
    }
    let error = Scene::new(Some(serde_json::json!({ "auto": true }))).refusal();
    assert!(error.contains("upgrades.auto"), "{error}");
    let error = Scene::new(Some(serde_json::json!({ "nope": "secret-text" }))).refusal();
    assert!(error.contains("ferrobase.upgrades.nope") && !error.contains("secret-text"), "{error}");
    let error = Scene::new(Some(serde_json::json!("secret-text"))).refusal();
    assert!(error.contains("ferrobase.upgrades") && !error.contains("secret-text"), "{error}");
}

/// The job part is a job name of the registry, and it can hold dots: the value splits at the first one.
#[test]
fn a_result_job_has_the_name_rule_of_a_job() {
    let longest = "a".repeat(64);
    for job in ["sync-done", "a.b", "a:b_2", &longest] {
        let read = Scene::new(Some(serde_json::json!({ "resultJob": format!("crm.{job}") }))).read();
        let expected = ResultJob { package: "crm".into(), job: job.into() };
        assert_eq!(read.map(|upgrades| upgrades.result_job).map_err(|error| error.to_string()), Ok(Some(expected)), "{job}");
    }
}

#[test]
fn a_window_across_midnight_holds_both_sides() {
    let upgrades = settings("22:00-02:00", chrono_tz::UTC);
    let tenth = WindowAt::Inside { start_ms: utc(2027, 1, 10, 22, 0), end_ms: utc(2027, 1, 11, 2, 0) };
    assert_eq!(upgrades.window_at(utc(2027, 1, 10, 23, 0)), tenth);
    assert_eq!(upgrades.window_at(utc(2027, 1, 11, 1, 0)), tenth);
    assert_eq!(upgrades.window_at(utc(2027, 1, 10, 22, 0)), tenth, "the start is in the window");
    assert_eq!(upgrades.window_at(utc(2027, 1, 10, 12, 0)), WindowAt::Before { start_ms: utc(2027, 1, 10, 22, 0) });
    assert_eq!(upgrades.window_at(utc(2027, 1, 11, 2, 0)), WindowAt::Before { start_ms: utc(2027, 1, 11, 22, 0) }, "the end is not");
}

#[test]
fn a_start_in_a_dst_gap_moves_to_the_first_valid_minute() {
    // Europe/Berlin goes from 02:00 to 03:00 local at 01:00 UTC on 2027-03-28.
    let upgrades = settings("02:30-04:00", chrono_tz::Europe::Berlin);
    let start_ms = utc(2027, 3, 28, 1, 0);
    assert_eq!(upgrades.window_at(utc(2027, 3, 28, 0, 0)), WindowAt::Before { start_ms });
    assert_eq!(upgrades.window_at(start_ms), WindowAt::Inside { start_ms, end_ms: utc(2027, 3, 28, 2, 30) });
}

#[test]
fn a_repeated_local_time_uses_its_first_instance() {
    // Europe/Berlin goes from 03:00 back to 02:00 local at 01:00 UTC on 2027-10-31.
    let upgrades = settings("02:30-04:00", chrono_tz::Europe::Berlin);
    let start_ms = utc(2027, 10, 31, 0, 30);
    assert_eq!(upgrades.window_at(utc(2027, 10, 31, 0, 0)), WindowAt::Before { start_ms });
    assert_eq!(upgrades.window_at(utc(2027, 10, 31, 1, 30)), WindowAt::Inside { start_ms, end_ms: utc(2027, 10, 31, 2, 0) });
}

#[test]
fn auto_on_from_package_json_warns_once() {
    let package = Scene::new(Some(serde_json::json!({ "auto": "on" })));
    let (captured, read) = ferrobase_testlog::capture(|| package.read().unwrap());
    let warns: Vec<_> = captured.events.iter().filter(|event| event.field("event") == Some("auto_upgrades_on")).collect();
    assert_eq!(warns.len(), 1, "{:?}", captured.events);
    assert_eq!((warns[0].field("key"), warns[0].field("source")), (Some("upgrades.auto"), Some("package.json")));
    // The write path reads the keys again: no second line.
    let registry = serve_settings::registry().unwrap();
    let app = package.dir.path().join("app");
    let layers = serve_settings::layers(&package.dir.path().join("data"), Some(&app), None, &package.start).unwrap();
    let (captured, again) = ferrobase_testlog::capture(|| UpgradeSettings::resolve(&layers, &registry).unwrap());
    assert_eq!(again, read);
    assert!(!captured.events.iter().any(|event| event.field("event") == Some("auto_upgrades_on")), "{:?}", captured.events);

    let mut flag = Scene::new(None);
    flag.set("upgrades.auto", "on");
    let (captured, read) = ferrobase_testlog::capture(|| flag.read().unwrap());
    assert!(read.auto);
    assert!(!captured.events.iter().any(|event| event.field("event") == Some("auto_upgrades_on")), "{:?}", captured.events);

    // A stored value warns too.
    let mut stored_layers = serve_settings::layers(&flag.dir.path().join("data"), None, None, &AuthStart::default()).unwrap();
    stored_layers.stored.insert("upgrades.auto".into(), ferrobase_config::Raw::Json("on".into()));
    let stored = UpgradeSettings::resolve(&stored_layers, &registry).unwrap();
    let (captured, ()) = ferrobase_testlog::capture(|| stored.warn_at_start(&stored_layers, &registry));
    let warns: Vec<_> = captured.events.iter().filter(|event| event.field("event") == Some("auto_upgrades_on")).collect();
    assert_eq!(warns.len(), 1, "{:?}", captured.events);
    assert_eq!(warns[0].field("source"), Some("the database"));
}

/// Writes `upgrades` as `ferrobase.upgrades` of the `package.json` of `app`.
fn set_upgrades(app: &Path, upgrades: serde_json::Value) {
    let path = app.join("package.json");
    let mut package: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    package["ferrobase"]["upgrades"] = upgrades;
    std::fs::write(&path, package.to_string()).unwrap();
}

#[test]
fn dev_reads_the_upgrades_keys() {
    let (_dir, app, data) = dev_copy();
    set_upgrades(
        &app,
        serde_json::json!({ "auto": "on", "window": "22:30-01:15", "timeZone": "Europe/Berlin", "resultJob": "crm.upgraded" }),
    );
    let server = start_dev_command(dev_command(&app, &data));
    server.wait_stderr(|line| line.contains("auto_upgrades_on"));
    server.stop();

    let (_dir, app, data) = dev_copy();
    set_upgrades(&app, serde_json::json!({ "window": "3-5" }));
    let output = dev_command(&app, &data).stdin(std::process::Stdio::null()).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("upgrades.window") && stderr.contains("package.json"), "{stderr}");
}
