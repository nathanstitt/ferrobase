//! `ferrobase config show` with the real binary (Task 7 of part 1e-1).
use std::{os::unix::fs::PermissionsExt as _, path::Path, process::Command};

fn show_with(data: &Path, extra: &[&str], env: &[(&str, &str)]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.args(["config", "show", "--data"]).arg(data).args(["--public-url", "https://a.example"]).args(extra);
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn show(data: &Path, env: &[(&str, &str)]) -> std::process::Output {
    show_with(data, &[], env)
}

fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn config(data: &Path, text: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(data).unwrap();
    let path = data.join("ferrobase.toml");
    private_file(&path, text);
    path
}

#[test]
fn x1_show_prints_each_key_with_its_source() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    let path = config(&data, "[serverCode]\nhookDepth = 4\n");
    let output = show(&data, &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains(&format!("serverCode.hookDepth = 4  # {} (the configuration file)", path.display())), "{stdout}");
    assert!(stdout.contains("http.publicUrl = \"https://a.example\"  # the flag --public-url"), "{stdout}");
    assert!(stdout.contains("http.port = 8080  # the default"), "{stdout}");
    assert!(stdout.contains("serverCode.writeRuntimes = <derived: "), "{stdout}");
    // One line with a value for each key of the registry that is not a secret, in key order.
    let shown: Vec<&str> = stdout.lines().filter_map(|line| line.split_once(" = ").map(|(key, _)| key)).collect();
    let registry = ferrobase::serve_settings::registry().unwrap();
    let plain: Vec<&str> = registry.keys().filter(|spec| spec.place != ferrobase_config::Place::Secret).map(|spec| spec.key).collect();
    assert_eq!(shown, plain, "{stdout}");
    assert!(stdout.lines().any(|line| line == "storage.readers = 4  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "writes.maxChangeBytes = 268435456  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "writes.drainChunkRows = 1000  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "shard.org.readers = 2  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "rpc.maxInFlight = 16  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "packages.npmRegistry = \"https://registry.npmjs.org/\"  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "packages.maxUnpackedMb = 256  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "packages.npmToken: not set"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "packages.npmTokens: not set"), "{stdout}");
    for key in ["seed.clock", "seed.utcOffsetMinutes", "seed.env", "seed.limitMs"] {
        assert!(stdout.lines().any(|line| line.starts_with(&format!("{key} = "))), "{key}: {stdout}");
    }
    assert!(stdout.lines().any(|line| line == "tls.port = 443  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "listeners.bind = []  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "push.apns.key: not set"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "push.sendsPerMinute = 600  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "files.s3.secretAccessKey: not set"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "backup.s3.secretAccessKey: not set"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "backup.keep = 7  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "files.store = \"local\"  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "mail.smtp.password: not set"), "{stdout}");
    for line in [
        "mail.maxRecipients = 50  # the default",
        "mail.maxAttachments = 10  # the default",
        "mail.maxAttachmentBytes = 10485760  # the default",
        "mail.maxMessageBytes = 20971520  # the default",
        "mail.packageSendsPerMinute = <derived: 30>  # the default",
    ] {
        assert!(stdout.lines().any(|shown| shown == line), "{line}: {stdout}");
    }
    assert!(stdout.lines().any(|line| line == "log.sentry.dsn: not set"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "log.sqliteLevel = \"info\"  # the default"), "{stdout}");
}

/// The settings and secrets of each installed package are listed, as `GET operator/settings` lists them. A setting that
/// no layer gives has the default of its manifest.
#[test]
fn show_lists_the_package_settings() {
    let dir = ferrobase_testlog::private_tempdir();
    let (app, data) = (dir.path().join("app"), dir.path().join("data"));
    crate::common::copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/withkeys"), &app.join("packages/withkeys"));
    std::fs::create_dir_all(&data).unwrap();
    let extra = ["--app", app.to_str().unwrap()];
    let shown = |data: &Path| {
        let output = show_with(data, &extra, &[]);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    let package_lines = |stdout: &str| stdout.lines().filter(|line| line.starts_with("pkg.")).map(str::to_string).collect::<Vec<_>>();
    let stdout = shown(&data);
    assert_eq!(package_lines(&stdout), ["pkg.withkeys.apiKey: not set", "pkg.withkeys.color = \"blue\"  # the default"], "{stdout}");

    let path = config(&data, "[pkg.withkeys]\ncolor = \"red\"\n");
    let stdout = shown(&data);
    let color = format!("pkg.withkeys.color = \"red\"  # {} (the configuration file)", path.display());
    assert_eq!(package_lines(&stdout), ["pkg.withkeys.apiKey: not set".to_string(), color], "{stdout}");
}

/// Task 11: a package whose `routeMemoryMb` is above the stream cap of these settings, also at the loaded size 0 (the
/// most places), gets one note: its stream routes get 503. The note names the package, the weight, the stream cap, the
/// route cap and the places. A package that fits gets none.
#[test]
fn show_names_a_package_whose_stream_routes_cannot_run() {
    let dir = ferrobase_testlog::private_tempdir();
    let (app, data) = (dir.path().join("app"), dir.path().join("data"));
    let package = app.join("packages/withkeys");
    crate::common::copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/withkeys"), &package);
    let manifest = std::fs::read_to_string(package.join("manifest.ts")).unwrap();
    std::fs::write(
        package.join("manifest.ts"),
        manifest.replace("server: 'server/index.ts',", "server: 'server/index.ts',\n    routeMemoryMb: 32,"),
    )
    .unwrap();
    config(&data, "[serverCode]\nsharedThreads = 1\nsharedThreadMemoryMb = 80\nloadedMemoryMaxMb = 8\n");
    let extra = ["--app", app.to_str().unwrap()];
    let output = show_with(&data, &extra, &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stderr = String::from_utf8(output.stderr).unwrap();
    let notes: Vec<&str> = stderr.lines().filter(|line| line.contains("stream routes")).collect();
    assert_eq!(
        notes,
        [
            "note: the stream routes of the package withkeys get 503 on this server: a call takes 2 places (routeMemoryMb), and the stream cap is 1 to 1 (route cap 2 to 2, 2 to 4 places, from loadedMemoryMaxMb to the loaded size 0)"
        ],
        "{stderr}"
    );
    // The default thread: the call fits the stream cap.
    config(&data, "[serverCode]\nsharedThreads = 1\n");
    let output = show_with(&data, &extra, &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("stream routes"), "{}", String::from_utf8_lossy(&output.stderr));
    // The org of a shard: at loadedMemoryMaxMb 60 the thread has 1 place, and a call of 2 places runs alone there.
    config(&data, "[serverCode]\nsharedThreads = 1\nsharedThreadMemoryMb = 80\nloadedMemoryMaxMb = 60\n");
    let output = show_with(&data, &extra, &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("stream routes"), "{}", String::from_utf8_lossy(&output.stderr));
}

/// An app that does not load gives the core settings and one warning, and no key of a package.
#[test]
fn show_warns_and_lists_the_core_settings_when_the_app_does_not_load() {
    let dir = ferrobase_testlog::private_tempdir();
    let (app, data) = (dir.path().join("app"), dir.path().join("data"));
    let package = app.join("packages/withkeys");
    crate::common::copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ops/withkeys"), &package);
    std::fs::write(package.join("manifest.ts"), "not a manifest").unwrap();
    std::fs::create_dir_all(&data).unwrap();

    let output = show_with(&data, &["--app", app.to_str().unwrap()], &[]);
    let (stdout, stderr) = (String::from_utf8(output.stdout).unwrap(), String::from_utf8(output.stderr).unwrap());
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.lines().any(|line| line == "backup.keep = 7  # the default"), "{stdout}");
    assert!(!stdout.lines().any(|line| line.starts_with("pkg.")), "{stdout}");
    assert_eq!(stderr.matches("the keys of the packages are not listed, as the app does not load").count(), 1, "{stderr}");
}

/// S1: `ferrobase config show` lists the six keys of the convert service with their defaults, and a value of the file
/// shows with its source (LL4: `convert.requireLandlock` too).
#[test]
fn the_convert_keys_have_their_defaults() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let stdout = String::from_utf8(show(&data, &[]).stdout).unwrap();
    for line in [
        "convert.workers = 2  # the default",
        "convert.waitMs = 30000  # the default",
        "convert.memoryMb = 1024  # the default",
        "convert.cpuMs = 60000  # the default",
        "convert.timeoutMs = 120000  # the default",
        "convert.requireLandlock = true  # the default",
    ] {
        assert!(stdout.lines().any(|shown| shown == line), "{line}: {stdout}");
    }
    let path = config(&data, "[convert]\nworkers = 5\nrequireLandlock = false\n");
    let stdout = String::from_utf8(show(&data, &[]).stdout).unwrap();
    let line = format!("convert.workers = 5  # {} (the configuration file)", path.display());
    assert!(stdout.lines().any(|shown| shown == line), "{line}: {stdout}");
    let line = format!("convert.requireLandlock = false  # {} (the configuration file)", path.display());
    assert!(stdout.lines().any(|shown| shown == line), "{line}: {stdout}");
}

#[test]
fn x6_the_dsn_is_named_never_shown() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let output = show(&data, &[("FERROBASE_LOG_SENTRY_DSN", "https://mk-x6@o.example/1")]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.lines().any(|line| line == "log.sentry.dsn: secret  # FERROBASE_LOG_SENTRY_DSN of the process environment"), "{stdout}");
    assert!(!stdout.contains("mk-x6") && !String::from_utf8_lossy(&output.stderr).contains("mk-x6"));
}

#[test]
fn x7_the_s3_secret_is_named_never_shown() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let output = show(&data, &[("FERROBASE_FILES_S3_SECRET_ACCESS_KEY", "mk-x7")]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout
            .lines()
            .any(|line| line == "files.s3.secretAccessKey: secret  # FERROBASE_FILES_S3_SECRET_ACCESS_KEY of the process environment"),
        "{stdout}"
    );
    assert!(!stdout.contains("mk-x7") && !String::from_utf8_lossy(&output.stderr).contains("mk-x7"));
}

#[test]
fn x5_the_password_of_mail_is_named_never_shown() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let output = show(&data, &[("FERROBASE_MAIL_SMTP_PASSWORD", "mk-pw-5")]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.lines().any(|line| line == "mail.smtp.password: secret  # FERROBASE_MAIL_SMTP_PASSWORD of the process environment"),
        "{stdout}"
    );
    assert!(!stdout.contains("mk-pw-5") && !String::from_utf8_lossy(&output.stderr).contains("mk-pw-5"));
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0, "show made no file in the data directory");
}

#[test]
fn x2_the_env_wins_and_is_named() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    config(&data, "[serverCode]\nhookDepth = 4\n");
    let stdout = String::from_utf8(show(&data, &[("FERROBASE_SERVER_CODE_HOOK_DEPTH", "5")]).stdout).unwrap();
    assert!(stdout.contains("serverCode.hookDepth = 5  # FERROBASE_SERVER_CODE_HOOK_DEPTH of the process environment"), "{stdout}");
}

#[test]
fn x3_a_wrong_value_is_exit_1_with_the_key_and_the_path() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    let path = config(&data, "serverCode.writeRuntimes = 0\n");
    let output = show(&data, &[]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(stderr.contains("serverCode.writeRuntimes") && stderr.contains(&path.display().to_string()), "{stderr}");
}

#[test]
fn x4_a_provider_secret_is_named_never_shown_and_show_writes_nothing() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let marker = "fb-marker-provider-secret-7c23";
    let output = show(&data, &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", marker)]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET: secret"), "{stdout}");
    assert!(!stdout.contains(marker) && !String::from_utf8_lossy(&output.stderr).contains(marker));
    assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0, "show made no file in the data directory");
    let missing = dir.path().join("typo");
    let _ = show(&missing, &[]);
    assert!(!missing.exists(), "show made no data directory");
}

#[test]
fn x5_no_marker_is_printed_from_any_source_and_the_source_is_named() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let marker = "fb-marker-every-source-9d41e7";
    // The process environment and the .env file each hold a secret; the process environment wins for the same name.
    private_file(
        &data.join(".env"),
        &format!(
            "FERROBASE_AUTH_PROVIDER_GITHUB_CLIENT_SECRET={marker}-file\nFERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET={marker}-file\n"
        ),
    );
    let output = show(&data, &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", &format!("{marker}-process"))]);
    let both = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{both}");
    assert!(!both.contains(marker), "{both}");
    assert!(
        both.contains(
            "FERROBASE_AUTH_PROVIDER_GITHUB_CLIENT_SECRET: secret  # FERROBASE_AUTH_PROVIDER_GITHUB_CLIENT_SECRET of the .env file"
        )
    );
    assert!(both.contains(
        "FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET: secret  # FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET of the process environment"
    ));
    // The configuration file and a flag may not hold a secret: the refusal does not print the value either.
    config(&data, &format!("[auth.providers.google]\nclientSecret = \"{marker}-toml\"\n"));
    let refused = show(&data, &[]);
    assert_eq!(refused.status.code(), Some(1));
    let both = format!("{}{}", String::from_utf8_lossy(&refused.stdout), String::from_utf8_lossy(&refused.stderr));
    assert!(!both.contains(marker) && both.contains("secret"), "{both}");
    // package.json of the app.
    let app = dir.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("package.json"),
        format!("{{\"ferrobase\":{{\"auth\":{{\"providers\":{{\"google\":{{\"clientSecret\":\"{marker}-json\"}}}}}}}}}}"),
    )
    .unwrap();
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let refused = show_with(&plain, &["--app", app.to_str().unwrap()], &[]);
    assert_eq!(refused.status.code(), Some(1));
    let both = format!("{}{}", String::from_utf8_lossy(&refused.stdout), String::from_utf8_lossy(&refused.stderr));
    assert!(!both.contains(marker) && both.contains("secret"), "{both}");
}

#[test]
fn x6_json_has_one_object_with_each_key_and_an_error_has_the_code() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    config(&data, "[serverCode]\nhookDepth = 4\n[http]\nallowOrigin = [\"https://b.example\", \"https://c.example\"]\n");
    let marker = "fb-marker-json-secret-55aa10";
    let output = show_with(&data, &["--json"], &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", marker)]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains(marker), "{text}");
    let answer: serde_json::Value = serde_json::from_str(&text).unwrap();
    let keys = answer["keys"].as_array().unwrap();
    let find = |name: &str| keys.iter().find(|entry| entry["key"] == name).unwrap_or_else(|| panic!("{name} in {text}"));
    assert_eq!(find("serverCode.hookDepth")["value"], 4);
    assert!(find("serverCode.hookDepth")["source"].as_str().unwrap().contains("(the configuration file)"));
    assert_eq!(find("http.allowOrigin")["value"], serde_json::json!(["https://b.example", "https://c.example"]));
    assert_eq!(find("http.port")["value"], 8080);
    assert_eq!(find("http.port")["source"], "the default");
    let secret = find("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET");
    assert_eq!(secret["secret"], true);
    assert!(secret.get("value").is_none(), "{secret}");

    config(&data, "serverCode.writeRuntimes = 0\n");
    let failed = show_with(&data, &["--json"], &[]);
    assert_eq!(failed.status.code(), Some(1));
    let answer: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "invalid_config");
    assert!(answer["error"]["message"].as_str().unwrap().contains("serverCode.writeRuntimes"), "{answer}");
}

#[test]
fn x7_values_print_as_toml() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    config(&data, "[auth]\nroles = [\"admin\", \"member\"]\nissuerName = \"My \\\"App\\\"\"\n[auth.otp]\nenabled = true\n");
    let stdout = String::from_utf8(show(&data, &[]).stdout).unwrap();
    assert!(stdout.contains("auth.roles = [\"admin\", \"member\"]  # "), "{stdout}");
    assert!(stdout.contains("auth.issuerName = \"My \\\"App\\\"\"  # "), "{stdout}");
    assert!(stdout.contains("auth.otp.enabled = true  # "), "{stdout}");
    assert!(stdout.contains("auth.firstRole = <derived: \"admin\">  # the default"), "{stdout}");
}

#[test]
fn x8_an_explicit_config_and_env_file_are_read_and_named() {
    let dir = ferrobase_testlog::private_tempdir();
    // The data directory holds a file of its own that the flags must override.
    let data = dir.path().join("data");
    config(&data, "[serverCode]\nhookDepth = 4\n");
    private_file(&data.join(".env"), "FERROBASE_SERVER_CODE_HOOK_DEPTH=6\n");
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let file = elsewhere.join("other.toml");
    private_file(&file, "[serverCode]\nhookDepth = 9\n[http]\nport = 9100\n");
    let env_file = elsewhere.join("other.env");
    private_file(&env_file, "FERROBASE_HTTP_PORT=9200\n");
    let stdout = String::from_utf8(show_with(&data, &["--config", file.to_str().unwrap()], &[]).stdout).unwrap();
    // The env of <data>/.env outranks the file; a key that it does not give comes from the given file.
    assert!(stdout.contains("serverCode.hookDepth = 6  # FERROBASE_SERVER_CODE_HOOK_DEPTH of the .env file"), "{stdout}");
    assert!(stdout.contains(&format!("http.port = 9100  # {} (the configuration file)", file.display())), "{stdout}");
    let stdout = String::from_utf8(show_with(&data, &["--env-file", env_file.to_str().unwrap()], &[]).stdout).unwrap();
    assert!(stdout.contains("http.port = 9200  # FERROBASE_HTTP_PORT of the .env file"), "{stdout}");
    // The given .env file replaces <data>/.env.
    assert!(stdout.contains("serverCode.hookDepth = 4  # "), "{stdout}");
    let missing = elsewhere.join("none.toml");
    let output = show_with(&data, &["--config", missing.to_str().unwrap()], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("none.toml"), "{}", String::from_utf8_lossy(&output.stderr));
}

/// M1 of the review of tasks 7 and 8: the JSON text of a `package.json` value hides no text from the terminal.
#[test]
fn x9_a_package_json_value_is_escaped_for_the_terminal() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let app = dir.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("package.json"), "{\"ferrobase\":{\"auth\":{\"issuerName\":\"My\\u202eApp\\u200b\"}}}").unwrap();
    let stdout = String::from_utf8(show_with(&data, &["--app", app.to_str().unwrap()], &[]).stdout).unwrap();
    assert!(!stdout.contains('\u{202e}') && !stdout.contains('\u{200b}'), "{stdout:?}");
    assert!(stdout.contains("auth.issuerName = \"My\\u202EApp\\u200B\"  # "), "{stdout}");
}

/// `config show` refuses the `upgrades` settings that `serve` refuses, and gives the defaults of the four keys.
#[test]
fn x9_show_refuses_the_upgrades_settings_that_serve_refuses() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let app = dir.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    let extra = ["--app", app.to_str().unwrap()];
    for (upgrades, named) in [(r#"{"window":"3-5"}"#, "upgrades.window"), (r#"{"nope":"x"}"#, "ferrobase.upgrades.nope")] {
        std::fs::write(app.join("package.json"), format!("{{\"ferrobase\":{{\"upgrades\":{upgrades}}}}}")).unwrap();
        let output = show_with(&data, &extra, &[]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{upgrades}: {stderr}");
        assert!(stderr.contains(named), "{upgrades}: {stderr}");
    }
    let stdout = String::from_utf8(show(&data, &[]).stdout).unwrap();
    for line in [
        "upgrades.auto = \"off\"  # the default",
        "upgrades.resultJob = null  # the default",
        "upgrades.timeZone = \"UTC\"  # the default",
        "upgrades.window = \"03:00-05:00\"  # the default",
    ] {
        assert!(stdout.lines().any(|shown| shown == line), "{line}: {stdout}");
    }
}

/// M5: a `--data` that does not exist is said on stderr; the exit code stays 0 and nothing is made.
#[test]
fn x10_a_missing_data_directory_is_noted() {
    let dir = ferrobase_testlog::private_tempdir();
    let missing = dir.path().join("typo");
    let output = show(&missing, &[]);
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stderr).contains("does not exist"), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!missing.exists());
    let present = dir.path().join("data");
    std::fs::create_dir_all(&present).unwrap();
    assert_eq!(String::from_utf8_lossy(&show(&present, &[]).stderr), "", "the twin: no note for a directory that exists");
}

/// M6: an empty provider secret is a set value (the start takes it), and `show` says that it is empty.
#[test]
fn x11_an_empty_provider_secret_is_shown_as_empty() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let stdout = String::from_utf8(show(&data, &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", "")]).stdout).unwrap();
    assert!(stdout.contains("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET: secret (empty)  # "), "{stdout}");
    let stdout = String::from_utf8(show(&data, &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", "x")]).stdout).unwrap();
    assert!(stdout.contains("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET: secret  # "), "twin: {stdout}");
}

/// The line of `key` in the text output of `show`.
fn key_line(output: &std::process::Output, key: &str) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let found = stdout.lines().find(|line| line.starts_with(&format!("{key} = ")));
    found.unwrap_or_else(|| panic!("no line of {key}: {stdout}")).to_string()
}

/// Owner ruling 2 of g105: `show` gives the value of `serverCode.sharedIdleRuntimes` that the pool of `serve` takes. It is
/// a plain default of 2, for an app with a JS package that has a `listen` grant and for an app with none (the listener
/// rule of plan 3c-2 is gone). A given value, also 0, wins.
#[test]
fn x12_the_idle_runtimes_default_is_two_with_or_without_a_listen_grant() {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/listeners/packages/notes");
    let listening = dir.path().join("listening");
    let notes = listening.join("packages/notes");
    std::fs::create_dir_all(notes.join("server")).unwrap();
    for file in ["manifest.ts", "server/index.ts"] {
        std::fs::copy(fixture.join(file), notes.join(file)).unwrap();
    }
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, listening.join("node_modules")).unwrap();
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let key = "serverCode.sharedIdleRuntimes";
    let shown = |app: &Path| key_line(&show_with(&data, &["--app", app.to_str().unwrap()], &[]), key);
    assert_eq!(shown(&listening), format!("{key} = 2  # the default"));
    assert_eq!(shown(&plain), format!("{key} = 2  # the default"), "the twin: no listen grant, the same default");
    let path = config(&data, "[serverCode]\nsharedIdleRuntimes = 0\n");
    assert_eq!(shown(&listening), format!("{key} = 0  # {} (the configuration file)", path.display()), "a given 0 wins");
    assert_eq!(shown(&plain), format!("{key} = 0  # {} (the configuration file)", path.display()), "a given 0 wins");
}

/// Ruling 5 of lane hook-limit-cpu: `show` gives the wall limit for hooks that `serve` takes. With no value it follows
/// `serverCode.transactionHookLimitMs`, and it is marked derived.
#[test]
fn x13_the_wall_limit_for_hooks_follows_the_transaction_limit_for_hooks() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    let key = "serverCode.hookWallLimitMs";
    std::fs::create_dir_all(&data).unwrap();
    assert_eq!(key_line(&show(&data, &[]), key), format!("{key} = <derived: 5000>  # the default"));
    config(&data, "[serverCode]\ntransactionHookLimitMs = 6000\n");
    assert_eq!(key_line(&show(&data, &[]), key), format!("{key} = <derived: 6000>  # the default"));
}

/// Review Focus 5 of g105: `--always-reuse-runtimes` is a flag of `dev` and `test-server` only. `serve` refuses it as an
/// unknown flag (exit 2), so no deployment can turn it on.
#[test]
fn serve_has_no_always_reuse_runtimes_flag() {
    let serve = crate::common::ferrobase(&["serve", "--always-reuse-runtimes"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&serve.stderr);
    assert_eq!(serve.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("unexpected argument '--always-reuse-runtimes'"), "{stderr}");
    for command in ["dev", "test-server"] {
        let help = crate::common::ferrobase(&[command, "--help"]).output().unwrap();
        let stdout = String::from_utf8_lossy(&help.stdout);
        assert!(stdout.contains("--always-reuse-runtimes"), "ferrobase {command} --help: {stdout}");
    }
}

/// Ruling 16 of g88: `show` gives the wall backstop of the call limit that `serve` takes. With no value it is three
/// times `serverCode.callLimitMs`, and it is marked derived. A given value wins.
#[test]
fn x13b_the_wall_limit_of_a_call_follows_the_call_limit() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    let key = "serverCode.callWallLimitMs";
    std::fs::create_dir_all(&data).unwrap();
    assert_eq!(key_line(&show(&data, &[]), key), format!("{key} = <derived: 30000>  # the default"));
    config(&data, "[serverCode]\ncallLimitMs = 4000\n");
    assert_eq!(key_line(&show(&data, &[]), key), format!("{key} = <derived: 12000>  # the default"));
    let path = config(&data, "[serverCode]\ncallLimitMs = 4000\ncallWallLimitMs = 5000\n");
    assert_eq!(key_line(&show(&data, &[]), key), format!("{key} = 5000  # {} (the configuration file)", path.display()));
}
