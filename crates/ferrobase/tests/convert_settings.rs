//! The convert settings on the binary (plan 2d-4, Task 5): a served app owns one convert service, made with the settings
//! that the start read.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. The test waits for the ready line of the server.
use crate::server_code;

use crate::common;

use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

/// The settings of the convert service of the served app (the test route of `test-support`).
fn convert_of(server: &common::Server) -> Value {
    let url = format!("{}/_test/convert", server.url);
    let response = ureq::get(&url).call().unwrap_or_else(|error| panic!("{url}: {error}"));
    serde_json::from_str(&response.into_string().unwrap()).unwrap()
}

/// Writes the configuration file `text` of the data directory `data`, mode 0600.
fn config_file(data: &Path, text: &str) {
    let file = data.join("ferrobase.toml");
    std::fs::write(&file, text).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// S3: the app of a start with `--convert-workers 3` owns one service with 3 workers, and the other settings of it are
/// the defaults; the file gives the others when the flags are left out, and a flag wins over the file.
#[test]
fn the_app_object_owns_one_convert() {
    let app = server_code::fixture_copy("rpc");
    let data = ferrobase_testlog::private_tempdir();
    {
        let server = common::start_app_with(app.path(), data.path(), &["--convert-workers", "3"]);
        let shown = convert_of(&server);
        let expected = json!({
            "workers": 3, "waitMs": 30_000, "memoryMb": 1024, "cpuMs": 60_000, "timeoutMs": 120_000, "requireLandlock": true,
            "backgroundWorkers": 1,
        });
        assert_eq!(shown, expected, "{shown}");
    }
    config_file(
        data.path(),
        "[convert]\nworkers = 9\nwaitMs = 5\nmemoryMb = 512\ncpuMs = 2000\ntimeoutMs = 4000\nrequireLandlock = false\nbackgroundWorkers = 5\n",
    );
    let server = common::start_app_with(app.path(), data.path(), &["--convert-workers", "3", "--convert-timeout-ms", "7000"]);
    let shown = convert_of(&server);
    let expected = json!({
        "workers": 3, "waitMs": 5, "memoryMb": 512, "cpuMs": 2000, "timeoutMs": 7000, "requireLandlock": false,
        "backgroundWorkers": 5,
    });
    assert_eq!(shown, expected, "{shown}");
}

/// `ferrobase config show --json` of the data directory `data`, with the env `env`: its answer.
fn config_show(data: &Path, env: &[(&str, &str)]) -> (std::process::ExitStatus, Value) {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ferrobase"));
    command.args(["config", "show", "--json", "--data"]).arg(data).args(["--public-url", common::PUBLIC_URL]);
    command.env_clear();
    for (name, value) in env {
        command.env(name, value);
    }
    let output = common::guarded_output(&mut command);
    let answer = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("JSON: {}", String::from_utf8_lossy(&output.stdout)));
    (output.status, answer)
}

/// The value and the source of the key `convert.backgroundWorkers` in the answer of `config show --json`.
fn background_key(answer: &Value) -> (Value, String) {
    let keys = answer["keys"].as_array().unwrap_or_else(|| panic!("keys: {answer}"));
    let entry = keys.iter().find(|entry| entry["key"] == "convert.backgroundWorkers").unwrap_or_else(|| panic!("the key: {answer}"));
    (entry["value"].clone(), entry["source"].as_str().unwrap_or_default().to_string())
}

/// True when `answer` is the `invalid_config` refusal that names the key.
fn refused(answer: &Value) -> bool {
    answer["ok"] == false
        && answer["error"]["code"] == "invalid_config"
        && answer["error"]["message"].as_str().is_some_and(|message| message.contains("convert.backgroundWorkers"))
}

// CV7 (ruling 24): `convert.backgroundWorkers` is a key of the shard with its flag: the flag, the configuration file
// and the env give its value; 0 and 65 are refused (1 to 64) with `invalid_config`; `/_test/convert` shows it; the
// convert keys of `fixtures/keys.txt` are the convert keys of the registry.
#[test]
fn background_workers_is_a_key() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let env = ferrobase_config::Registry::env_name("convert.backgroundWorkers");

    let (status, answer) = config_show(&data, &[]);
    assert!(status.success(), "{answer}");
    assert_eq!(background_key(&answer).0, 1, "the default: {answer}");
    let (status, answer) = config_show(&data, &[(&env, "7")]);
    assert!(status.success(), "{answer}");
    assert_eq!(background_key(&answer).0, 7, "the env: {answer}");
    config_file(&data, "[convert]\nbackgroundWorkers = 64\n");
    let (status, answer) = config_show(&data, &[]);
    assert!(status.success(), "{answer}");
    let (value, source) = background_key(&answer);
    assert_eq!(value, 64, "the file, at the top of the range: {answer}");
    assert!(source.contains("the configuration file"), "{source}");

    // The refusal of each value out of the range, from the file and from the env.
    for bad in ["0", "65"] {
        config_file(&data, &format!("[convert]\nbackgroundWorkers = {bad}\n"));
        let (status, answer) = config_show(&data, &[]);
        assert!(!status.success() && refused(&answer), "the file value {bad}: {answer}");
        config_file(&data, "");
        let (status, answer) = config_show(&data, &[(&env, bad)]);
        assert!(!status.success() && refused(&answer), "the env value {bad}: {answer}");
    }
    // The flag has the same range: a start with a value out of it stops, and names the flag.
    let app = server_code::fixture_copy("rpc");
    for bad in ["0", "65"] {
        let output = common::exit_output(common::serve_command(app.path(), &data).args(["--convert-background-workers", bad]));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && stderr.contains("--convert-background-workers"), "{bad}: {stderr}");
    }
    // The twin: the flag at the bottom of the range wins over the file, and `/_test/convert` shows it.
    config_file(&data, "[convert]\nbackgroundWorkers = 9\n");
    let server = common::start_app_with(app.path(), &data, &["--convert-background-workers", "1"]);
    assert_eq!(convert_of(&server)["backgroundWorkers"], 1);
    drop(server);

    // The convert keys of the fixture are the convert keys of the registry, and the new key is one of them.
    let fixture: std::collections::BTreeSet<&str> = include_str!("fixtures/keys.txt")
        .lines()
        .filter_map(|line| line.split(' ').next())
        .filter(|key| key.starts_with("convert."))
        .collect();
    let registry = ferrobase::serve_settings::registry().unwrap();
    let registered: std::collections::BTreeSet<&str> =
        registry.keys().map(|spec| spec.key).filter(|key| key.starts_with("convert.")).collect();
    assert!(fixture.contains("convert.backgroundWorkers"), "{fixture:?}");
    assert_eq!(fixture, registered);
}
