//! The native check of an operation (plan 4e, Task 15, rulings 19 and 49). On a `serve --native`, step 1 compares the
//! native modules of the new set with the `native.json` of the current release of each active line of the channel: a
//! line that lacks one refuses the plan with `native_modules_changed`, unless the request has `--new-store-binary`; then
//! step 7 retires each such line, so a phone of that binary gets 426 `update_app`. With no `--native`, and on the direct
//! path, the check is skipped with one `info` line `native_check_skipped`. An operator package with client parts gives
//! its routes and its native modules to the web build and to the native bundle of the operation, with no absolute path.
//!
//! The tests run the real binary on a copy of `tests/fixtures/ops` with a small native client, as `operation_ota.rs`
//! does. The operator package `extra` of these tests is a copy of `extra-1.0.0` with a route and the native module
//! `react-native-keychain`, which the app's `package.json` lists and `node_modules` holds.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Data and app directories are `tempdir`s
//! with mode 0700. A test waits on the ready line, a log line or the answer of a command; `HANG_GUARD` is a failure path
//! only.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::Receiver,
};

use common::{Server, copy_dir, ferrobase, private_dir};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");
const PUBLIC_URL: &str = "http://localhost";
const MODULE: &str = "react-native-keychain";

/// The `package.json` of the native client: with the native module listed, or with no dependency.
fn package_json(listed: bool) -> String {
    let dependencies = if listed { format!(",\n    \"dependencies\": {{ \"{MODULE}\": \"11.0.0\" }}") } else { String::new() };
    format!(
        "{{\n    \"name\": \"ops-fixture\",\n    \"private\": true,\n    \"version\": \"0.0.0\",\n    \"type\": \"module\"{dependencies}\n}}\n"
    )
}

/// The one route of the shell.
const ROUTE: &str = "import { Text } from 'react-native'\n\nexport default function Home() {\n    return <Text>home</Text>\n}\n";

/// The manifest of the operator package `extra` with client parts: the default `routes` directory and a native module.
const EXTRA_MANIFEST: &str = "import { defineManifest } from '@ferrobase/client/manifest'\n\n\
export default defineManifest({\n\
    name: 'extra',\n\
    version: '1.0.0',\n\
    description: 'An operator package with a route and a native module',\n\
    peerVersions: { ferrobase: '*', demo: '^1' },\n\
    server: 'server/index.ts',\n\
    nativeModules: ['react-native-keychain'],\n\
})\n";

/// The route of the operator package: `/extra`.
const EXTRA_ROUTE: &str =
    "import { Text } from 'react-native'\n\nexport default function ExtraHome() {\n    return <Text>extra package home</Text>\n}\n";

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// A copy of the fixture with a native client and the operator package `extra-native`, and an empty data directory.
struct Fixture {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    /// `listed`: the app's `package.json` lists the native module.
    fn new(listed: bool) -> Fixture {
        let root = private_dir();
        copy_dir(Path::new(FIXTURE), root.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        let app = root.path().join("app");
        std::os::unix::fs::symlink(modules, app.join("node_modules")).unwrap();
        std::fs::create_dir_all(app.join("app")).unwrap();
        std::fs::write(app.join("app/index.tsx"), ROUTE).unwrap();
        let extra = root.path().join("extra-native");
        copy_dir(&root.path().join("extra-1.0.0"), &extra);
        std::fs::write(extra.join("manifest.ts"), EXTRA_MANIFEST).unwrap();
        std::fs::create_dir_all(extra.join("routes")).unwrap();
        std::fs::write(extra.join("routes/index.tsx"), EXTRA_ROUTE).unwrap();
        let fixture = Fixture { root, data: private_dir() };
        fixture.list_module(listed);
        fixture
    }

    fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }

    fn data(&self) -> &Path {
        self.data.path()
    }

    /// Writes the app's `package.json` with the native module listed or not.
    fn list_module(&self, listed: bool) {
        std::fs::write(self.app().join("package.json"), package_json(listed)).unwrap();
    }

    /// The directory of the operator package `extra` with client parts, as the operator gives it, and its canonical form.
    fn extra_dirs(&self) -> (PathBuf, PathBuf) {
        let dir = self.root.path().join("extra-native");
        let canonical = dir.canonicalize().unwrap();
        (dir, canonical)
    }

    /// The spec of the operator package `extra` with client parts.
    fn spec(&self) -> String {
        self.extra_dirs().1.to_string_lossy().into_owned()
    }

    /// Registers the iOS record of the binary of the app as it is now (the link set of a plain JavaScript build, as
    /// `operation_ota.rs` does); gives its fingerprint.
    fn register_ios(&self) -> String {
        let app = self.app();
        let out = self.root.path().join("link-set-build");
        run(&["build-native", "--app", text(&app), "--platform", "ios", "--plain-js", "--out", text(&out)]);
        let native: Value = serde_json::from_slice(&std::fs::read(out.join("native.json")).unwrap()).unwrap();
        let set = native["iosLinkSet"].clone();
        assert!(set.is_object(), "{native}");
        std::fs::remove_dir_all(&out).unwrap();
        std::fs::create_dir_all(app.join("ios")).unwrap();
        std::fs::write(app.join("ios/one-link-set.json"), set.to_string()).unwrap();
        let fingerprint =
            ferrobase_build::fingerprint(&app, ferrobase_build::Platform::Ios, ferrobase_build::BYTECODE_VERSION).unwrap().value;
        std::fs::remove_dir_all(app.join("ios")).unwrap();
        let record = self.root.path().join("record.json");
        std::fs::write(&record, set.to_string()).unwrap();
        run(&["ota", "register", "--data", text(self.data()), "--fingerprint", &fingerprint, "--record", text(&record)]);
        fingerprint
    }

    /// `ferrobase package <args> --app <app> --data <data> --json` (through the server that holds the data directory,
    /// or with no server), with `RUST_LOG=info`.
    fn op(&self, args: &[&str]) -> Run {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(self.app()).arg("--data").arg(self.data()).arg("--json").env("RUST_LOG", "info");
        Run::of(&mut command)
    }

    /// [`Fixture::op`] on a blocking thread.
    async fn op_async(&self, args: &[&str]) -> Run {
        let (app, data) = (self.app(), self.data().to_path_buf());
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        ferrobase_log::spawn_blocking(move || {
            let mut command = ferrobase(&["package"]);
            command.args(&args).arg("--app").arg(app).arg("--data").arg(data).arg("--json").env("RUST_LOG", "info");
            Run::of(&mut command)
        })
        .await
        .unwrap()
    }

    /// `ferrobase package list --json`: the installed packages.
    fn packages(&self) -> Value {
        let mut command = ferrobase(&["package", "list", "--data", text(self.data()), "--json"]);
        let run = Run::of(&mut command);
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        run.json()["packages"].clone()
    }

    /// Starts `ferrobase serve` with the native arguments `native`.
    fn serve(&self, native: &[&str]) -> Serving {
        self.serve_with(native, &[])
    }

    /// The number of rows of `_package_ops` (read only, beside the server).
    fn op_rows(&self) -> i64 {
        let conn =
            ferrobase_data::connection::open_with_flags(self.data().join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        conn.query_row("SELECT count(*) FROM _package_ops", [], |row| row.get(0)).unwrap()
    }

    /// Each file below `backups/pre-migration/` of the data directory, where an operation keeps its backup (none when it
    /// does not exist).
    fn backup_files(&self) -> Vec<PathBuf> {
        let dir = self.data().join("backups/pre-migration");
        if !dir.exists() {
            return Vec::new();
        }
        files_below(&dir).into_iter().map(|(path, _)| path).collect()
    }

    /// Starts `ferrobase serve` with the native arguments `native` and the environment `env`.
    fn serve_with(&self, native: &[&str], env: &[(&str, &str)]) -> Serving {
        let mut command = ferrobase(&["serve", "--app", text(&self.app()), "--data", text(self.data())]);
        command.args(["--port", "0", "--public-url", PUBLIC_URL, "--test-held-limits"]).args(native).env("RUST_LOG", "info");
        command.envs(env.iter().copied());
        Serving::start(command)
    }

    /// The bytes of the index of the update store.
    fn index_bytes(&self) -> Vec<u8> {
        std::fs::read(self.data().join("ota/index.json")).unwrap()
    }

    /// The line `production ios <fingerprint>` of the index of the update store.
    fn ios_line(&self, fingerprint: &str) -> Value {
        let index: Value = serde_json::from_slice(&self.index_bytes()).unwrap();
        let line = index["channels"]["production"]["ios"][fingerprint].clone();
        assert!(line.is_object(), "no line production ios {fingerprint}: {index}");
        line
    }

    /// The directory of the update `id` of the store.
    fn update_dir(&self, id: &str) -> PathBuf {
        self.data().join("ota/updates").join(id)
    }

    /// The `native.json` of the update `id` of the store.
    fn update_native(&self, id: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.update_dir(id).join("native.json")).unwrap()).unwrap()
    }
}

/// `ferrobase <args>`, which must pass.
fn run(args: &[&str]) {
    let output = common::guarded_output(&mut ferrobase(args));
    assert_eq!(output.status.code(), Some(0), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

/// The end of one command.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The end of `command`, under `HANG_GUARD`.
    fn of(command: &mut Command) -> Run {
        let output = common::guarded_output(command);
        Run {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}\nstderr: {}", self.stdout, self.stderr))
    }
}

/// A `serve` that runs, its ready line and the lines of its log. Its drop stops it.
struct Serving {
    server: Server,
    ready: Value,
    lines: Receiver<String>,
    /// Each line read so far, in order.
    seen: Vec<String>,
}

impl Serving {
    fn start(mut command: Command) -> Serving {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (sent, lines) = std::sync::mpsc::channel();
        ferrobase_log::spawn_thread(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if sent.send(line).is_err() {
                    break;
                }
            }
        });
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let Ok(ready) = serde_json::from_str::<Value>(&line) else {
            let ended = child.wait().unwrap();
            let log: Vec<String> = lines.try_iter().collect();
            panic!("no ready line: {line:?}; the server ended with {ended}: {}", log.join("\n"));
        };
        assert_eq!(ready["event"], "ready", "{ready}");
        let url = ready["url"].as_str().unwrap().to_string();
        Serving { server: Server { child, url }, ready, lines, seen: Vec::new() }
    }

    /// Sends `signal` to the process.
    fn signal(&self, signal: nix::sys::signal::Signal) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.server.child.id()).unwrap());
        nix::sys::signal::kill(pid, signal).unwrap();
    }

    /// The update id of the ready line for iOS, and its fingerprint.
    fn ios_update(&self) -> (String, String) {
        let ios = &self.ready["updates"]["ios"];
        let (id, fingerprint) = (ios["updateId"].as_str(), ios["fingerprint"].as_str());
        let (Some(id), Some(fingerprint)) = (id, fingerprint) else { panic!("no iOS update in the ready line: {}", self.ready) };
        (id.to_string(), fingerprint.to_string())
    }

    /// The next line of the log that `wanted` accepts (each line read is kept in `seen`).
    fn wait_line(&mut self, wanted: impl Fn(&str) -> bool) -> String {
        loop {
            match self.lines.recv_timeout(HANG_GUARD) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if wanted(&line) {
                        return line;
                    }
                }
                Err(error) => panic!("no wanted line on stderr in {HANG_GUARD:?}: {error}\n{}", self.seen.join("\n")),
            }
        }
    }

    /// The status and the body of the OTA manifest of the line `production ios <fingerprint>`, for a client whose bundle
    /// has the bytecode version `bytecode`.
    async fn manifest(&self, fingerprint: &str, bytecode: u64) -> (u16, String) {
        let url = format!("{}/ota/v1/production/hbc-{bytecode}/ios/{fingerprint}/manifest.json", self.server.url);
        ferrobase_log::spawn_blocking(move || {
            let (status, response) = match ureq::get(&url).call() {
                Ok(response) => (response.status(), response),
                Err(ureq::Error::Status(code, response)) => (code, response),
                Err(error) => panic!("{url}: {error}"),
            };
            (status, response.into_string().unwrap())
        })
        .await
        .unwrap()
    }
}

/// The text of `bytes` in which a path is looked for (lossy: a path is ASCII here).
fn has_text(bytes: &[u8], wanted: &str) -> bool {
    bytes.windows(wanted.len()).any(|window| window == wanted.as_bytes())
}

/// Each file below `dir`, with its path.
fn files_below(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_below(&path));
        } else {
            let bytes = std::fs::read(&path).unwrap();
            found.push((path, bytes));
        }
    }
    found
}

/// O1: an install whose package needs a native module that the binary of the line does not have (the binary is of an app
/// that did not list the module; the app lists it now) is refused in step 1 with `native_modules_changed`, naming the
/// module and the line; `_packages`, `_package_ops`, `backups/` and the update store stay as they were. The twin:
/// `--dry-run` shows the plan with `nativeModules`, the line and the added module.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_native_module_is_refused() {
    let fixture = Fixture::new(false);
    let fingerprint = fixture.register_ios();
    let serving = fixture.serve(&["--native", "ios"]);
    let (old, line) = serving.ios_update();
    assert_eq!(line, fingerprint, "{}", serving.ready);
    fixture.list_module(true);
    let packages_before = fixture.packages();
    let store_before = fixture.index_bytes();
    let spec = fixture.spec();

    let plan = fixture.op_async(&["install", &spec, "--dry-run"]).await;
    let value = plan.json();
    assert_eq!(plan.code, Some(0), "{value}\n{}", plan.stderr);
    let native = &value["plan"]["nativeModules"];
    assert_eq!(native["new"], json!([MODULE]), "{value}");
    assert_eq!(native["lines"], json!([{"platform": "ios", "fingerprint": fingerprint, "added": [MODULE]}]), "{value}");

    let run = fixture.op_async(&["install", &spec]).await;
    let value = run.json();
    assert_eq!((run.code, value["code"].as_str()), (Some(1), Some("native_modules_changed")), "{value}\n{}", run.stderr);
    let details = value["details"].to_string();
    assert!(details.contains(MODULE) && details.contains(&fingerprint) && details.contains("ios"), "{value}");
    assert_eq!(fixture.packages(), packages_before, "no package row changed");
    assert_eq!(fixture.op_rows(), 0, "a refusal of step 1 writes no operation row");
    assert!(fixture.backup_files().is_empty(), "a refusal of step 1 makes no backup: {:?}", fixture.backup_files());
    assert_eq!(fixture.index_bytes(), store_before, "the update store is the one of before");
    assert_eq!(fixture.ios_line(&fingerprint)["current"], old.as_str());
}

/// O2: with `--new-store-binary`, the operation is `done`. The old line (a binary of an app that did not list the
/// module) is inactive and its manifest request gets 426 `update_app`; the new line (the app lists the module now) serves
/// the update of the new set.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_store_binary_retires_the_old_line() {
    let fixture = Fixture::new(true);
    let new_line = fixture.register_ios();
    fixture.list_module(false);
    let old_line = fixture.register_ios();
    assert_ne!(old_line, new_line, "the listed module is a part of the fingerprint");
    let serving = fixture.serve(&["--native", "ios"]);
    let (old, line) = serving.ios_update();
    assert_eq!(line, old_line, "{}", serving.ready);
    let bytecode = fixture.update_native(&old)["bytecodeVersion"].as_u64().unwrap();
    assert_eq!(serving.manifest(&old_line, bytecode).await.0, 200, "the old line serves before the operation");
    // The new store binary is built from the app that lists the module.
    fixture.list_module(true);

    let run = fixture.op_async(&["install", &fixture.spec(), "--new-store-binary"]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(0), Some("done")), "{value}\n{}", run.stderr);
    let lines = &value["plan"]["nativeModules"]["lines"];
    assert_eq!(lines, &json!([{"platform": "ios", "fingerprint": old_line, "added": [MODULE]}]), "{value}");

    let retired = fixture.ios_line(&old_line);
    assert_eq!(retired["active"], false, "{retired}");
    let (status, body) = serving.manifest(&old_line, bytecode).await;
    assert_eq!(status, 426, "{body}");
    assert!(body.contains("update_app"), "{body}");
    let served = fixture.ios_line(&new_line);
    assert_eq!(served["active"], true, "{served}");
    let new = served["current"].as_str().unwrap().to_string();
    assert_eq!(fixture.update_native(&new)["nativeModules"], json!([MODULE]));
    let (status, body) = serving.manifest(&new_line, bytecode).await;
    assert_eq!(status, 200, "{body}");
    let manifest: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(manifest["id"], new.as_str(), "{body}");
}

/// O3: a `serve` with no `--native` does not compare native modules: the install passes and the log has
/// `native_check_skipped`. The same on the direct path (no server).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_native_no_check() {
    let fixture = Fixture::new(true);
    let mut serving = fixture.serve(&[]);
    let run = fixture.op_async(&["install", &fixture.spec()]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(0), Some("done")), "{value}\n{}", run.stderr);
    assert_eq!(value["plan"]["nativeModules"], Value::Null, "{value}");
    serving.wait_line(|line| line.contains("native_check_skipped"));
    drop(serving);

    let direct = Fixture::new(true);
    drop(direct.serve(&[]));
    let run = direct.op(&["install", &direct.spec()]);
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(0), Some("done")), "{value}\n{}", run.stderr);
    assert_eq!(value["plan"]["nativeModules"], Value::Null, "{value}");
    assert!(run.stderr.contains("native_check_skipped"), "{}", run.stderr);
}

/// O4 (ruling 49): the native bundle that an operation releases has the routes and the native modules of its operator
/// package: the bundle has the route key `/app/extra/index.tsx` and its `native.json` has the module; the web build of the
/// operation has the route `/extra/index`. No file of either holds the path of the operator package's directory. The line
/// of the binary has the fingerprint of the app, whose `package.json` lists the module (ruling 19a), so it is not changed:
/// the operation needs no `--new-store-binary`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_operation_bundle_has_the_client_parts() {
    let fixture = Fixture::new(true);
    let fingerprint = fixture.register_ios();
    let serving = fixture.serve(&["--native", "ios"]);
    let (old, _) = serving.ios_update();

    let run = fixture.op_async(&["install", &fixture.spec()]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(0), Some("done")), "{value}\n{}", run.stderr);
    let lines = &value["plan"]["nativeModules"]["lines"];
    assert_eq!(lines, &json!([{"platform": "ios", "fingerprint": fingerprint, "added": []}]), "{value}");
    let operation = value["operation"].as_str().unwrap().to_string();

    // The operation released to the line of the app's binary, which links the module: that line stays active.
    let line = fixture.ios_line(&fingerprint);
    let new = line["current"].as_str().unwrap().to_string();
    assert_ne!(new, old, "{line}");
    assert_eq!(line["active"], true, "{line}");
    let native = fixture.update_native(&new);
    assert_eq!(native["nativeModules"], json!([MODULE]), "{native}");
    let launch = std::fs::read(fixture.update_dir(&new).join(native["launch"].as_str().unwrap())).unwrap();
    assert!(has_text(&launch, "/app/extra/index.tsx"), "the bundle has the route key of the package");

    let web = fixture.data().join("packages/ops").join(&operation);
    let build: Value = serde_json::from_slice(&std::fs::read(web.join("build.json")).unwrap()).unwrap();
    assert!(build["routes"]["/extra/index"].is_string(), "{build}");

    let (given, canonical) = fixture.extra_dirs();
    let mut files = files_below(&fixture.update_dir(&new));
    files.extend(files_below(&web).into_iter().filter(|(path, _)| !path.starts_with(web.join("server"))));
    assert!(!files.is_empty());
    for (path, bytes) in &files {
        for dir in [&given, &canonical] {
            assert!(!has_text(bytes, text(dir)), "{} holds the path {}", path.display(), dir.display());
        }
    }
}

/// O5 (ruling 19a): a line whose fingerprint is the app's own (the app lists the module, so its binary links it) is not
/// changed, also with `--new-store-binary` and when the release to it fails (the fault `publish`): the operation ends
/// `done_with_errors` with `release_failed`, and the line stays active with its update of before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_of_the_apps_fingerprint_is_never_retired() {
    let fixture = Fixture::new(true);
    let fingerprint = fixture.register_ios();
    let serving = fixture.serve_with(&["--native", "ios"], &[("FERROBASE_TEST_OP_FAULT", "publish")]);
    let (old, _) = serving.ios_update();

    let run = fixture.op_async(&["install", &fixture.spec(), "--new-store-binary"]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("done_with_errors")), "{value}\n{}", run.stderr);
    assert_eq!((&value["error"]["step"], &value["error"]["code"]), (&json!("publish"), &json!("release_failed")), "{value}");
    let lines = &value["plan"]["nativeModules"]["lines"];
    assert_eq!(lines, &json!([{"platform": "ios", "fingerprint": fingerprint, "added": []}]), "{value}");
    let line = fixture.ios_line(&fingerprint);
    assert_eq!((&line["active"], &line["current"]), (&json!(true), &json!(old)), "{line}");
}

/// `text` with its last character changed: a name of the same form (an update id, a fingerprint) that the store does
/// not hold.
fn changed_last(text: &str) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    let last = chars.last_mut().unwrap();
    *last = match *last {
        '0'..='8' | 'a'..='y' | 'A'..='Y' => char::from(*last as u8 + 1),
        '9' => '0',
        'z' => 'a',
        _ => 'A',
    };
    chars.into_iter().collect()
}

impl Fixture {
    /// Writes into the index of the update store the line `<channel> ios <fingerprint>`: a copy of the line
    /// `production ios <from>` whose releases name an update that the store does not hold. Its current update then does
    /// not verify.
    fn damaged_line(&self, channel: &str, from: &str, fingerprint: &str) {
        let mut index: Value = serde_json::from_slice(&self.index_bytes()).unwrap();
        let line = index["channels"]["production"]["ios"][from].clone();
        let current = line["current"].as_str().unwrap().to_string();
        let text = line.to_string().replace(&current, &changed_last(&current));
        index["channels"][channel]["ios"][fingerprint] = serde_json::from_str(&text).unwrap();
        std::fs::write(self.data().join("ota/index.json"), serde_json::to_vec_pretty(&index).unwrap()).unwrap();
    }
}

/// Final review of 4e, I2: a damaged line of another channel does not stop the native check, which judges the lines of
/// its own channel only: the operation is `done`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_line_of_another_channel_does_not_stop_the_check() {
    let fixture = Fixture::new(true);
    let fingerprint = fixture.register_ios();
    let _serving = fixture.serve(&["--native", "ios"]);
    fixture.damaged_line("beta", &fingerprint, &fingerprint);

    let run = fixture.op_async(&["install", &fixture.spec()]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(0), Some("done")), "{value}\n{}", run.stderr);
    let lines = &value["plan"]["nativeModules"]["lines"];
    assert_eq!(lines, &json!([{"platform": "ios", "fingerprint": fingerprint, "added": []}]), "{value}");
}

/// Final review of 4e, I2: an active line of the checked channel whose current update does not verify is refused with
/// `native_line_unreadable`, which names the line; nothing changes. With `--new-store-binary` the operation goes on and
/// retires that line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_checked_line_is_refused_unless_a_new_store_binary() {
    let fixture = Fixture::new(true);
    let fingerprint = fixture.register_ios();
    let _serving = fixture.serve(&["--native", "ios"]);
    let damaged = changed_last(&fingerprint);
    fixture.damaged_line("production", &fingerprint, &damaged);
    let store_before = fixture.index_bytes();

    let run = fixture.op_async(&["install", &fixture.spec()]).await;
    let value = run.json();
    assert_eq!((run.code, value["code"].as_str()), (Some(1), Some("native_line_unreadable")), "{value}\n{}", run.stderr);
    let details = value["details"].to_string();
    assert!(details.contains(&damaged) && details.contains("production ios"), "{value}");
    assert_eq!(fixture.op_rows(), 0, "a refusal of step 1 writes no operation row");
    assert_eq!(fixture.index_bytes(), store_before, "the update store is the one of before");

    let run = fixture.op_async(&["install", &fixture.spec(), "--new-store-binary"]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(0), Some("done")), "{value}\n{}", run.stderr);
    assert_eq!(fixture.ios_line(&damaged)["active"], false, "the damaged line is retired");
    assert_eq!(fixture.ios_line(&fingerprint)["active"], true, "the line of the app stays");
}

/// Final review of 4e, M1: a `SIGHUP` reload whose new base set (a package of the app with a native module) needs a module
/// that the binary of a line does not have is refused with `native_modules_changed`. A reload has no flag, so the text
/// names what the operator can do: an operation with `--new-store-binary`, or `ferrobase ota retire` for the line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reload_refused_for_a_native_module_says_how_to_go_on() {
    let fixture = Fixture::new(false);
    let fingerprint = fixture.register_ios();
    let mut serving = fixture.serve(&["--native", "ios"]);
    fixture.list_module(true);
    copy_dir(&fixture.extra_dirs().0, &fixture.app().join("packages/extra"));
    serving.signal(nix::sys::signal::Signal::SIGHUP);
    let line =
        serving.wait_line(|line| ["reloaded", "reload_operation", "base_set_refused", "reload_failed"].iter().any(|w| line.contains(w)));
    assert!(line.contains("base_set_refused") && line.contains("native_modules_changed"), "{line}");
    assert!(line.contains("a SIGHUP reload has no --new-store-binary"), "{line}");
    assert!(line.contains("run the change as an operation with --new-store-binary"), "{line}");
    let retire = format!("ferrobase ota retire --channel production --platform ios --fingerprint {fingerprint}");
    assert!(line.contains(&retire), "{line}");
    assert!(!line.contains("pass --new-store-binary to go on"), "{line}");
}
