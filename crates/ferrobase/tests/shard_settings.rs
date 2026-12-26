//! The levels of the keys and the settings of an org of a shard (plan 9-1, Task 3; rulings 2b, 3, 7, 8, 11 and 12, and
//! the rulings of the review of Task 3).
//!
//! S1 pins the keys of the shard. S2, S3, S5, S6 and the egress tests open a supervised `Instance` in this process. S4
//! and S7 run `ferrobase-test instance-open` as a child process: S4 gives the child a `FERROBASE_` value in its
//! environment (a test does not set a variable of its own process), and S7 reads the stderr of the child. A shard never
//! builds (ruling 2b): an org that opens is built first; an org whose open is refused before its build is read has an
//! empty prebuilt directory.
//!
//! Test rules: no sleep, no poll, no fixed port. `HANG_GUARD` is a failure path only. Each refusal has a twin that passes.
use crate::common;

use std::{collections::BTreeSet, os::unix::fs::PermissionsExt as _, path::Path};

use common::{
    PUBLIC_URL, ferrobase, ferrobase_test, guarded_output,
    in_process::{backup_in, convert_service, org_layers, prebuilt_of},
    shard::example_copy_with_no_js_listener,
};
use ferrobase::{
    AuthServe, Embedding, Instance, InstanceSpec, Opened, Settings,
    shard_settings::{OrgLayers, OrgSizes, ShardSettings},
};
use ferrobase_config::{Layers, Level};
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

/// The keys of the shard (ruling 8 and the rulings of the review): the keys of level `Shard` in `fixtures/keys.txt`
/// (the port, the trusted proxies, TLS, the binds, the WAL ceiling, Sentry, the five sizes of the pool and the readers
/// (ruling 11), the fetch ranges, the backup directory, the keys `shard.*`, the keys `convert.*` (the one convert
/// service of the process), and the limits `listeners.*` of the JS listeners (plan 3c-2: the listeners of the process)).
fn shard_keys() -> BTreeSet<&'static str> {
    include_str!("fixtures/keys.txt")
        .lines()
        .filter_map(|line| {
            let mut columns = line.split(' ');
            let key = columns.next()?;
            (columns.nth(1)? == "Shard").then_some(key)
        })
        .collect()
}

/// A master key for the env file: base64url of 32 bytes of 7, with no padding.
const MASTER_KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc";

/// An org of a shard: its app, its prebuilt directory, its data directory and the private directory of its supervisor
/// (which holds the env file).
struct Org {
    app: tempfile::TempDir,
    prebuilt: tempfile::TempDir,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
}

impl Org {
    /// An org of `app`, built.
    fn built(app: tempfile::TempDir) -> Org {
        let prebuilt = prebuilt_of(app.path());
        Org { app, prebuilt, data: ferrobase_testlog::private_tempdir(), supervisor: ferrobase_testlog::private_tempdir() }
    }

    /// An org of `app` with an empty prebuilt directory: for an open that is refused before the build is read.
    fn unbuilt(app: tempfile::TempDir) -> Org {
        Org {
            app,
            prebuilt: ferrobase_testlog::private_tempdir(),
            data: ferrobase_testlog::private_tempdir(),
            supervisor: ferrobase_testlog::private_tempdir(),
        }
    }

    /// The layers of the supervisor with the env file `env` and the public URL.
    fn layers(&self, env: &str) -> OrgLayers {
        org_layers(self.supervisor.path(), env)
    }

    /// The spec of this org, `acme`, with `layers`.
    fn spec(&self, layers: OrgLayers) -> InstanceSpec<'_> {
        InstanceSpec {
            app_dir: self.app.path(),
            data: self.data.path(),
            prebuilt: Some(self.prebuilt.path()),
            source_maps: false,
            settings: Settings { backup: backup_in(self.data.path()), ..Settings::default() },
            auth: AuthServe::product(),
            engine_counts: EngineCounts::new(),
            embedding: Embedding::Supervised {
                org: "acme".to_string(),
                layers,
                log_routes: ferrobase_log::LogRoutes::new(false),
                supervisor: std::sync::Arc::new(ferrobase_packages::supervisor::NoSupervisor),
                convert: convert_service(),
            },
        }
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

/// True when a file below `dir` holds `text`.
fn holds(dir: &Path, text: &str) -> bool {
    std::fs::read_dir(dir).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            return holds(&path, text);
        }
        std::fs::read(&path).is_ok_and(|bytes| bytes.windows(text.len()).any(|window| window == text.as_bytes()))
    })
}

/// The arguments of `ferrobase-test instance-open` for `app` on `data`: an org with an env file and a prebuilt
/// directory when `org` gives them, else a standalone instance.
fn instance_open(app: &Path, data: &Path, org: Option<(&Path, &Path)>) -> Vec<String> {
    let mut args = vec!["instance-open".to_string(), "--app".into(), app.display().to_string(), "--data".into()];
    args.extend([data.display().to_string(), "--set".into(), format!("http.publicUrl={PUBLIC_URL}")]);
    if let Some((env_file, prebuilt)) = org {
        args.extend(["--org".to_string(), "acme".into(), "--env-file".into(), env_file.display().to_string()]);
        args.extend(["--prebuilt".to_string(), prebuilt.display().to_string()]);
    }
    args
}

/// S1: each key of the registry has a level, and the keys of the shard are exactly the ones of the rulings. A new key
/// must choose its level (a field of `KeySpec` with no default); this list fails when the choice makes a new key of the
/// shard.
#[test]
fn each_key_has_a_level() {
    let registry = ferrobase::serve_settings::registry().unwrap();
    let shard: BTreeSet<&str> = registry.keys().filter(|spec| spec.level == Level::Shard).map(|spec| spec.key).collect();
    let org = registry.keys().filter(|spec| spec.level == Level::Org).count();
    assert_eq!(shard, shard_keys(), "the keys of the shard");
    assert!(org > 50, "the other keys are of the org: {org}");
    assert_eq!(registry.keys().count(), shard.len() + org, "each key has one of the two levels");
}

/// The org cap that the measurement of Task 11 gives (`tests/shard_measure.rs`, macOS, release): the count of orgs of
/// the example app at which the resident size of the shard reaches 75% of the default `shard.memoryMb` (8192 MiB),
/// rounded down to a multiple of 10.
const MEASURED_MAX_ORGS: usize = 550;

/// X1 (Task 11): the default of `shard.maxOrgs` is the measured cap, in the settings of a shard with no `--set` value.
/// The memory check binds before it with the default sizes and `shard.memoryMb`: 8192 MiB lets 40 orgs of 200 MiB open.
#[test]
fn the_default_cap_is_the_measured_one() {
    let registry = ferrobase::serve_settings::registry().unwrap();
    let settings = ShardSettings::resolve(&Layers::default(), &registry).unwrap();
    assert_eq!(settings.max_orgs, MEASURED_MAX_ORGS, "the default of shard.maxOrgs");
    assert_eq!(ShardSettings::default().max_orgs, MEASURED_MAX_ORGS);
    assert_eq!(settings.memory_mb, 8192, "the measurement used the default of shard.memoryMb");
    assert_eq!(settings.org, OrgSizes::default(), "the measurement used the default sizes of an org");
}

/// The bound of `shard.maxOrgs` is `ferrobase_shard_protocol::MAX_ORGS`, the value that the router reads as the largest
/// cap of a shard (g105 fix wave, item 4): the shard takes it, and refuses one more (the twin).
#[test]
fn the_bound_of_max_orgs_is_the_one_of_the_protocol() {
    let registry = ferrobase::serve_settings::registry().unwrap();
    let max_orgs = |value: u64| {
        let layers = Layers { set_flags: [("shard.maxOrgs".to_string(), value.to_string())].into(), ..Layers::default() };
        ShardSettings::resolve(&layers, &registry).map(|settings| settings.max_orgs)
    };
    let most = ferrobase_shard_protocol::MAX_ORGS;
    assert_eq!(max_orgs(most).ok(), usize::try_from(most).ok(), "the shard takes the bound of the protocol");
    assert!(max_orgs(most + 1).is_err(), "the shard refuses one more than the bound of the protocol");
}

/// S2: a key of the shard in a file of the org refuses the open with `shard_level_key`, with the key and the file: the
/// `.env` of the data directory, its `ferrobase.toml` and the `package.json` of the app. The message holds no value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shard_level_key_in_org_files_refuses_the_open() {
    type Write = fn(&Path, &Path);
    let cases: [(&str, &str, Write); 7] = [
        ("http.port", ".env", |_, data| private_file(&data.join(".env"), "FERROBASE_HTTP_PORT=9137\n")),
        // The final ruling M6: the supervisor owns the public URL of each org (the twin: S2's twin gives it in `set`).
        ("http.publicUrl", ".env", |_, data| private_file(&data.join(".env"), "FERROBASE_HTTP_PUBLIC_URL=https://o9137.example.com\n")),
        ("http.publicUrl", "ferrobase.toml", |_, data| {
            private_file(&data.join("ferrobase.toml"), "[http]\npublicUrl = \"https://o9137.example.com\"\n");
        }),
        ("serverCode.writeRuntimes", "ferrobase.toml", |_, data| {
            private_file(&data.join("ferrobase.toml"), "[serverCode]\nwriteRuntimes = 9137\n");
        }),
        ("listeners.bind", "ferrobase.toml", |_, data| {
            private_file(&data.join("ferrobase.toml"), "[listeners]\nbind = [\"fbtest.greet=127.0.0.1:9137/plain\"]\n");
        }),
        ("backup.dir", "ferrobase.toml", |_, data| private_file(&data.join("ferrobase.toml"), "[backup]\ndir = \"/tmp/9137\"\n")),
        ("tls.mode", "package.json", |app, _| set_package_json(app, &["tls", "mode"], json!("files"))),
    ];
    for (key, file, write) in cases {
        let org = Org::unbuilt(example_copy_with_no_js_listener());
        write(org.app.path(), org.data.path());
        let error = refused(org.spec(org.layers("")), &format!("{key} in {file}")).await;
        let message = format!("{error:#}");
        assert!(message.starts_with("shard_level_key"), "{key} in {file}: {message}");
        assert!(message.contains(key) && message.contains(file), "the message names {key} and {file}: {message}");
        assert!(!message.contains("9137"), "the message holds no value: {message}");
    }
}

/// S2, the twin: keys of the org in the same three files pass, and the `set` of the supervisor may hold a key of the
/// shard (the size of the pool, the backup directory).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_keys_in_org_files_pass() {
    let app = example_copy_with_no_js_listener();
    set_package_json(app.path(), &["auth", "passwordMinLength"], json!(14));
    let org = Org::built(app);
    private_file(&org.data.path().join(".env"), "FERROBASE_SYNC_MAX_CONNECTIONS=50\n");
    private_file(&org.data.path().join("ferrobase.toml"), "[sync]\nmaxConnectionsPerUser = 9\n");
    let mut layers = org.layers("");
    layers.set.insert("serverCode.writeRuntimes".to_string(), "3".to_string());
    layers.set.insert("backup.dir".to_string(), org.supervisor.path().join("backups").display().to_string());
    let Opened { instance, ready } = open(org.spec(layers)).await.unwrap();
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(instance.sizes_for_tests().0.write_runtimes, 3, "the key of the shard in `set` has effect");
    close(instance).await;
}

/// The Task 3 ruling of `fetch.allowCidr`: a key of the shard that an org may only narrow. A range of an org file that
/// is in no range of the supervisor (or the supervisor gives none) is `shard_level_key`. The twin: a narrower range of
/// the org passes and replaces the ranges of the supervisor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_org_may_only_narrow_fetch_allow_cidr() {
    let toml = "[fetch]\nallowCidr = [\"10.1.0.0/16\"]\n";
    for (shard, what) in [(None, "the supervisor gives no range"), (Some("10.1.2.0/24"), "the org range is wider")] {
        let org = Org::unbuilt(example_copy_with_no_js_listener());
        private_file(&org.data.path().join("ferrobase.toml"), toml);
        let mut layers = org.layers("");
        if let Some(shard) = shard {
            layers.set.insert("fetch.allowCidr".to_string(), shard.to_string());
        }
        let message = format!("{:#}", refused(org.spec(layers), what).await);
        assert!(message.starts_with("shard_level_key") && message.contains("fetch.allowCidr"), "{what}: {message}");
    }
    let org = Org::built(example_copy_with_no_js_listener());
    private_file(&org.data.path().join("ferrobase.toml"), toml);
    let mut layers = org.layers("");
    layers.set.insert("fetch.allowCidr".to_string(), "10.0.0.0/8,192.168.0.0/16".to_string());
    let instance = open(org.spec(layers)).await.unwrap().instance;
    let allow: Vec<String> = instance.sizes_for_tests().0.egress.allow.iter().map(ToString::to_string).collect();
    assert_eq!(allow, ["10.1.0.0/16"], "the narrower ranges of the org are the ones in use");
    close(instance).await;
}

/// The Task 3 ruling of egress targets: `files.s3.endpoint`, `backup.s3.endpoint` and `mail.smtp.host` from a file of
/// the org are `private_target` when the host is `localhost` or a literal loopback, private, link-local or unspecified
/// address (IPv4 or IPv6). The message holds no value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_target_in_org_files_refuses_the_open() {
    let cases = [
        ("files.s3.endpoint", "[files.s3]\nendpoint = \"http://127.0.0.1:9137\"\n"),
        ("backup.s3.endpoint", "[backup.s3]\nendpoint = \"http://[::1]:9137\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"localhost\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"10.9.1.37\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"169.254.169.254\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"0.0.0.0\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"192.168.9.137\"\n"),
        ("files.s3.endpoint", "[files.s3]\nendpoint = \"http://[fe80::9137]:80\"\n"),
        ("files.s3.endpoint", "[files.s3]\nendpoint = \"http://[fd00::9137]:80\"\n"),
        ("files.s3.endpoint", "[files.s3]\nendpoint = \"http://[::ffff:127.0.0.1]:80\"\n"),
        // The shorthand forms of IPv4 that the resolver of the system reads as addresses, and IPv6 forms that hold an
        // IPv4 address (fix round 2).
        ("mail.smtp.host", "[mail.smtp]\nhost = \"127.1\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"2130706433\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"0x7f.1\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"0\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"10.1\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"0.9.1.37\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"::7f00:1\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"[::ffff:10.0.0.1]\"\n"),
        ("mail.smtp.host", "[mail.smtp]\nhost = \"64:ff9b::a00:1\"\n"),
        ("files.s3.endpoint", "[files.s3]\nendpoint = \"http://2130706433:80\"\n"),
    ];
    for (key, toml) in cases {
        let org = Org::unbuilt(example_copy_with_no_js_listener());
        private_file(&org.data.path().join("ferrobase.toml"), toml);
        let message = format!("{:#}", refused(org.spec(org.layers("")), toml).await);
        assert!(message.starts_with("private_target") && message.contains(key), "{toml}: {message}");
        assert!(!message.contains("9137") && !message.contains("localhost"), "the message holds no value: {message}");
    }
    let org = Org::unbuilt(example_copy_with_no_js_listener());
    private_file(&org.data.path().join(".env"), "FERROBASE_MAIL_SMTP_HOST=127.0.0.1\n");
    let message = format!("{:#}", refused(org.spec(org.layers("")), "the .env").await);
    assert!(message.starts_with("private_target") && message.contains("mail.smtp.host"), "{message}");
}

/// The twins of the private targets: the supervisor (its `set`, its env file) may give a private host, and an org file
/// may name a public one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_target_of_the_supervisor_and_a_public_one_pass() {
    let org = Org::built(example_copy_with_no_js_listener());
    private_file(&org.data.path().join("ferrobase.toml"), "[mail.smtp]\nhost = \"smtp.example.com\"\n");
    let mut layers = org.layers("FERROBASE_BACKUP_S3_ENDPOINT=http://[::1]:9000\n");
    layers.set.insert("files.s3.endpoint".to_string(), "http://127.0.0.1:9000".to_string());
    let instance = open(org.spec(layers)).await.unwrap().instance;
    close(instance).await;

    let org = Org::built(example_copy_with_no_js_listener());
    let toml = "[files.s3]\nendpoint = \"https://s3.example.com\"\n[backup.s3]\nendpoint = \"https://backup.example.com\"\n";
    private_file(&org.data.path().join("ferrobase.toml"), toml);
    let mut layers = org.layers("");
    layers.set.insert("mail.smtp.host".to_string(), "localhost".to_string());
    let instance = open(org.spec(layers)).await.unwrap().instance;
    close(instance).await;

    // Public addresses from an org file pass: a literal, the same address in a shorthand form, and IPv6 (fix round 2).
    for host in ["8.8.8.8", "134744072", "2001:4860:4860::8888"] {
        let org = Org::built(example_copy_with_no_js_listener());
        private_file(&org.data.path().join("ferrobase.toml"), &format!("[mail.smtp]\nhost = \"{host}\"\n"));
        let opened = open(org.spec(org.layers(""))).await;
        let instance = opened.unwrap_or_else(|error| panic!("the public host {host} passes: {error:#}")).instance;
        close(instance).await;
    }
}

/// S3: an admin write (the control socket) of a key of the shard, of a key of `set`, or of a secret of the env file of
/// the supervisor (also a secret of a package) is `shard_level_key`. The twin: a key that the supervisor did not set
/// passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admin_write_of_a_supervisor_key_is_refused() {
    let app = example_copy_with_no_js_listener();
    set_package_json(app.path(), &["packages"], json!(["fbtest"]));
    let org = Org::built(app);
    let env =
        "FERROBASE_MAIL_SMTP_PASSWORD=from-the-supervisor\nFERROBASE_PACKAGES_NPM_TOKENS=npm.acme.test=t1\nFERROBASE_PKG_FBTEST_TOKEN=t1\n";
    let mut layers = org.layers(env);
    layers.set.insert("retention.tombstoneDays".to_string(), "3".to_string());
    let instance = open(org.spec(layers)).await.unwrap().instance;
    let data = org.data.path();
    let refused = [
        ("settings.set", json!({"key": "http.port", "value": 1})),
        ("settings.set", json!({"key": "retention.tombstoneDays", "value": 1})),
        ("secret.set", json!({"key": "log.sentry.dsn", "value": "https://k@127.0.0.1:1/1"})),
        ("secret.set", json!({"key": "mail.smtp.password", "value": "from-the-org"})),
        ("secret.set", json!({"key": "pkg.fbtest.token", "value": "from-the-org"})),
        ("secret.remove", json!({"key": "log.sentry.dsn"})),
        ("secret.remove", json!({"key": "mail.smtp.password"})),
        ("secret.remove", json!({"key": "packages.npmTokens", "host": "npm.acme.test"})),
    ];
    for (op, args) in refused {
        let answer = control(data, op, args.clone()).await;
        assert_eq!(code_of(&answer), Some("shard_level_key"), "{op} {args}: {answer}");
        assert!(answer["error"]["message"].as_str().unwrap_or_default().contains(args["key"].as_str().unwrap()), "{answer}");
    }
    let passed = [
        ("settings.set", json!({"key": "requireMfa", "value": true})),
        ("secret.set", json!({"key": "files.s3.secretAccessKey", "value": "of-the-org"})),
        ("secret.remove", json!({"key": "files.s3.secretAccessKey"})),
    ];
    for (op, args) in passed {
        let answer = control(data, op, args.clone()).await;
        assert_eq!(code_of(&answer), None, "{op} {args}: {answer}");
    }
    close(instance).await;
}

/// A plan of the router reaches an org as a setting of the supervisor. An org write of a key that the plan sets is
/// `shard_level_key`, with the name of the key. The twin is a key that the plan does not set. It is refused for another
/// reason, because an org has no write of these keys yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_org_write_of_a_plan_key_is_refused() {
    const KEYS: [(&str, &str); 2] = [("operator.permissions", r#"{"member":["backups"]}"#), ("api.tokenStepUp", "off")];
    let org = Org::built(example_copy_with_no_js_listener());
    for (planned, value) in KEYS {
        let mut layers = org.layers("");
        layers.set.insert(planned.to_string(), value.to_string());
        let instance = open(org.spec(layers)).await.unwrap().instance;
        for (key, write) in KEYS {
            let answer = control(org.data.path(), "settings.set", json!({"key": key, "value": write})).await;
            let expected = if key == planned { "shard_level_key" } else { "invalid_request" };
            assert_eq!(code_of(&answer), Some(expected), "{key} with a plan of {planned}: {answer}");
            if key == planned {
                assert!(answer["error"]["message"].as_str().is_some_and(|message| message.contains(key)), "{answer}");
            }
        }
        close(instance).await;
    }
}

/// A key that the env file of the supervisor gives is held from an org write too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_org_write_of_a_key_of_the_supervisor_env_file_is_refused() {
    let org = Org::built(example_copy_with_no_js_listener());
    let instance = open(org.spec(org.layers("FERROBASE_API_TOKEN_STEP_UP=off\n"))).await.unwrap().instance;
    let answer = control(org.data.path(), "settings.set", json!({"key": "api.tokenStepUp", "value": "off"})).await;
    assert_eq!(code_of(&answer), Some("shard_level_key"), "{answer}");
    let answer = control(org.data.path(), "settings.set", json!({"key": "operator.permissions", "value": "{}"})).await;
    assert_eq!(code_of(&answer), Some("invalid_request"), "the twin: {answer}");
    close(instance).await;
}

/// S4: the environment of the process is not read by an org of a shard. A child process has a `FERROBASE_SYNC_` name
/// that is no key: a supervised instance opens, a standalone one is refused with the name, and the same name in the env
/// file of the supervisor refuses the supervised open too (the env file is read in its place).
#[test]
fn the_process_env_is_not_read() {
    const NAME: &str = "FERROBASE_SYNC_NO_SUCH_KEY";
    let org = Org::built(example_copy_with_no_js_listener());
    let empty = org.layers("").env_file;
    let run = |args: Vec<String>| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        guarded_output(ferrobase_test(&args).env(NAME, "1"))
    };
    let standalone = run(instance_open(org.app.path(), org.data.path(), None));
    let stderr = String::from_utf8_lossy(&standalone.stderr);
    assert!(!standalone.status.success(), "a standalone instance reads the process env: {stderr}");
    assert!(stderr.contains(&format!("{NAME} of the process environment")), "{stderr}");

    let supervised = run(instance_open(org.app.path(), org.data.path(), Some((&empty, org.prebuilt.path()))));
    let stderr = String::from_utf8_lossy(&supervised.stderr);
    assert!(supervised.status.success(), "a supervised instance does not read the process env: {stderr}");
    let ready: Value = serde_json::from_slice(&supervised.stdout).unwrap_or_else(|_| panic!("no ready line: {stderr}"));
    assert_eq!(ready["event"], "ready", "{ready}");

    let in_env_file = org.supervisor.path().join("named.env");
    private_file(&in_env_file, &format!("{NAME}=1\n"));
    let refused = run(instance_open(org.app.path(), org.data.path(), Some((&in_env_file, org.prebuilt.path()))));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "the env file of the supervisor is read: {stderr}");
    assert!(stderr.contains(&format!("{NAME} of the env file of the supervisor")), "{stderr}");
}

/// S4, the bundle (review I1): a `FERROBASE_PUBLIC_` value of the shard process does not reach the bundle of an org, as
/// the org opens its prebuilt directory and a shard never builds. The twin: a build with the same value in its
/// environment puts it in the bundle, so the app reads it.
#[test]
fn the_process_env_does_not_reach_the_bundle() {
    const MARK: &str = "mark-of-the-shard-process-7d1";
    let app = example_copy_with_no_js_listener();
    let layout = app.path().join("app/_layout.tsx");
    let source = std::fs::read_to_string(&layout).unwrap();
    std::fs::write(&layout, source + "console.info('shard-env', process.env.FERROBASE_PUBLIC_X ?? 'none')\n").unwrap();
    let org = Org::built(app);
    assert!(!holds(org.prebuilt.path(), MARK), "the build of the supervisor has no value of the shard");
    let env_file = org.layers("").env_file;
    let args = instance_open(org.app.path(), org.data.path(), Some((&env_file, org.prebuilt.path())));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = guarded_output(ferrobase_test(&args).env("FERROBASE_PUBLIC_X", MARK));
    assert!(output.status.success(), "the org opens: {}", String::from_utf8_lossy(&output.stderr));
    assert!(!holds(org.data.path(), MARK) && !holds(org.prebuilt.path(), MARK), "the value of the shard process is in no bundle");

    let twin = ferrobase_testlog::private_tempdir();
    let mut build = ferrobase(&["build", "--app", org.app.path().to_str().unwrap(), "--out", twin.path().to_str().unwrap()]);
    let built = guarded_output(build.env("FERROBASE_PUBLIC_X", MARK));
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    assert!(holds(twin.path(), MARK), "a build reads the value from its environment");
}

/// S5: the env file of the supervisor gives the secrets of an org (B2): the master key `FERROBASE_SECRET_KEY` and the
/// Sentry DSN `log.sentry.dsn`. The twin: a second open with no master key in the env file is refused, so the first one
/// took it from there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn env_file_gives_secrets() {
    let org = Org::built(example_copy_with_no_js_listener());
    let env = format!("FERROBASE_SECRET_KEY={MASTER_KEY}\nFERROBASE_LOG_SENTRY_DSN=https://public@127.0.0.1:1/1\n");
    let instance = open(org.spec(org.layers(&env))).await.unwrap().instance;
    let listed = control(org.data.path(), "secret.list", json!({})).await;
    let secrets = listed["result"]["secrets"].as_array().unwrap_or_else(|| panic!("no list: {listed}"));
    assert!(!secrets.is_empty(), "{listed}");
    let dsn = secrets.iter().find(|secret| secret["key"] == "log.sentry.dsn").unwrap_or_else(|| panic!("no DSN: {listed}"));
    assert_eq!(dsn["source"], "env", "the DSN comes from the env file of the supervisor: {dsn}");
    close(instance).await;

    let error = refused(org.spec(org.layers("")), "no master key").await;
    assert!(format!("{error:#}").contains("FERROBASE_SECRET_KEY"), "the data directory needs the key of the env file: {error:#}");
}

/// S6: the sizes of `shard.org.*` reach the pool and the database readers of an org (ruling 11). The test sizes differ
/// from each default.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_sizes_reach_the_pool_and_readers() {
    let defaults = ShardSettings::default();
    assert_eq!(defaults.max_kept_runtimes, 32, "ruling 12");
    let registry = ferrobase::serve_settings::registry().unwrap();
    let shard_set = [
        ("shard.org.writeRuntimes", "3"),
        ("shard.org.sharedThreads", "2"),
        ("shard.org.runtimeMemoryMb", "48"),
        ("shard.org.sharedCallMemoryMb", "8"),
        ("shard.org.sharedThreadMemoryMb", "40"),
        ("shard.org.loadedMemoryMaxMb", "30"),
        ("shard.org.readers", "3"),
    ];
    let layers = Layers {
        set_flags: shard_set.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect(),
        ..Layers::default()
    };
    let shard = ShardSettings::resolve(&layers, &registry).unwrap();
    let sizes = OrgSizes {
        write_runtimes: 3,
        shared_threads: 2,
        runtime_memory_mb: 48,
        shared_call_memory_mb: 8,
        shared_thread_memory_mb: 40,
        loaded_memory_max_mb: 30,
        readers: 3,
    };
    assert_eq!(shard.org, sizes, "the keys shard.org.*");

    let org = Org::built(example_copy_with_no_js_listener());
    let instance = open(org.spec(org.layers("").with_sizes(&shard.org))).await.unwrap().instance;
    let (pool, readers) = instance.sizes_for_tests();
    let mib = 1024 * 1024;
    assert_eq!(pool.write_runtimes, 3);
    assert_eq!(pool.shared_threads, 2);
    assert_eq!(pool.runtime.memory_bytes, 48 * mib);
    assert_eq!(pool.shared_call_memory_bytes, 8 * mib);
    assert_eq!(pool.shared_thread_memory_bytes, 40 * mib);
    assert_eq!(pool.runtime.loaded_memory_max_bytes, 30 * mib);
    assert_eq!(readers, ferrobase_data::Readers { open: 3, max_idle: 3 }, "Options::readers");
    // The reads of the org after its open hold readers at times: the count is taken when no read holds one. The wait
    // blocks, so it leaves this worker of the runtime to the other tasks.
    let idle = tokio::task::block_in_place(|| instance.idle_readers_when_free_for_tests(HANG_GUARD));
    let idle = idle.unwrap_or_else(|| panic!("a read still holds a reader after {HANG_GUARD:?}"));
    assert!((1..=3).contains(&idle), "the pool of readers keeps at most 3: {idle}");
    close(instance).await;
}

/// S6, the defaults (the ruling of concern 1, and review minor 6): an org with no sizes in `set` gets the sizes of
/// `OrgSizes::default()`, and they open a real app with jobs and `after` hooks (the example): 2 write runtimes give 1
/// server session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_org_sizes_open_an_app_with_jobs() {
    let expected = OrgSizes {
        write_runtimes: 2,
        shared_threads: 1,
        runtime_memory_mb: 64,
        shared_call_memory_mb: 16,
        shared_thread_memory_mb: 80,
        loaded_memory_max_mb: 60,
        readers: 2,
    };
    let org = Org::built(example_copy_with_no_js_listener());
    let opened = open(org.spec(org.layers(""))).await;
    let instance = opened.unwrap_or_else(|error| panic!("the default sizes open the example: {error:#}")).instance;
    let (pool, readers) = instance.sizes_for_tests();
    assert_eq!(OrgSizes::default(), expected, "ruling 11, with 2 write runtimes");
    assert_eq!((pool.write_runtimes, pool.server_sessions, pool.shared_threads), (2, 1, 1), "the pool of the defaults");
    assert_eq!(pool.runtime.memory_bytes, 64 * 1024 * 1024);
    assert_eq!(readers, ferrobase_data::Readers { open: 2, max_idle: 2 }, "the readers of the defaults");
    close(instance).await;
}

/// `shard.org.loadedMemoryMaxMb` (G148): 60 by default, the largest size whose place fits the default thread (80 MiB
/// with calls of 16 MiB); given to each org as `serverCode.loadedMemoryMaxMb`; 0 is refused.
#[test]
fn the_loaded_memory_max_of_an_org_is_a_shard_setting() {
    let registry = ferrobase::serve_settings::registry().unwrap();
    let resolve = |value: Option<&str>| {
        let set_flags = value.map(|value| ("shard.org.loadedMemoryMaxMb".to_string(), value.to_string()));
        ShardSettings::resolve(&Layers { set_flags: set_flags.into_iter().collect(), ..Layers::default() }, &registry)
    };
    let given = |value: Option<&str>| resolve(value).unwrap().org.set_entries().remove("serverCode.loadedMemoryMaxMb");
    assert_eq!(given(None).as_deref(), Some("60"));
    assert_eq!(given(Some("40")).as_deref(), Some("40"));
    let error = format!("{:#}", resolve(Some("0")).unwrap_err());
    assert!(error.contains("shard.org.loadedMemoryMaxMb"), "{error}");
    // One place (the most loaded size, the call memory of 16 and a quarter of it) must fit the thread of 80.
    let error = format!("{:#}", resolve(Some("61")).unwrap_err());
    assert!(error.contains("shard.org.sharedThreadMemoryMb") && error.contains("shard.org.loadedMemoryMaxMb"), "{error}");
    assert!(resolve(Some("60")).is_ok());
}

/// S7: an org of a shard prints no setup token (G19): the supervisor makes the first superuser through the control
/// socket. The twin: a standalone instance on a new data directory prints it.
#[test]
fn no_setup_token_is_printed() {
    let org = Org::built(example_copy_with_no_js_listener());
    let env_file = org.layers("").env_file;
    let run = |supervised: bool| {
        let data = ferrobase_testlog::private_tempdir();
        let args = instance_open(org.app.path(), data.path(), supervised.then(|| (env_file.as_path(), org.prebuilt.path())));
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
