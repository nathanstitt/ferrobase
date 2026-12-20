//! The levels of the keys and the settings of an org of a shard (plan 9-1, Task 3; rulings 3, 7, 8, 11 and 12).
//!
//! S1 pins the keys of the shard. S2, S3, S5 and S6 open a supervised `Instance` in this process. S4 and S7 run
//! `ferrobase-test instance-open` as a child process: S4 gives the child a `FERROBASE_` value in its environment (a test
//! does not set a variable of its own process), and S7 reads the stderr of the child.
//!
//! Test rules: no sleep, no poll, no fixed port. `HANG_GUARD` is a failure path only. Each refusal has a twin that passes.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{collections::BTreeSet, os::unix::fs::PermissionsExt as _, path::Path};

use common::{
    PUBLIC_URL, example_copy, ferrobase_test, guarded_output,
    in_process::{backup_in, org_layers},
    private_dir,
};
use ferrobase::{
    AuthServe, Embedding, Instance, InstanceSpec, Opened, Settings,
    shard_settings::{OrgLayers, OrgSizes, ShardSettings},
};
use ferrobase_config::{Layers, Level};
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

/// The keys of the shard (ruling 8): the port, the trusted proxies, TLS, the binds, the WAL ceiling, Sentry, the five
/// sizes of the pool and the readers (ruling 11), the keys `shard.*`, and the keys `convert.*` (the one convert service
/// of the process).
const SHARD_KEYS: &[&str] = &[
    "convert.cpuMs",
    "convert.memoryMb",
    "convert.requireLandlock",
    "convert.timeoutMs",
    "convert.waitMs",
    "convert.workers",
    "http.port",
    "http.trustedProxy",
    "listeners.bind",
    "log.sentry.dsn",
    "log.sentry.environment",
    "log.sentry.sampleRate",
    "serverCode.runtimeMemoryMb",
    "serverCode.sharedCallMemoryMb",
    "serverCode.sharedThreadMemoryMb",
    "serverCode.sharedThreads",
    "serverCode.writeRuntimes",
    "shard.maxKeptRuntimes",
    "shard.maxOrgs",
    "shard.memoryMb",
    "shard.org.readers",
    "shard.org.runtimeMemoryMb",
    "shard.org.sharedCallMemoryMb",
    "shard.org.sharedThreadMemoryMb",
    "shard.org.sharedThreads",
    "shard.org.writeRuntimes",
    "storage.maxIdleReaders",
    "storage.readers",
    "storage.walCeilingMb",
    "tls.acme.challenge",
    "tls.acme.directory",
    "tls.acme.email",
    "tls.bind",
    "tls.certFile",
    "tls.domains",
    "tls.httpPort",
    "tls.keyFile",
    "tls.mode",
    "tls.port",
];

/// A master key for the env file: base64url of 32 bytes of 7, with no padding.
const MASTER_KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc";

/// The spec of an org `acme` of `app` on `data` with `layers`.
fn supervised<'a>(app: &'a Path, data: &'a Path, layers: OrgLayers) -> InstanceSpec<'a> {
    InstanceSpec {
        app_dir: app,
        data,
        prebuilt: None,
        source_maps: false,
        settings: Settings { backup: backup_in(data), ..Settings::default() },
        auth: AuthServe::product(),
        engine_counts: EngineCounts::new(),
        embedding: Embedding::Supervised { org: "acme".to_string(), layers },
    }
}

/// Opens `spec` within the hang guard.
async fn open(spec: InstanceSpec<'_>) -> anyhow::Result<Opened> {
    tokio::time::timeout(HANG_GUARD, Instance::open(spec)).await.expect("the open ends")
}

/// The error of an open of `spec` that must be refused. An open that succeeds is closed in order, then fails the test.
async fn refused(spec: InstanceSpec<'_>, what: &str) -> anyhow::Error {
    match open(spec).await {
        Err(error) => error,
        Ok(opened) => {
            close(opened.instance).await;
            panic!("{what}: the open is not refused");
        }
    }
}

/// Closes `instance` in order, within the hang guard.
async fn close(instance: Instance) {
    let closed = tokio::time::timeout(HANG_GUARD, instance.close(1001)).await.expect("the close ends");
    assert!(closed.is_ok(), "the close stops in order: {closed:?}");
}

/// Writes `text` to `path` with mode 0600.
fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Sets `ferrobase.<path>` of the `package.json` of `app` to `value`.
fn set_package_json(app: &Path, path: &[&str], value: Value) {
    let file = app.join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let mut at = &mut package["ferrobase"];
    for part in path {
        at = &mut at[*part];
    }
    *at = value;
    std::fs::write(file, package.to_string()).unwrap();
}

/// The answer of the control op `op` with `args` on the server of `data`.
async fn control(data: &Path, op: &str, args: Value) -> Value {
    let stream = ferrobase_auth::control::reach_socket(data).unwrap().expect("the instance listens on its control socket");
    let request = json!({"v": 1, "op": op, "args": args});
    tokio::time::timeout(HANG_GUARD, ferrobase_auth::control::call(stream, &request)).await.expect("the call ends").unwrap()
}

/// The error code of a control answer, or `None` for an answer that is `ok`.
fn code_of(answer: &Value) -> Option<&str> {
    if answer["ok"] == true {
        return None;
    }
    Some(answer["error"]["code"].as_str().unwrap_or_else(|| panic!("no error code: {answer}")))
}

/// S1: each key of the registry has a level, and the keys of the shard are exactly those of ruling 8 and 11 and the keys
/// `shard.*`. A new key must choose its level (a field of `KeySpec` with no default); this list fails when the choice
/// makes a new key of the shard.
#[test]
fn each_key_has_a_level() {
    let registry = ferrobase::serve_settings::registry().unwrap();
    let shard: BTreeSet<&str> = registry.keys().filter(|spec| spec.level == Level::Shard).map(|spec| spec.key).collect();
    let org = registry.keys().filter(|spec| spec.level == Level::Org).count();
    assert_eq!(shard, SHARD_KEYS.iter().copied().collect::<BTreeSet<_>>(), "the keys of the shard");
    assert!(org > 50, "the other keys are of the org: {org}");
    assert_eq!(registry.keys().count(), shard.len() + org, "each key has one of the two levels");
}

/// S2: a key of the shard in a file of the org refuses the open with `shard_level_key`, with the key and the file: the
/// `.env` of the data directory, its `ferrobase.toml` and the `package.json` of the app. The message holds no value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shard_level_key_in_org_files_refuses_the_open() {
    type Write = fn(&Path, &Path);
    let cases: [(&str, &str, Write); 4] = [
        ("http.port", ".env", |_, data| private_file(&data.join(".env"), "FERROBASE_HTTP_PORT=9137\n")),
        ("serverCode.writeRuntimes", "ferrobase.toml", |_, data| {
            private_file(&data.join("ferrobase.toml"), "[serverCode]\nwriteRuntimes = 9137\n");
        }),
        ("listeners.bind", "ferrobase.toml", |_, data| {
            private_file(&data.join("ferrobase.toml"), "[listeners]\nbind = [\"fbtest.greet=127.0.0.1:9137/plain\"]\n");
        }),
        ("tls.mode", "package.json", |app, _| set_package_json(app, &["tls", "mode"], json!("files"))),
    ];
    for (key, file, write) in cases {
        let (app, data, supervisor) = (example_copy(), private_dir(), private_dir());
        write(app.path(), data.path());
        let refused = refused(supervised(app.path(), data.path(), org_layers(supervisor.path(), "")), &format!("{key} in {file}")).await;
        let message = format!("{refused:#}");
        assert!(message.starts_with("shard_level_key"), "{key} in {file}: {message}");
        assert!(message.contains(key) && message.contains(file), "the message names {key} and {file}: {message}");
        assert!(!message.contains("9137"), "the message holds no value: {message}");
    }
}

/// S2, the twin: keys of the org in the same three files pass, and the `set` of the supervisor may hold a key of the
/// shard.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_keys_in_org_files_pass() {
    let (app, data, supervisor) = (example_copy(), private_dir(), private_dir());
    private_file(&data.path().join(".env"), "FERROBASE_SYNC_MAX_CONNECTIONS=50\n");
    private_file(&data.path().join("ferrobase.toml"), "[sync]\nmaxConnectionsPerUser = 9\n");
    set_package_json(app.path(), &["auth", "passwordMinLength"], json!(14));
    let mut layers = org_layers(supervisor.path(), "");
    layers.set.insert("serverCode.writeRuntimes".to_string(), "3".to_string());
    let Opened { instance, ready } = open(supervised(app.path(), data.path(), layers)).await.unwrap();
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(instance.sizes_for_tests().0.write_runtimes, 3, "the key of the shard in `set` has effect");
    close(instance).await;
}

/// S3: an admin write (the control socket) of a key of the shard, of a key of `set` or of a secret of the env file of the
/// supervisor is `shard_level_key`. The twin: a key that the supervisor did not set passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admin_write_of_a_supervisor_key_is_refused() {
    let (app, data, supervisor) = (example_copy(), private_dir(), private_dir());
    let env = "FERROBASE_MAIL_SMTP_PASSWORD=from-the-supervisor\nFERROBASE_PACKAGES_NPM_TOKENS=npm.acme.test=t1\n";
    let mut layers = org_layers(supervisor.path(), env);
    layers.set.insert("retention.tombstoneDays".to_string(), "3".to_string());
    let instance = open(supervised(app.path(), data.path(), layers)).await.unwrap().instance;
    let refused = [
        ("settings.set", json!({"key": "http.port", "value": 1})),
        ("settings.set", json!({"key": "retention.tombstoneDays", "value": 1})),
        ("secret.set", json!({"key": "log.sentry.dsn", "value": "https://k@127.0.0.1:1/1"})),
        ("secret.set", json!({"key": "mail.smtp.password", "value": "from-the-org"})),
        ("secret.remove", json!({"key": "log.sentry.dsn"})),
        ("secret.remove", json!({"key": "mail.smtp.password"})),
        ("secret.remove", json!({"key": "packages.npmTokens", "host": "npm.acme.test"})),
    ];
    for (op, args) in refused {
        let answer = control(data.path(), op, args.clone()).await;
        assert_eq!(code_of(&answer), Some("shard_level_key"), "{op} {args}: {answer}");
        assert!(answer["error"]["message"].as_str().unwrap_or_default().contains(args["key"].as_str().unwrap()), "{answer}");
    }
    let passed = [
        ("settings.set", json!({"key": "requireMfa", "value": true})),
        ("secret.set", json!({"key": "files.s3.secretAccessKey", "value": "of-the-org"})),
        ("secret.remove", json!({"key": "files.s3.secretAccessKey"})),
    ];
    for (op, args) in passed {
        let answer = control(data.path(), op, args.clone()).await;
        assert_eq!(code_of(&answer), None, "{op} {args}: {answer}");
    }
    close(instance).await;
}

/// S4: the environment of the process is not read by an org of a shard. A child process has a `FERROBASE_SYNC_` name
/// that is no key: a supervised instance opens, a standalone one is refused with the name, and the same name in the env
/// file of the supervisor refuses the supervised open too (the env file is read in its place).
#[test]
fn the_process_env_is_not_read() {
    const NAME: &str = "FERROBASE_SYNC_NO_SUCH_KEY";
    let (app, data, supervisor) = (example_copy(), private_dir(), private_dir());
    let empty = org_layers(supervisor.path(), "").env_file;
    let args = |org: bool, env_file: &Path| -> Vec<String> {
        let mut args = vec!["instance-open".to_string(), "--app".into(), app.path().display().to_string()];
        args.extend(["--data".to_string(), data.path().display().to_string(), "--set".into(), format!("http.publicUrl={PUBLIC_URL}")]);
        if org {
            args.extend(["--org".to_string(), "acme".into(), "--env-file".into(), env_file.display().to_string()]);
        }
        args
    };
    let run = |args: Vec<String>| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        guarded_output(ferrobase_test(&args).env(NAME, "1"))
    };
    let standalone = run(args(false, &empty));
    let stderr = String::from_utf8_lossy(&standalone.stderr);
    assert!(!standalone.status.success(), "a standalone instance reads the process env: {stderr}");
    assert!(stderr.contains(&format!("{NAME} of the process environment")), "{stderr}");

    let supervised = run(args(true, &empty));
    let stderr = String::from_utf8_lossy(&supervised.stderr);
    assert!(supervised.status.success(), "a supervised instance does not read the process env: {stderr}");
    let ready: Value = serde_json::from_slice(&supervised.stdout).unwrap_or_else(|_| panic!("no ready line: {stderr}"));
    assert_eq!(ready["event"], "ready", "{ready}");

    let in_env_file = supervisor.path().join("named.env");
    private_file(&in_env_file, &format!("{NAME}=1\n"));
    let refused = run(args(true, &in_env_file));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "the env file of the supervisor is read: {stderr}");
    assert!(stderr.contains(&format!("{NAME} of the env file of the supervisor")), "{stderr}");
}

/// S5: the env file of the supervisor gives the secrets of an org (B2): the master key `FERROBASE_SECRET_KEY` and the
/// Sentry DSN `log.sentry.dsn`. The twin: a second open with no master key in the env file is refused, so the first one
/// took it from there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn env_file_gives_secrets() {
    let (app, data, supervisor) = (example_copy(), private_dir(), private_dir());
    let env = format!("FERROBASE_SECRET_KEY={MASTER_KEY}\nFERROBASE_LOG_SENTRY_DSN=https://public@127.0.0.1:1/1\n");
    let instance = open(supervised(app.path(), data.path(), org_layers(supervisor.path(), &env))).await.unwrap().instance;
    let listed = control(data.path(), "secret.list", json!({})).await;
    let secrets = listed["result"]["secrets"].as_array().unwrap_or_else(|| panic!("no list: {listed}"));
    assert!(!secrets.is_empty(), "{listed}");
    let dsn = secrets.iter().find(|secret| secret["key"] == "log.sentry.dsn").unwrap_or_else(|| panic!("no DSN: {listed}"));
    assert_eq!(dsn["source"], "env", "the DSN comes from the env file of the supervisor: {dsn}");
    close(instance).await;

    let refused = refused(supervised(app.path(), data.path(), org_layers(supervisor.path(), "")), "no master key").await;
    assert!(format!("{refused:#}").contains("FERROBASE_SECRET_KEY"), "the data directory needs the key of the env file: {refused:#}");
}

/// S6: the sizes of `shard.org.*` reach the pool and the database readers of an org (ruling 11). The defaults are those
/// of rulings 11 and 12; the test sizes differ from each default.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_sizes_reach_the_pool_and_readers() {
    let defaults = ShardSettings::default();
    let ruling_11 = OrgSizes {
        write_runtimes: 1,
        shared_threads: 1,
        runtime_memory_mb: 64,
        shared_call_memory_mb: 16,
        shared_thread_memory_mb: 64,
        readers: 2,
    };
    assert_eq!(defaults.org, ruling_11, "the sizes of ruling 11");
    assert_eq!(defaults.max_kept_runtimes, 32, "ruling 12");

    let registry = ferrobase::serve_settings::registry().unwrap();
    let shard_set = [
        ("shard.org.writeRuntimes", "2"),
        ("shard.org.sharedThreads", "2"),
        ("shard.org.runtimeMemoryMb", "48"),
        ("shard.org.sharedCallMemoryMb", "8"),
        ("shard.org.sharedThreadMemoryMb", "40"),
        ("shard.org.readers", "3"),
    ];
    let layers = Layers {
        set_flags: shard_set.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect(),
        ..Layers::default()
    };
    let shard = ShardSettings::resolve(&layers, &registry).unwrap();
    let sizes = OrgSizes {
        write_runtimes: 2,
        shared_threads: 2,
        runtime_memory_mb: 48,
        shared_call_memory_mb: 8,
        shared_thread_memory_mb: 40,
        readers: 3,
    };
    assert_eq!(shard.org, sizes, "the keys shard.org.*");

    let (app, data, supervisor) = (example_copy(), private_dir(), private_dir());
    let layers = org_layers(supervisor.path(), "").with_sizes(&shard.org);
    let instance = open(supervised(app.path(), data.path(), layers)).await.unwrap().instance;
    let (pool, readers, idle) = instance.sizes_for_tests();
    let mib = 1024 * 1024;
    assert_eq!(pool.write_runtimes, 2);
    assert_eq!(pool.shared_threads, 2);
    assert_eq!(pool.runtime.memory_bytes, 48 * mib);
    assert_eq!(pool.shared_call_memory_bytes, 8 * mib);
    assert_eq!(pool.shared_thread_memory_bytes, 40 * mib);
    assert_eq!(readers, ferrobase_data::Readers { open: 3, max_idle: 3 }, "Options::readers");
    assert!((1..=3).contains(&idle), "the pool of readers keeps at most 3: {idle}");
    close(instance).await;
}

/// S7: an org of a shard prints no setup token (G19): the supervisor makes the first superuser through the control
/// socket. The twin: a standalone instance on a new data directory prints it.
#[test]
fn no_setup_token_is_printed() {
    let app = example_copy();
    let run = |org: bool| {
        let (data, supervisor) = (private_dir(), private_dir());
        let env_file = org_layers(supervisor.path(), "").env_file;
        let mut args = vec!["instance-open".to_string(), "--app".into(), app.path().display().to_string()];
        args.extend(["--data".to_string(), data.path().display().to_string(), "--set".into(), format!("http.publicUrl={PUBLIC_URL}")]);
        if org {
            args.extend(["--org".to_string(), "acme".into(), "--env-file".into(), env_file.display().to_string()]);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = guarded_output(&mut ferrobase_test(&args));
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "the instance opens: {stderr}");
        let ready: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("no ready line: {stderr}"));
        assert_eq!(ready["event"], "ready", "{ready}");
        stderr
    };
    let standalone = run(false);
    assert!(standalone.contains(ferrobase_auth::setup::SETUP_LINE_PREFIX), "a standalone instance prints the token: {standalone}");
    let supervised = run(true);
    assert!(!supervised.contains(ferrobase_auth::setup::SETUP_PREFIX), "an org of a shard prints no token: {supervised}");
}
