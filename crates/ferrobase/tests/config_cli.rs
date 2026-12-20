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
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let path = config(&data, "[serverCode]\nhookDepth = 4\n");
    let output = show(&data, &[]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains(&format!("serverCode.hookDepth = 4  # {} (the configuration file)", path.display())), "{stdout}");
    assert!(stdout.contains("http.publicUrl = \"https://a.example\"  # the flag --public-url"), "{stdout}");
    assert!(stdout.contains("http.port = 8080  # the default"), "{stdout}");
    assert!(stdout.contains("serverCode.writeRuntimes = <derived: "), "{stdout}");
    // 4d added seed.clock, seed.env and seed.limitMs; 4g added packages.npmRegistry, npmScopes and maxUnpackedMb; 2d-1 added
    // rpc.maxInFlight; 2d-2 added the four keys channels.*; 2d-4 added the six convert.* keys; 9-1 added storage.readers,
    // storage.maxIdleReaders and the 9 keys shard.*.
    assert_eq!(stdout.lines().filter(|line| line.contains(" = ")).count(), 168);
    assert!(stdout.lines().any(|line| line == "storage.readers = 4  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "shard.org.readers = 2  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "rpc.maxInFlight = 16  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "packages.npmRegistry = \"https://registry.npmjs.org/\"  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "packages.maxUnpackedMb = 256  # the default"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "packages.npmToken: not set"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "packages.npmTokens: not set"), "{stdout}");
    for key in ["seed.clock", "seed.env", "seed.limitMs"] {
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
    assert!(stdout.lines().any(|line| line == "log.sentry.dsn: not set"), "{stdout}");
    assert!(stdout.lines().any(|line| line == "log.sqliteLevel = \"info\"  # the default"), "{stdout}");
}

/// S1: `ferrobase config show` lists the six keys of the convert service with their defaults, and a value of the file
/// shows with its source (LL4: `convert.requireLandlock` too).
#[test]
fn the_convert_keys_have_their_defaults() {
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    config(&data, "[serverCode]\nhookDepth = 4\n");
    let stdout = String::from_utf8(show(&data, &[("FERROBASE_SERVER_CODE_HOOK_DEPTH", "5")]).stdout).unwrap();
    assert!(stdout.contains("serverCode.hookDepth = 5  # FERROBASE_SERVER_CODE_HOOK_DEPTH of the process environment"), "{stdout}");
}

#[test]
fn x3_a_wrong_value_is_exit_1_with_the_key_and_the_path() {
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let app = dir.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("package.json"), "{\"ferrobase\":{\"auth\":{\"issuerName\":\"My\\u202eApp\\u200b\"}}}").unwrap();
    let stdout = String::from_utf8(show_with(&data, &["--app", app.to_str().unwrap()], &[]).stdout).unwrap();
    assert!(!stdout.contains('\u{202e}') && !stdout.contains('\u{200b}'), "{stdout:?}");
    assert!(stdout.contains("auth.issuerName = \"My\\u202EApp\\u200B\"  # "), "{stdout}");
}

/// M5: a `--data` that does not exist is said on stderr; the exit code stays 0 and nothing is made.
#[test]
fn x10_a_missing_data_directory_is_noted() {
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let stdout = String::from_utf8(show(&data, &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", "")]).stdout).unwrap();
    assert!(stdout.contains("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET: secret (empty)  # "), "{stdout}");
    let stdout = String::from_utf8(show(&data, &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", "x")]).stdout).unwrap();
    assert!(stdout.contains("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET: secret  # "), "twin: {stdout}");
}
