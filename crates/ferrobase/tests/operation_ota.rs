//! The OTA release of an operation (plan 4c, Task 14): a package operation on a `serve --native ios` builds the native
//! bundle of the new set in step 3 and releases it to the update store in step 7, with the source `serve`; the hub then
//! refuses a native `hello` whose update id the store holds on a line whose current update differs (ruling 18). A
//! release that fails ends the operation `done_with_errors` with the step `publish`, and the new generation serves.
//!
//! The tests run the real binary on a copy of `tests/fixtures/ops` (the fixture of Task 11) with a small native client
//! (`package.json` and one route), so that the app has a native build. The iOS record of the store is registered as
//! `ota_serve.rs` does: the link set of a plain JavaScript build gives the fingerprint of the binary.
//!
//! Test rules: no sleep, no poll, no time bound, no random input, no fixed port. Data and app directories are `tempdir`s
//! with mode 0700. A test waits on the ready line, a log line, the answer of a command or a frame; `HANG_GUARD` is a
//! failure path only.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{
    io::{BufRead as _, BufReader},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc::Receiver},
};

use common::{Server, copy_dir, ferrobase, token_for};
use ferrobase_sync::test_support::{Client, HANG_GUARD, test_id};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");
const PUBLIC_URL: &str = "http://localhost";
/// An update id that the store never had: the embedded bundle of a store binary (a fixed value, no random input).
const EMBEDDED_UPDATE: &str = "0123456789abcdef0123456789abcdef";

/// The `package.json` and the one route of the native client of the copy. The route shows the schema version of its
/// build, as the client library reads it for its `hello`: a set with another schema gives another bundle.
const PACKAGE_JSON: &str =
    "{\n    \"name\": \"ops-fixture\",\n    \"private\": true,\n    \"version\": \"0.0.0\",\n    \"type\": \"module\"\n}\n";
const ROUTE: &str = "import { Text } from 'react-native'\n\ndeclare const __FERROBASE_SCHEMA_VERSION__: string | undefined\n\nexport default function Home() {\n    return <Text>{typeof __FERROBASE_SCHEMA_VERSION__ === 'string' ? __FERROBASE_SCHEMA_VERSION__ : 'none'}</Text>\n}\n";

/// A directory with mode 0700.
fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// A copy of the fixture with a native client, and an empty data directory.
struct Fixture {
    root: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        let root = private_dir();
        copy_dir(Path::new(FIXTURE), root.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        let app = root.path().join("app");
        std::os::unix::fs::symlink(modules, app.join("node_modules")).unwrap();
        std::fs::write(app.join("package.json"), PACKAGE_JSON).unwrap();
        std::fs::create_dir_all(app.join("app")).unwrap();
        std::fs::write(app.join("app/index.tsx"), ROUTE).unwrap();
        Fixture { root, data: private_dir() }
    }

    fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }

    fn data(&self) -> &Path {
        self.data.path()
    }

    /// The canonical path of an operator directory of the copy, as a spec.
    fn spec(&self, name: &str) -> String {
        self.root.path().join(name).canonicalize().unwrap().to_string_lossy().into_owned()
    }

    /// Registers the iOS record of the binary of the app (the link set of its bundle) in the store of the data
    /// directory; gives its fingerprint. As `ota_serve.rs`: the link set of a plain JavaScript build, written as
    /// `ios/one-link-set.json`, gives the fingerprint of the binary; the file is deleted again.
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

    /// `ferrobase package <args> --app <app> --data <data> --json`, through the server that holds the data directory.
    fn op(&self, args: &[&str]) -> Run {
        let mut command = ferrobase(&["package"]);
        command.args(args).arg("--app").arg(self.app()).arg("--data").arg(self.data()).arg("--json");
        Run::of(&mut command)
    }

    /// [`Fixture::op`] on a blocking thread, for a test that keeps a socket open meanwhile.
    async fn op_async(self: &Arc<Self>, args: &[&str]) -> Run {
        let (fixture, args) = (self.clone(), args.iter().map(ToString::to_string).collect::<Vec<_>>());
        ferrobase_log::spawn_blocking(move || fixture.op(&args.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap()
    }

    /// Starts `ferrobase serve --native ios` with `env`.
    fn serve_native(&self, env: &[(&str, &str)]) -> Serving {
        self.serve_with(env, &["--native", "ios"])
    }

    /// Starts `ferrobase serve` with `env` and the native arguments `native`.
    fn serve_with(&self, env: &[(&str, &str)], native: &[&str]) -> Serving {
        Serving::start(self.serve_command(env, native))
    }

    /// The command of `ferrobase serve` with `env` and the native arguments `native`.
    fn serve_command(&self, env: &[(&str, &str)], native: &[&str]) -> Command {
        let mut command = ferrobase(&["serve", "--app", text(&self.app()), "--data", text(self.data())]);
        command.args(["--port", "0", "--public-url", PUBLIC_URL, "--test-held-limits"]).args(native).env("RUST_LOG", "info");
        for (name, value) in env {
            command.env(name, value);
        }
        command
    }

    /// A `build-native --fingerprint` output of the app for Android in `<root>/prebuilt-android` (the fingerprint of the
    /// app's binary), for `--prebuilt-native`.
    fn prebuilt_android(&self) -> PathBuf {
        let app = self.app();
        let fingerprint =
            ferrobase_build::fingerprint(&app, ferrobase_build::Platform::Android, ferrobase_build::BYTECODE_VERSION).unwrap().value;
        let out = self.root.path().join("prebuilt-android");
        run(&["build-native", "--app", text(&app), "--platform", "android", "--fingerprint", &fingerprint, "--out", text(&out)]);
        out
    }

    /// The `native.json` of the update `id` of the store.
    fn update_native(&self, id: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.data().join("ota/updates").join(id).join("native.json")).unwrap()).unwrap()
    }

    /// Lets a gate of a test fault go on: one line on `<data>/test-gate.sock`.
    fn open_gate(&self) {
        use std::io::Write as _;
        let mut stream = std::os::unix::net::UnixStream::connect(self.data().join("test-gate.sock")).unwrap();
        stream.write_all(b"go\n").unwrap();
    }

    /// The token of the test user `ann`, made on a blocking thread.
    async fn token(&self) -> String {
        let data = self.data().to_path_buf();
        ferrobase_log::spawn_blocking(move || token_for(&data, "ann")).await.unwrap()
    }

    /// The bytes of the index of the update store.
    fn index_bytes(&self) -> Vec<u8> {
        std::fs::read(self.data().join("ota/index.json")).unwrap()
    }

    /// The line `production ios <fingerprint>` of the index of the update store.
    fn ios_line(&self, fingerprint: &str) -> Value {
        self.line("ios", fingerprint)
    }

    /// The line `production <platform> <fingerprint>` of the index of the update store.
    fn line(&self, platform: &str, fingerprint: &str) -> Value {
        let index: Value = serde_json::from_slice(&self.index_bytes()).unwrap();
        let line = index["channels"]["production"][platform][fingerprint].clone();
        assert!(line.is_object(), "no line production {platform} {fingerprint}: {index}");
        line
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
    /// The end of `command`, under `HANG_GUARD`: a command that waits for ever fails the test.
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

    fn port(&self) -> u16 {
        self.server.port()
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
}

/// A socket with `hello` of `token` and the fields `fields`, and its first answer.
async fn hello(port: u16, token: &str, fields: Value) -> (Client, Value) {
    let mut client = Client::connect_raw(port).await;
    let mut frame = json!({"t": "hello", "protocol": 8, "token": token});
    for (key, value) in fields.as_object().unwrap() {
        frame[key] = value.clone();
    }
    client.send(frame).await;
    let answer = client.next().await;
    (client, answer)
}

/// A `hello` with `fields` gets `ready`.
async fn ready(port: u16, token: &str, fields: Value) -> Client {
    let (client, answer) = hello(port, token, fields.clone()).await;
    assert_eq!(answer["t"], "ready", "{fields}: {answer}");
    client
}

/// A `hello` with `fields` is refused with 4005.
async fn refused_4005(port: u16, token: &str, fields: Value) {
    let (mut client, answer) = hello(port, token, fields.clone()).await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("generation_changed")), "{fields}: {answer}");
    closed_4005(&mut client).await;
}

/// The close of `client` is 4005 `generation_changed`.
async fn closed_4005(client: &mut Client) {
    let close = client.read_close().await;
    assert_eq!(close.as_ref().map(|(code, reason)| (*code, reason.as_str())), Some((4005, "generation_changed")), "{close:?}");
}

/// A `ping` on `client` gets its `pong`: the socket is open (an absence of 4005 shown by an event).
async fn ping_pong(client: &mut Client) {
    client.send(json!({"t": "ping"})).await;
    let answer = client.next().await;
    assert_eq!(answer["t"], "pong", "{answer}");
}

/// The schema version that the server gives now (a `hello` with no field).
async fn schema_version(port: u16, token: &str) -> String {
    let (_, answer) = hello(port, token, json!({})).await;
    answer["schemaVersion"].as_str().unwrap().to_string()
}

/// The status and the JSON body of a `GET` of `url`, on a blocking thread.
async fn get_json(url: String) -> (u16, Value) {
    ferrobase_log::spawn_blocking(move || {
        let (status, response) = match ureq::get(&url).call() {
            Ok(response) => (response.status(), response),
            Err(ureq::Error::Status(code, response)) => (code, response),
            Err(error) => panic!("{url}: {error}"),
        };
        let body = response.into_string().unwrap();
        (status, serde_json::from_str(&body).unwrap_or(Value::String(body)))
    })
    .await
    .unwrap()
}

/// The update id that the OTA manifest of the line `production <platform> <fingerprint>` names now: the first check of
/// a native client. `bytecode` is the bytecode version of the client's bundle.
async fn manifest_id(serving: &Serving, platform: &str, fingerprint: &str, bytecode: u64) -> String {
    let url = format!("{}/ota/v1/production/hbc-{bytecode}/{platform}/{fingerprint}/manifest.json", serving.server.url);
    let (status, manifest) = get_json(url).await;
    assert_eq!(status, 200, "{manifest}");
    manifest["id"].as_str().unwrap().to_string()
}

/// O1: an install on `serve --native ios` releases a new update of the line. A `hello` with the old update id gets 4005;
/// the new id gets `ready`, and so does an update id that the store never had (the embedded bundle of a store binary).
/// I1 of the review: the release is in the store before the 4005. A native client that the swap closes finds the new
/// update at its first check after the close (the gate `publish-gate` holds the operation after the hold).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_operation_releases_a_new_update() {
    let fixture = Arc::new(Fixture::new());
    let registered = fixture.register_ios();
    let mut serving = fixture.serve_native(&[("FERROBASE_TEST_OP_FAULT", "publish-gate")]);
    let (old, fingerprint) = serving.ios_update();
    assert_eq!(fingerprint, registered, "{}", serving.ready);
    assert_eq!(fixture.ios_line(&fingerprint)["current"], old.as_str());
    let bytecode = fixture.update_native(&old)["bytecodeVersion"].as_u64().unwrap();
    let token = fixture.token().await;
    let version = schema_version(serving.port(), &token).await;
    // The twin of the refusal: before the operation the current update id is not stale.
    let mut native = ready(serving.port(), &token, json!({"platform": "ios", "build": old, "schemaVersion": version})).await;
    assert_eq!(manifest_id(&serving, "ios", &fingerprint, bytecode).await, old);

    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    closed_4005(&mut native).await;
    serving.wait_line(|line| line.contains("operation_publish_gate"));
    let checked = manifest_id(&serving, "ios", &fingerprint, bytecode).await;
    assert_ne!(checked, old, "the first check after the 4005 finds the new update");
    fixture.open_gate();
    let run = install.await.unwrap();
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(0), Some("done")), "{value}\n{}", run.stderr);

    let line = fixture.ios_line(&fingerprint);
    let new = line["current"].as_str().unwrap().to_string();
    assert_eq!(new, checked, "{line}");
    let releases: Vec<&str> = line["releases"].as_array().unwrap().iter().map(|release| release["updateId"].as_str().unwrap()).collect();
    assert_eq!(releases, [old.as_str(), new.as_str()], "{line}");
    assert_eq!(line["releases"][1]["source"], "serve", "{line}");

    refused_4005(serving.port(), &token, json!({"platform": "ios", "build": old})).await;
    ready(serving.port(), &token, json!({"platform": "ios", "build": new})).await;
    ready(serving.port(), &token, json!({"platform": "ios", "build": EMBEDDED_UPDATE})).await;
}

/// O2 (and M1 of the review): a release that fails ends the operation `done_with_errors` with the step `publish`; the
/// new generation serves (a write to `extra/items`), and the update store is the one of before. The open socket of the
/// native client stays open (its client would find no update); a new `hello` of the old bundle (its schema version) is
/// refused with 4005, and the error line says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_failure_ends_done_with_errors() {
    let fixture = Arc::new(Fixture::new());
    fixture.register_ios();
    let mut serving = fixture.serve_native(&[("FERROBASE_TEST_OP_FAULT", "publish")]);
    let (old, _) = serving.ios_update();
    let store_before = fixture.index_bytes();
    let token = fixture.token().await;
    let version = schema_version(serving.port(), &token).await;
    let old_client = json!({"platform": "ios", "build": old, "schemaVersion": version});
    let mut native = ready(serving.port(), &token, old_client.clone()).await;

    let run = fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("done_with_errors")), "{value}\n{}", run.stderr);
    assert_eq!((&value["error"]["step"], &value["error"]["code"]), (&json!("publish"), &json!("release_failed")), "{value}");
    let line = serving.wait_line(|line| line.contains("operation_release_failed") && line.contains("ERROR"));
    assert!(line.contains("refused with 4005"), "{line}");

    ping_pong(&mut native).await;
    refused_4005(serving.port(), &token, old_client).await;
    let mut client = ready(serving.port(), &token, json!({})).await;
    let row = json!({"id": test_id("item"), "title": "after a failed release"});
    let written = client.write("w1", json!([{"op": "insert", "collection": "extra/items", "row": row}])).await;
    assert_eq!(written["ok"], true, "the new generation serves: {written}");
    assert_eq!(fixture.index_bytes(), store_before, "the update store is the one of before");
    ready(serving.port(), &token, json!({"platform": "ios", "build": old})).await;
}

/// M2 of the review: a release of two platforms where the store refuses one. The update of Android is changed in the
/// store while the hold gate holds the operation (after the import, before the release), so its release fails with the
/// code of the store (`ota_store_invalid`); iOS is released. The iOS socket gets 4005; the Android socket stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_partial_release_names_the_error_of_the_store() {
    let fixture = Arc::new(Fixture::new());
    fixture.register_ios();
    let mut serving = fixture.serve_with(&[("FERROBASE_TEST_OP_FAULT", "hold-gate")], &["--native", "ios", "--native", "android"]);
    let (ios_old, ios_fingerprint) = serving.ios_update();
    let android = &serving.ready["updates"]["android"];
    let (android_old, android_fingerprint) =
        (android["updateId"].as_str().unwrap().to_string(), android["fingerprint"].as_str().unwrap().to_string());
    let token = fixture.token().await;
    let version = schema_version(serving.port(), &token).await;
    let mut ios = ready(serving.port(), &token, json!({"platform": "ios", "build": ios_old, "schemaVersion": version})).await;
    let mut android = ready(serving.port(), &token, json!({"platform": "android", "build": android_old, "schemaVersion": version})).await;

    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    serving.wait_line(|line| line.contains("operation_hold_gate"));
    let updates = fixture.data().join("ota/updates");
    let mut imported = Vec::new();
    for entry in std::fs::read_dir(&updates).unwrap() {
        let id = entry.unwrap().file_name().to_string_lossy().into_owned();
        if id != android_old && fixture.update_native(&id)["platform"] == "android" {
            imported.push(id);
        }
    }
    assert_eq!(imported.len(), 1, "one new Android update is imported before the hold: {imported:?}");
    let launch = fixture.update_native(&imported[0])["launch"].as_str().unwrap().to_string();
    let file = updates.join(&imported[0]).join(launch);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes.push(0);
    std::fs::write(&file, bytes).unwrap();
    fixture.open_gate();

    let run = install.await.unwrap();
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("done_with_errors")), "{value}\n{}", run.stderr);
    assert_eq!((&value["error"]["step"], &value["error"]["code"]), (&json!("publish"), &json!("ota_store_invalid")), "{value}");
    assert!(value["error"]["message"].as_str().unwrap().contains("android"), "{value}");
    assert_ne!(fixture.ios_line(&ios_fingerprint)["current"], ios_old.as_str(), "iOS is released");
    assert_eq!(fixture.line("android", &android_fingerprint)["current"], android_old.as_str(), "Android is not released");
    closed_4005(&mut ios).await;
    ping_pong(&mut android).await;
}

/// M3 of the review: a native socket of the old update with no schema version that joins between the swap and the load
/// of the update service (the gate `publish-gate`) is not stale by the loaded index; after the load it is closed with
/// 4005. A socket of an update that the store never had stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_native_socket_that_joins_before_the_reload_is_closed_after_it() {
    let fixture = Arc::new(Fixture::new());
    fixture.register_ios();
    let mut serving = fixture.serve_native(&[("FERROBASE_TEST_OP_FAULT", "publish-gate")]);
    let (old, _) = serving.ios_update();
    let token = fixture.token().await;
    let install = ferrobase_log::spawn({
        let fixture = fixture.clone();
        async move { fixture.op_async(&["install", &fixture.spec("extra-1.0.0")]).await }
    });
    serving.wait_line(|line| line.contains("operation_publish_gate"));
    let mut late = ready(serving.port(), &token, json!({"platform": "ios", "build": old})).await;
    let mut embedded = ready(serving.port(), &token, json!({"platform": "ios", "build": EMBEDDED_UPDATE})).await;
    fixture.open_gate();
    closed_4005(&mut late).await;
    let run = install.await.unwrap();
    assert_eq!((run.code, run.json()["state"].as_str()), (Some(0), Some("done")), "{}\n{}", run.stdout, run.stderr);
    ping_pong(&mut embedded).await;
}

/// I1 of the final review: an operation of server code only (the install of `withkeys`) keeps the schema version and
/// gives the native app no new update: the socket of the current update stays open (its client would find no update
/// after a 4005), and the current release of the line stays. The twin is O1: a change of the schema closes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_code_only_operation_keeps_a_current_native_socket() {
    let fixture = Arc::new(Fixture::new());
    fixture.register_ios();
    let serving = fixture.serve_native(&[]);
    let (old, fingerprint) = serving.ios_update();
    let token = fixture.token().await;
    let version = schema_version(serving.port(), &token).await;
    let current = json!({"platform": "ios", "build": old, "schemaVersion": version});
    let mut native = ready(serving.port(), &token, current.clone()).await;

    let run = fixture.op_async(&["install", &fixture.spec("withkeys")]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(0), Some("done")), "{value}\n{}", run.stderr);
    assert_eq!(schema_version(serving.port(), &token).await, version, "the schema version stays");
    assert_eq!(fixture.ios_line(&fingerprint)["current"], old.as_str(), "the current update stays");
    ping_pong(&mut native).await;
    ready(serving.port(), &token, current).await;
}

/// M6 of the final review: at start, the native release comes after the `base_set` operation. A start whose operation
/// fails (the fault `migrate`) stops with the database as it was and releases no bundle of the new set: the update store
/// holds no bundle of a schema that the database does not have. The twin: the next start with no fault releases it.
#[test]
fn a_failed_start_time_operation_releases_no_native_update() {
    let fixture = Fixture::new();
    let fingerprint = fixture.register_ios();
    let serving = fixture.serve_native(&[]);
    let (old, _) = serving.ios_update();
    drop(serving);
    copy_dir(&fixture.root.path().join("more"), &fixture.app().join("packages/more"));

    let output = common::guarded_output(&mut fixture.serve_command(&[("FERROBASE_TEST_OP_FAULT", "migrate")], &["--native", "ios"]));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the start stops: {stderr}");
    assert!(stderr.contains("the change of the base set at start failed"), "{stderr}");
    assert_eq!(fixture.ios_line(&fingerprint)["current"], old.as_str(), "no release of the new set");

    let serving = fixture.serve_native(&[]);
    let (new, _) = serving.ios_update();
    assert_ne!(new, old, "the start with no fault releases the new set");
    assert_eq!(fixture.ios_line(&fingerprint)["current"], new.as_str());
}

/// I2 of the review: on a `serve` with `--prebuilt-native`, an operation that changes the schema version is refused at
/// its plan with `prebuilt_native_stale` (also its `--dry-run`), and nothing changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prebuilt_platform_refuses_an_operation_that_changes_the_schema() {
    let fixture = Arc::new(Fixture::new());
    let prebuilt = fixture.prebuilt_android();
    let serving = fixture.serve_with(&[], &["--prebuilt-native", text(&prebuilt)]);
    let token = fixture.token().await;
    let version = schema_version(serving.port(), &token).await;
    let spec = fixture.spec("extra-1.0.0");
    for args in [vec!["install", spec.as_str(), "--dry-run"], vec!["install", spec.as_str()]] {
        let run = fixture.op_async(&args).await;
        let value = run.json();
        assert_eq!(
            (run.code, value["status"].as_str(), value["code"].as_str()),
            (Some(1), Some("error"), Some("prebuilt_native_stale")),
            "{args:?}: {value}"
        );
        assert_eq!(value["details"], json!(["android"]), "{value}");
    }
    assert_eq!(schema_version(serving.port(), &token).await, version, "nothing changed");
    assert_eq!(get_json(format!("{}/api/extra/hello", serving.server.url)).await.0, 404);
}

/// I2, the twin: with `--keep-prebuilt-native` the plan names the stale platform in its warnings, and the operation goes
/// on: it ends `done_with_errors` with the step `publish` and the code `prebuilt_native_stale`, one `warn` line says that
/// the clients get 4005 and have no sync, and the new generation serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_prebuilt_native_goes_on_and_ends_done_with_errors() {
    let fixture = Arc::new(Fixture::new());
    let prebuilt = fixture.prebuilt_android();
    let mut serving = fixture.serve_with(&[], &["--prebuilt-native", text(&prebuilt)]);
    let spec = fixture.spec("extra-1.0.0");
    let plan = fixture.op_async(&["install", &spec, "--dry-run", "--keep-prebuilt-native"]).await;
    let warnings = plan.json()["plan"]["warnings"].to_string();
    assert!(warnings.contains("prebuilt_native_stale") && warnings.contains("android"), "{}", plan.stdout);

    let run = fixture.op_async(&["install", &spec, "--keep-prebuilt-native"]).await;
    let value = run.json();
    assert_eq!((run.code, value["state"].as_str()), (Some(1), Some("done_with_errors")), "{value}\n{}", run.stderr);
    assert_eq!((&value["error"]["step"], &value["error"]["code"]), (&json!("publish"), &json!("prebuilt_native_stale")), "{value}");
    let line = serving.wait_line(|line| line.contains("prebuilt_native_stale") && line.contains("WARN"));
    assert!(line.contains("4005") && line.contains("no sync") && line.contains("android"), "{line}");
    let (status, body) = get_json(format!("{}/api/extra/hello", serving.server.url)).await;
    assert_eq!(status, 200, "{body}");
}
