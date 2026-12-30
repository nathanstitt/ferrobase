//! The stored values of the operator at a start and in the commands (Task 3 of lane D). A row is written to `_settings` of
//! a stopped server, as the write routes will write it.
//!
//! Test rules: no sleep, no poll, no time bound, no fixed port. `HANG_GUARD` is a failure path only.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead as _, BufReader},
    path::Path,
    process::{Command, Output, Stdio},
};

use ferrobase::{
    AuthStart, ServerCodeFlags, SyncSettings,
    serve_settings::{self, ServeGiven},
    stored_settings::{self, allow_entry},
};
use ferrobase_auth::settings::AuthSettings;
use ferrobase_config::{EnvValues, Layers, PackageKey, Source};
use ferrobase_data::connection;
use serde_json::{Value, json};

use crate::common::{self, EXAMPLE, PUBLIC_URL, Server, ferrobase, serve_command};
use crate::dev_server::{dev_command, dev_copy, start_dev_command};

/// Writes one row, as the write routes do (the value is JSON text).
pub(crate) fn row(data: &Path, key: &str, value: &str) {
    let conn = connection::open(data.join("db/data.sqlite")).unwrap();
    conn.execute("INSERT INTO _settings (key, value, updated_at, updated_by) VALUES (?1, ?2, 1, NULL)", [key, value]).unwrap();
}

/// A data directory with a database that has the users of one owner and no server.
fn seeded_data() -> tempfile::TempDir {
    let data = ferrobase_testlog::private_tempdir();
    common::seed_owner(data.path());
    data
}

/// A data directory and an app for the tests of the library: a database with the table `_settings` only.
struct Scene {
    dir: tempfile::TempDir,
    start: AuthStart,
}

impl Scene {
    fn new(package: &Value) -> Scene {
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::create_dir(dir.path().join("app")).unwrap();
        std::fs::create_dir_all(dir.path().join("data/db")).unwrap();
        std::fs::write(dir.path().join("app/package.json"), package.to_string()).unwrap();
        let conn = connection::open(dir.path().join("data/db/data.sqlite")).unwrap();
        conn.execute_batch(
            r#"CREATE TABLE "_settings" ("key" TEXT PRIMARY KEY NOT NULL, "value" TEXT NOT NULL, "updated_at" INTEGER NOT NULL, "updated_by" TEXT) STRICT"#,
        )
        .unwrap();
        let start = AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], ..Default::default() };
        Scene { dir, start }
    }

    fn data(&self) -> std::path::PathBuf {
        self.dir.path().join("data")
    }

    fn layers(&self) -> ferrobase_config::Layers {
        serve_settings::layers(&self.data(), Some(&self.dir.path().join("app")), None, &self.start).unwrap()
    }

    fn read(&self) -> ferrobase::Settings {
        let app = self.dir.path().join("app");
        serve_settings::read(
            &ServeGiven::default(),
            ServerCodeFlags::default(),
            self.start.clone(),
            (&self.data(), &app, None),
            serve_settings::registry().unwrap(),
            SyncSettings::default(),
        )
        .unwrap()
        .settings
    }
}

#[test]
fn the_allowlist_is_spec_2() {
    let mut registry = serve_settings::registry().unwrap();
    registry
        .add_package_keys(
            "withkeys",
            &[PackageKey { key: "color".into(), secret: false }, PackageKey { key: "apiKey".into(), secret: true }],
        )
        .unwrap();
    let entries: Vec<(String, stored_settings::AllowEntry)> =
        registry.keys().filter_map(|spec| Some((spec.key.to_string(), allow_entry(spec.key, &registry)?))).collect();
    let of = |keep: &dyn Fn(&stored_settings::AllowEntry) -> bool| -> BTreeSet<&str> {
        entries.iter().filter(|(_, entry)| keep(entry)).map(|(key, _)| key.as_str()).collect()
    };
    let endpoints = BTreeSet::from([
        "mail.transport",
        "mail.smtp.host",
        "mail.smtp.port",
        "mail.smtp.security",
        "mail.smtp.username",
        "mail.smtp.pool",
        "mail.smtp.timeoutSeconds",
        "backup.target",
        "backup.s3.bucket",
        "backup.s3.endpoint",
        "backup.s3.region",
        "backup.s3.prefix",
        "backup.s3.pathStyle",
        "backup.s3.accessKeyId",
        "pkg.withkeys.color",
    ]);
    let secrets = BTreeSet::from(["backup.s3.secretAccessKey", "mail.smtp.password", "pkg.withkeys.apiKey"]);
    let now = BTreeSet::from(["api.tokenStepUp", "upgrades.auto", "upgrades.window", "upgrades.timeZone"]);
    let mut all: BTreeSet<&str> = BTreeSet::from(["backup.schedule", "backup.keep", "mail.from", "mail.replyTo"]);
    all.extend(&endpoints);
    all.extend(&secrets);
    all.extend(&now);
    assert_eq!(of(&|_| true), all);
    assert_eq!(of(&|entry| entry.endpoint), endpoints);
    assert_eq!(of(&|entry| entry.secret), secrets);
    assert_eq!(
        of(&|entry| entry.sensitive),
        BTreeSet::from(["mail.smtp.username", "mail.smtp.host", "backup.s3.accessKeyId", "backup.s3.endpoint"])
    );
    for key in ["operator.permissions", "upgrades.resultJob", "packages.npmTokens", "backup.dir", "auth.stepUpMinutes", "pkg.gone.x"] {
        assert!(allow_entry(key, &registry).is_none(), "{key}");
    }
}

fn show(data: &Path) -> Output {
    let data = data.to_str().unwrap();
    ferrobase(&["config", "show", "--data", data, "--public-url", PUBLIC_URL]).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn database_files(data: &Path) -> BTreeSet<String> {
    std::fs::read_dir(data.join("db")).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

#[test]
fn config_show_names_the_database() {
    let data = seeded_data();
    row(data.path(), "backup.keep", "9");
    let before = database_files(data.path());
    let output = show(data.path());
    let stdout = text(&output.stdout);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(stdout.lines().any(|line| line == "backup.keep = 9  # the database"), "{stdout}");
    assert_eq!(database_files(data.path()), before, "the command made a file");
}

#[test]
fn a_flag_wins_over_the_database() {
    let mut scene = Scene::new(&json!({}));
    row(&scene.data(), "backup.keep", "9");
    let registry = serve_settings::registry().unwrap();
    assert_eq!(scene.layers().raw(&registry, "backup.keep").map(|(_, source)| source), Some(Source::Stored));
    scene.start.set.push(("backup.keep".into(), "3".into()));
    assert_eq!(scene.layers().raw(&registry, "backup.keep").map(|(_, source)| source), Some(Source::Flag("--set backup.keep".into())));
    assert_eq!(scene.read().backup.keep, 3);
}

/// A `serve` whose stderr is kept: [`Logged::stop`] stops it and gives each line.
pub(crate) struct Logged {
    pub(crate) server: Server,
    pub(crate) stderr: std::thread::JoinHandle<Vec<String>>,
}

impl Logged {
    pub(crate) fn start(mut command: Command) -> Logged {
        let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let stderr = ferrobase_log::spawn_thread(move || BufReader::new(stderr).lines().map_while(Result::ok).collect::<Vec<_>>());
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let url = serde_json::from_str::<Value>(&line).ok().and_then(|ready| ready["url"].as_str().map(str::to_owned));
        let Some(url) = url else {
            let mut server = Server { child, url: String::new() };
            let _ = server.child.wait();
            panic!("no ready line: {:?}", stderr.join().unwrap());
        };
        Logged { server: Server { child, url }, stderr }
    }

    fn stop(self) -> Vec<String> {
        drop(self.server);
        self.stderr.join().unwrap()
    }
}

/// The lines of one `serve` of the example on `data`, from its start to its end.
fn served(data: &Path, set: &[&str]) -> Vec<String> {
    let mut command = serve_command(Path::new(EXAMPLE), data);
    for value in set {
        command.args(["--set", value]);
    }
    Logged::start(command).stop()
}

fn with<'a>(lines: &'a [String], event: &str) -> Vec<&'a String> {
    lines.iter().filter(|line| line.contains(event)).collect()
}

#[test]
fn a_row_off_the_allowlist_is_ignored_with_one_line() {
    let data = seeded_data();
    row(data.path(), "http.port", "\"VALUE-ONE\"");
    row(data.path(), "pkg.gone.x", "\"VALUE-TWO\"");
    row(data.path(), "backup.keep", "VALUE-THREE");
    let lines = served(data.path(), &[]);
    let ignored = with(&lines, "stored_setting_ignored");
    assert_eq!(ignored.len(), 3, "{ignored:?}");
    for (key, reason) in [("http.port", "off_allowlist"), ("pkg.gone.x", "unknown_key"), ("backup.keep", "not_json")] {
        let of_key: Vec<_> = ignored.iter().filter(|line| line.contains(key)).collect();
        assert_eq!(of_key.len(), 1, "{key}: {ignored:?}");
        assert!(of_key[0].contains(reason) && of_key[0].contains("ERROR"), "{key}: {of_key:?}");
    }
    assert!(!lines.iter().any(|line| line.contains("VALUE-")), "a value is in a line: {lines:?}");
}

#[test]
fn the_org_setting_row_is_silent() {
    let data = seeded_data();
    row(data.path(), "requireMfa", "true");
    let lines = served(data.path(), &[]);
    assert!(with(&lines, "stored_setting").is_empty(), "{lines:?}");
}

#[test]
fn a_bad_stored_section_is_dropped_at_start() {
    let data = seeded_data();
    row(data.path(), "mail.smtp.port", "0");
    let mail = ["mail.transport=smtp", "mail.from=a@example.test", "mail.smtp.host=localhost", "mail.smtp.security=none"];
    let lines = served(data.path(), &mail);
    let ignored = with(&lines, "stored_settings_ignored");
    assert_eq!(ignored.len(), 1, "{lines:?}");
    assert!(ignored[0].contains("mail") && ignored[0].contains("mail.smtp.port") && ignored[0].contains("ERROR"), "{ignored:?}");
}

#[test]
fn a_stored_s3_target_with_no_key_is_dropped_at_start() {
    let data = seeded_data();
    for (key, value) in [
        ("backup.target", "\"s3\""),
        ("backup.s3.endpoint", "\"https://s3.example.test\""),
        ("backup.s3.bucket", "\"sets\""),
        ("backup.s3.accessKeyId", "\"AKIAEXAMPLE\""),
        ("backup.schedule", "\"0 3 * * *\""),
    ] {
        row(data.path(), key, value);
    }
    let lines = served(data.path(), &[]);
    let ignored = with(&lines, "stored_settings_ignored");
    assert_eq!(ignored.len(), 1, "{lines:?}");
    assert!(ignored[0].contains("backup.target"), "{ignored:?}");
}

/// As a `config secret remove` leaves the rows: the start needs the secret for an S3 target with a schedule.
#[test]
fn a_stored_s3_target_with_a_schedule_and_no_secret_is_dropped_at_start() {
    let data = seeded_data();
    for (key, value) in [
        ("backup.target", "\"s3\""),
        ("backup.s3.endpoint", "\"https://s3.example.test\""),
        ("backup.s3.bucket", "\"sets\""),
        ("backup.s3.accessKeyId", "\"AKIAEXAMPLE\""),
        ("backup.schedule", "\"0 3 * * *\""),
    ] {
        row(data.path(), key, value);
    }
    let mut command = serve_command(Path::new(EXAMPLE), data.path());
    command.env("FERROBASE_BACKUP_KEY", data_encoding::BASE64URL_NOPAD.encode(&[9_u8; 32]));
    let lines = Logged::start(command).stop();
    let ignored = with(&lines, "stored_settings_ignored");
    assert_eq!(ignored.len(), 1, "{lines:?}");
    assert!(ignored[0].contains("backup.target"), "{ignored:?}");
}

#[test]
fn a_bad_stored_package_value_is_dropped_at_start() {
    let app = common::example_copy();
    let withkeys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/withkeys");
    common::copy_dir(&withkeys, &app.path().join("packages/withkeys"));
    let data = seeded_data();
    row(data.path(), "pkg.withkeys.color", r#"{"a":1}"#);
    let lines = Logged::start(serve_command(app.path(), data.path())).stop();
    let ignored = with(&lines, "stored_settings_ignored");
    assert_eq!(ignored.len(), 1, "{lines:?}");
    assert!(ignored[0].contains("pkg.withkeys.color"), "{ignored:?}");
}

/// C1 at a start: a stored endpoint key could send a secret of the deployment to a host that a role chose.
#[test]
fn a_stored_endpoint_is_not_in_use_with_a_secret_of_the_deployment() {
    let scene = Scene::new(&json!({}));
    for (key, value) in [("mail.smtp.host", "\"planted.example\""), ("mail.smtp.port", "2525"), ("mail.from", "\"a@example.test\"")] {
        row(&scene.data(), key, value);
    }
    let settings = scene.read();
    assert_eq!((settings.mail.host.as_deref(), settings.mail.port), (Some("planted.example"), 2525));

    let file = scene.data().join(".env");
    std::fs::write(&file, "FERROBASE_MAIL_SMTP_PASSWORD=of-the-deployment\n").unwrap();
    std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let (captured, settings) = ferrobase_testlog::capture(|| scene.read());
    assert_eq!((settings.mail.host, settings.mail.port), (None, 587));
    assert_eq!(settings.mail.from.as_deref(), Some("a@example.test"), "a key that is no endpoint stays");
    let lines: Vec<_> = captured.events.iter().filter(|event| event.field("event") == Some("stored_settings_ignored")).collect();
    assert_eq!(lines.len(), 1, "{:?}", captured.events);
    assert_eq!(lines[0].field("reason"), Some("endpoint_locked"));
    assert_eq!(lines[0].field("keys"), Some("mail.smtp.host, mail.smtp.port"));
}

#[test]
fn a_stored_package_key_is_not_in_use_with_a_secret_of_the_deployment() {
    let app = common::example_copy();
    let withkeys = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/withkeys");
    common::copy_dir(&withkeys, &app.path().join("packages/withkeys"));
    let data = seeded_data();
    row(data.path(), "pkg.withkeys.color", "\"planted\"");
    let mut command = serve_command(app.path(), data.path());
    command.env("FERROBASE_PKG_WITHKEYS_API_KEY", "of-the-deployment");
    let lines = Logged::start(command).stop();
    let ignored = with(&lines, "stored_settings_ignored");
    assert_eq!(ignored.len(), 1, "{lines:?}");
    assert!(ignored[0].contains("pkg.withkeys.color") && ignored[0].contains("endpoint_locked"), "{ignored:?}");
    assert!(!lines.iter().any(|line| line.contains("planted") || line.contains("of-the-deployment")), "{lines:?}");
}

#[test]
fn a_section_is_dropped_only_when_it_passes_without_its_rows() {
    let registry = serve_settings::registry().unwrap();
    let data = ferrobase_testlog::private_tempdir();
    let sections = [stored_settings::CheckSection::Upgrades, stored_settings::CheckSection::Mail];
    let drops = |env: &[(&str, &str)], rows: &[(&str, &str)]| {
        let env = env.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect();
        let layers = Layers {
            env: EnvValues::new(env, BTreeMap::new()),
            stored: rows.iter().map(|(key, value)| ((*key).to_string(), stored_settings::raw_of(&json!(value)))).collect(),
            ..Layers::default()
        };
        let ctx = stored_settings::CheckContext {
            data: data.path(),
            env: &layers.env,
            public_host: Some("a.example"),
            packages: &[],
            stored_secrets: &BTreeSet::new(),
        };
        stored_settings::sections_to_drop(&layers, &registry, &ctx, &sections)
    };
    let window = [("upgrades.window", "bogus")];
    assert_eq!(drops(&[], &window), [(stored_settings::CheckSection::Upgrades, vec!["upgrades.window".to_string()])]);
    assert_eq!(drops(&[], &[("upgrades.window", "01:00-02:00")]), []);
    // The deployment value fails the section with and without the row: the rows stay.
    let env = [("FERROBASE_MAIL_SMTP_SECURITY", "bogus")];
    assert_eq!(drops(&env, &[("mail.from", "a@example.test")]), []);
}

#[test]
fn an_ignored_stored_token_step_up_is_required() {
    for value in ["\"maybe\"", "not json"] {
        let scene = Scene::new(&json!({ "ferrobase": { "api": { "tokenStepUp": "off" } } }));
        row(&scene.data(), "api.tokenStepUp", value);
        let (captured, layers) = ferrobase_testlog::capture(|| scene.layers());
        let auth = AuthSettings::load(&layers, &serve_settings::registry().unwrap()).unwrap();
        assert_eq!(auth.api_token_step_up, ferrobase_auth::operator::TokenStepUp::Required, "{value}");
        let lines: Vec<_> = captured.events.iter().filter(|event| event.field("event") == Some("stored_setting_ignored")).collect();
        assert_eq!(lines.len(), 1, "{:?}", captured.events);
        assert_eq!(lines[0].field("key"), Some("api.tokenStepUp"));
        assert!(layers.stored_ignored.contains_key("api.tokenStepUp"));
    }
}

#[test]
fn a_stored_off_warns_with_source_database() {
    let scene = Scene::new(&json!({}));
    row(&scene.data(), "api.tokenStepUp", "\"off\"");
    let layers = scene.layers();
    let registry = serve_settings::registry().unwrap();
    let (captured, auth) = ferrobase_testlog::capture(|| AuthSettings::load(&layers, &registry).unwrap());
    assert_eq!(auth.api_token_step_up, ferrobase_auth::operator::TokenStepUp::Off);
    let warns: Vec<_> = captured.events.iter().filter(|event| event.field("event") == Some("api_token_step_up_off")).collect();
    assert_eq!(warns.len(), 1, "{:?}", captured.events);
    assert_eq!(warns[0].field("source"), Some("the database"));
}

#[test]
fn a_stored_auto_on_warns() {
    let scene = Scene::new(&json!({}));
    row(&scene.data(), "upgrades.auto", "\"on\"");
    let (captured, settings) = ferrobase_testlog::capture(|| scene.read());
    assert!(settings.upgrades.auto);
    let warns: Vec<_> = captured.events.iter().filter(|event| event.field("event") == Some("auto_upgrades_on")).collect();
    assert_eq!(warns.len(), 1, "{:?}", captured.events);
    assert_eq!(warns[0].field("source"), Some("the database"));
}

#[test]
fn a_bad_deployment_value_keeps_the_stored_rows() {
    let mut scene = Scene::new(&json!({}));
    row(&scene.data(), "mail.from", "\"a@example.test\"");
    scene.start.set.push(("mail.smtp.security".into(), "bogus".into()));
    let app = scene.dir.path().join("app");
    let (captured, read) = ferrobase_testlog::capture(|| {
        serve_settings::read(
            &ServeGiven::default(),
            ServerCodeFlags::default(),
            scene.start.clone(),
            (&scene.data(), &app, None),
            serve_settings::registry().unwrap(),
            SyncSettings::default(),
        )
        .map(drop)
    });
    let error = format!("{:#}", read.expect_err("the start refuses the flag"));
    assert!(error.contains("mail.smtp.security"), "{error}");
    assert!(!captured.events.iter().any(|event| event.field("event") == Some("stored_settings_ignored")), "{:?}", captured.events);
}

fn backup(data: &Path, args: &[&str]) -> Value {
    let mut command = ferrobase(&["backup"]);
    command.args(args).args(["--data", data.to_str().unwrap(), "--json"]);
    let output = command.output().unwrap();
    assert!(output.status.success(), "{} {}", text(&output.stdout), text(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn backup_now_reads_the_stored_value() {
    let data = seeded_data();
    row(data.path(), "backup.keep", "2");
    for _ in 0..3 {
        backup(data.path(), &["now", "--public-url", PUBLIC_URL]);
    }
    let list = backup(data.path(), &["list"]);
    assert_eq!(list["sets"].as_array().map(Vec::len), Some(2), "{list}");
}

#[test]
fn a_command_drops_a_bad_stored_section() {
    let data = seeded_data();
    row(data.path(), "backup.keep", "0");
    row(data.path(), "mail.smtp.port", "0");
    let output = show(data.path());
    let stdout = text(&output.stdout);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(stdout.lines().any(|line| line == "backup.keep = 7  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "mail.smtp.port = <derived: 587>  # the default"), "{stdout}");
    backup(data.path(), &["now", "--public-url", PUBLIC_URL]);
    backup(data.path(), &["list"]);
    // A seed needs the migrations of the app, which a serve applies.
    served(data.path(), &[]);
    let mut seed = ferrobase(&["seed", "--production-seed", "--app", EXAMPLE, "--data", data.path().to_str().unwrap()]);
    let output = seed.env("FERROBASE_HTTP_PUBLIC_URL", PUBLIC_URL).output().unwrap();
    assert!(output.status.success(), "{} {}", text(&output.stdout), text(&output.stderr));
}

#[test]
fn dev_drops_a_bad_stored_section() {
    let (_dir, app, data) = dev_copy();
    common::seed_owner(&data);
    row(&data, "upgrades.window", "\"03:00-03:00\"");
    let server = start_dev_command(dev_command(&app, &data));
    server.wait_stderr(|line| line.contains("stored_settings_ignored") && line.contains("upgrades.window"));
}

#[test]
fn a_database_that_does_not_open_gives_no_stored_layer() {
    let data = ferrobase_testlog::private_tempdir();
    std::fs::create_dir(data.path().join("db")).unwrap();
    std::fs::write(data.path().join("db/data.sqlite"), b"this is not a database, it is a text of junk bytes".repeat(40)).unwrap();
    let output = show(data.path());
    let (stdout, stderr) = (text(&output.stdout), text(&output.stderr));
    assert!(stdout.lines().any(|line| line == "backup.keep = 7  # the default"), "{stdout} {stderr}");
    // Exit 1: the stored secrets of the same database cannot be listed.
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(stderr.lines().filter(|line| line.contains("stored_settings_unread")).count(), 1, "{stderr}");
}

#[test]
fn a_reader_of_no_database_gives_no_rows() {
    let data = ferrobase_testlog::private_tempdir();
    let rows = stored_settings::read_rows(data.path());
    assert!(rows.rows.is_empty() && !rows.unread);
    let data = seeded_data();
    row(data.path(), "upgrades.window", "\"01:00-02:00\"");
    let rows = stored_settings::read_rows(data.path());
    let stored = &rows.rows["upgrades.window"];
    assert_eq!((stored.value.as_str(), stored.updated_at, stored.updated_by.as_deref()), (Some("01:00-02:00"), 1, None));
}
