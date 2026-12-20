//! `ferrobase build --data` and the package operations of an org of a shard (plan 9-1, Task 9; ruling 2).
//!
//! `ferrobase build --app <dir> --data <dir> --out <dir>` builds the package set of the data directory (the base set of
//! the app and the operator packages of `_packages`), with the options of the build of `serve`, so that its build id is
//! the one that `serve` gives for the same app and data. An org of a shard opens with that build and never writes a build
//! of its own. A package operation of an org of a shard is refused with `package_ops_supervised`: the supervisor runs it
//! with no server (close, `ferrobase package … --data`, `ferrobase build --data`, open).
//!
//! The tests run the real binary (`build`, `serve`, `package`) on a copy of `tests/fixtures/ops`: the app with
//! `packages/demo` and `packages/applater`, and the operator package `extra` (its route `GET /api/extra/hello`) beside it.
//! The shard runs in this process through its lib API, and its HTTP socket is served on a Unix socket in a private
//! directory. The CLI reaches an open org through the control socket of its data directory.
//!
//! Test rules: no sleep, no poll, no fixed port. A test waits on an answer or on the exit of a process. `HANG_GUARD` is a
//! failure path only. Each refusal has a twin that passes.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::{
    collections::BTreeMap,
    future::Future,
    io::{BufRead as _, BufReader},
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use common::{PUBLIC_URL, Server, copy_dir, exit_output, ferrobase, private_dir, serve_command, start_app};
use ferrobase::shard::{OpenRequest, OrgName, Shard, serve_http};
use ferrobase_sync::test_support::HANG_GUARD;
use http_body_util::{BodyExt as _, Full};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");

/// The route of the operator package `extra`.
const EXTRA_ROUTE: &str = "/api/extra/hello";

/// The answer of [`EXTRA_ROUTE`].
const EXTRA_TEXT: &str = "extra 1.0.0";

/// A copy of the fixture: the app and the operator directories.
struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        let root = private_dir();
        copy_dir(Path::new(FIXTURE), root.path());
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
        std::os::unix::fs::symlink(modules, root.path().join("app/node_modules")).unwrap();
        Fixture { root }
    }

    fn app(&self) -> PathBuf {
        self.root.path().join("app")
    }

    /// The canonical path of the operator directory `name` of the copy, as the spec of an install.
    fn spec(&self, name: &str) -> String {
        self.root.path().join(name).canonicalize().unwrap().to_string_lossy().into_owned()
    }
}

/// The text of a path that a test made.
fn path_text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// `ferrobase build --app <app> --data <data> --out <out> --json`.
fn build_data(app: &Path, data: &Path, out: &Path) -> Run {
    Run::of(&mut ferrobase(&["build", "--app", path_text(app), "--data", path_text(data), "--out", path_text(out), "--json"]))
}

/// [`build_data`] that must pass: its JSON result.
fn built(app: &Path, data: &Path, out: &Path) -> Value {
    let run = build_data(app, data, out);
    assert_eq!(run.code, Some(0), "the build of {}:\n{}\nstderr: {}", data.display(), run.stdout, run.stderr);
    run.json()
}

/// `ferrobase package <args> [--app <app>] --data <data> --json`.
fn package(app: Option<&Path>, data: &Path, args: &[&str]) -> Run {
    let mut command = ferrobase(&["package"]);
    command.args(args);
    if let Some(app) = app {
        command.arg("--app").arg(app);
    }
    command.arg("--data").arg(data).arg("--json");
    Run::of(&mut command)
}

/// The exit code and the output of a command.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn of(command: &mut std::process::Command) -> Run {
        let output = exit_output(command);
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

    /// The JSON of an operation that ended `done`.
    fn done(&self) -> Value {
        let value = self.json();
        assert_eq!((self.code, value["state"].as_str()), (Some(0), Some("done")), "{}\nstderr: {}", self.stdout, self.stderr);
        value
    }

    /// The code of a refusal.
    fn refused(&self) -> String {
        let value = self.json();
        assert_eq!((self.code, value["status"].as_str()), (Some(1), Some("error")), "{}\nstderr: {}", self.stdout, self.stderr);
        value["code"].as_str().unwrap_or_default().to_string()
    }
}

/// The rows of `_packages` of `data` (name, origin, version), in order of name.
fn package_rows(data: &Path) -> Vec<(String, String, String)> {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut statement = conn.prepare("SELECT name, origin, version FROM _packages ORDER BY name").unwrap();
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

/// The state of one entry of a tree: mode, size, time of change (seconds, nanoseconds) and the SHA-256 of a file.
type EntryState = (u32, u64, i64, i64, String);

/// Each file and directory below `dir`, and `dir` itself, with its [`EntryState`]: a write into `dir` changes it.
fn tree_state(dir: &Path) -> BTreeMap<PathBuf, EntryState> {
    fn state(path: &Path) -> EntryState {
        let meta = std::fs::symlink_metadata(path).unwrap();
        let digest = if meta.is_file() {
            data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(std::fs::read(path).unwrap()))
        } else {
            String::new()
        };
        (meta.mode(), meta.size(), meta.mtime(), meta.mtime_nsec(), digest)
    }
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, EntryState>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            out.insert(path.strip_prefix(root).unwrap().to_path_buf(), state(&path));
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = BTreeMap::from([(PathBuf::new(), state(dir))]);
    walk(dir, dir, &mut out);
    out
}

/// `serve` of `app` on `data` and the `buildId` of its ready line.
fn serve_with_build_id(app: &Path, data: &Path) -> (Server, String) {
    let mut child = serve_command(app, data).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line: {line:?}"));
    assert_eq!(ready["event"], "ready", "{ready}");
    let id = ready["buildId"].as_str().unwrap_or_else(|| panic!("no buildId in {ready}")).to_string();
    (Server { child, url: ready["url"].as_str().unwrap().to_string() }, id)
}

/// `future` within the guard.
async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what}: no end within the guard"))
}

/// `work` (a child process of the binary) on a blocking thread, so that the shard of this process goes on serving.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    guarded("a command", ferrobase_log::spawn_blocking(work)).await.unwrap()
}

/// [`built`] on a blocking thread, into a new private directory.
async fn prebuilt(app: &Path, data: &Path) -> tempfile::TempDir {
    let (app, data) = (app.to_path_buf(), data.to_path_buf());
    blocking(move || {
        let out = private_dir();
        built(&app, &data, out.path());
        out
    })
    .await
}

/// [`package`] on a blocking thread.
async fn package_blocking(app: Option<&Path>, data: &Path, args: &[&str]) -> Run {
    let (app, data) = (app.map(Path::to_path_buf), data.to_path_buf());
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    blocking(move || {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        package(app.as_deref(), &data, &args)
    })
    .await
}

/// An org: its name, its data directory and the private directory of its supervisor, which holds the env file.
struct Org {
    name: String,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
}

impl Org {
    fn new(name: &str) -> Org {
        let supervisor = private_dir();
        let env = supervisor.path().join("supervisor.env");
        std::fs::write(&env, "").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
        Org { name: name.to_string(), data: private_dir(), supervisor }
    }

    fn org(&self) -> OrgName {
        OrgName::parse(&self.name).unwrap()
    }

    fn data(&self) -> &Path {
        self.data.path()
    }

    /// The request of its open with the app `app` and the build `prebuilt`.
    fn request(&self, app: &Path, prebuilt: &Path) -> OpenRequest {
        let body = json!({
            "org": self.name,
            "appDir": app,
            "data": self.data(),
            "prebuilt": prebuilt,
            "set": {"http.publicUrl": PUBLIC_URL},
            "envFile": self.supervisor.path().join("supervisor.env"),
        });
        OpenRequest::from_body(serde_json::from_value(body).unwrap()).unwrap()
    }
}

/// A shard in this process and its HTTP socket, served on a Unix socket in a private directory.
struct Scene {
    shard: Arc<Shard>,
    _dir: tempfile::TempDir,
    socket: PathBuf,
}

impl Scene {
    fn start() -> Scene {
        let shard = Arc::new(Shard::new(Default::default(), ferrobase_log::LogRoutes::new(false)));
        let dir = private_dir();
        let socket = dir.path().join("http.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        ferrobase_log::spawn(serve_http(listener, Arc::clone(&shard)));
        Scene { shard, _dir: dir, socket }
    }

    /// Opens `org` with the app `app` and the build `prebuilt`; the open must pass.
    async fn open(&self, org: &Org, app: &Path, prebuilt: &Path) {
        guarded("the open", self.shard.open(org.request(app, prebuilt)))
            .await
            .unwrap_or_else(|error| panic!("the open of {}: {error}", org.name));
    }

    async fn close(&self, org: &Org) {
        guarded("the close", self.shard.close(&org.org(), Duration::from_secs(10))).await.unwrap();
    }

    /// One `GET` of `path` in the org `org` through the HTTP socket: the status and the text of the body.
    async fn get(&self, org: &str, path: &str) -> (u16, String) {
        let stream = guarded("the connect", tokio::net::UnixStream::connect(&self.socket)).await.unwrap();
        let (mut sender, connection) =
            guarded("the handshake", hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))).await.unwrap();
        ferrobase_log::spawn(async move {
            let _ = connection.await;
        });
        let request = hyper::Request::builder()
            .method("GET")
            .uri(path)
            .header("host", "localhost")
            .header("Ferrobase-Org", org)
            .header("X-Forwarded-For", "203.0.113.7")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let response = guarded("the answer", sender.send_request(request)).await.unwrap();
        let status = response.status().as_u16();
        let bytes = guarded("the body", response.into_body().collect()).await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn stop(&self) {
        guarded("the stop", self.shard.stop()).await.unwrap();
    }
}

/// Makes the database of `org`: it opens once with the build of its (empty) data directory, then closes. A package
/// operation needs a database.
async fn opened_once(scene: &Scene, app: &Path, org: &Org) {
    let base = prebuilt(app, org.data()).await;
    scene.open(org, app, base.path()).await;
    scene.close(org).await;
}

/// D1: the build id of `ferrobase build --data` is the one that `serve` gives in its ready line for the same app and
/// data, with an operator package in the data directory (so the set is not the base set of the app alone). `serve`
/// writes its build into `<data>/build`, whose `build.json` has the same id. The twin: the build of an empty data
/// directory (the base set) has another id, so the id names the set of the data directory.
#[test]
fn build_with_data_matches_the_serve_build() {
    let fixture = Fixture::new();
    let data = private_dir();
    drop(start_app(&fixture.app(), data.path()));
    package(Some(&fixture.app()), data.path(), &["install", &fixture.spec("extra-1.0.0")]).done();
    let (server, served) = serve_with_build_id(&fixture.app(), data.path());
    // A data directory that a server holds is refused: its set can change while the build reads it.
    let held = build_data(&fixture.app(), data.path(), private_dir().path());
    assert_eq!((held.code, held.json()["error"]["code"].as_str()), (Some(1), Some("data_dir_locked")), "{}", held.stdout);
    drop(server);
    let written: Value = serde_json::from_slice(&std::fs::read(data.path().join("build/build.json")).unwrap()).unwrap();
    assert_eq!(written["buildId"].as_str(), Some(served.as_str()), "serve wrote its build into <data>/build");

    let out = private_dir();
    let result = built(&fixture.app(), data.path(), out.path());
    assert_eq!(result["buildId"].as_str(), Some(served.as_str()), "the build of --data is the build of serve: {result}");
    let manifest: Value = serde_json::from_slice(&std::fs::read(out.path().join("build.json")).unwrap()).unwrap();
    assert_eq!(manifest["buildId"], result["buildId"]);
    let (_, again) = serve_with_build_id(&fixture.app(), data.path());
    assert_eq!(again, served, "a second serve builds the same set again");

    let (empty, base_out) = (private_dir(), private_dir());
    let base = built(&fixture.app(), empty.path(), base_out.path());
    assert_ne!(base["buildId"].as_str(), Some(served.as_str()), "the base set alone is another build");

    // An option that would make another build than the one of `serve` is a usage error with `--data`.
    let app = fixture.app();
    for option in ["--no-minify", "--no-react-compiler", "--source-maps"] {
        let mut args = vec!["build", "--app", path_text(&app), "--data", path_text(empty.path()), "--out"];
        let (out, maps) = (private_dir(), private_dir());
        args.extend([path_text(out.path()), option]);
        if option == "--source-maps" {
            args.push(path_text(maps.path()));
        }
        assert_eq!(Run::of(&mut ferrobase(&args)).code, Some(2), "{option}");
    }
}

/// D2: an org of a shard opens with the prebuilt build and writes no build of its own: after the open, a request and the
/// close, `<data>/build` does not exist and the prebuilt directory is as it was. (The twin, a `serve` of the app source
/// that writes `<data>/build`, is D1.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_supervised_org_opens_with_the_prebuilt_build() {
    let fixture = Fixture::new();
    let acme = Org::new("acme");
    let build = prebuilt(&fixture.app(), acme.data()).await;
    let before = tree_state(build.path());
    let scene = Scene::start();
    scene.open(&acme, &fixture.app(), build.path()).await;
    let (status, text) = scene.get("acme", "/").await;
    assert_eq!(status, 200, "the org serves its page from the prebuilt build: {text}");
    scene.close(&acme).await;
    assert!(!acme.data().join("build").exists(), "the org wrote no build into its data directory");
    assert_eq!(tree_state(build.path()), before, "the org did not change its prebuilt directory");
    scene.stop().await;
}

/// D3 (ruling 2): two orgs of one shard with other package sets serve their own server code. acme has the operator
/// package `extra` (its route `GET /api/extra/hello`), beta has none: acme answers the route, beta answers 404. Both open
/// in one shard, each with the build of its own data directory. The requests go to the two orgs in turn, two times.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_orgs_with_different_packages_serve_their_own_code() {
    let fixture = Fixture::new();
    let scene = Scene::start();
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    opened_once(&scene, &fixture.app(), &acme).await;
    package_blocking(Some(&fixture.app()), acme.data(), &["install", &fixture.spec("extra-1.0.0")]).await.done();
    let acme_build = prebuilt(&fixture.app(), acme.data()).await;
    let beta_build = prebuilt(&fixture.app(), beta.data()).await;
    scene.open(&acme, &fixture.app(), acme_build.path()).await;
    scene.open(&beta, &fixture.app(), beta_build.path()).await;
    for _ in 0..2 {
        assert_eq!(scene.get("acme", EXTRA_ROUTE).await, (200, EXTRA_TEXT.to_string()), "acme serves the route of its package");
        let (status, text) = scene.get("beta", EXTRA_ROUTE).await;
        assert_eq!(status, 404, "beta has no package extra: {text}");
    }
    scene.stop().await;
}

/// D4 (ruling 2c): each package operation of an org of a shard is refused with `package_ops_supervised` through the
/// control socket of the org (the CLI reaches the open org there), and changes no row; a read (`package list`) still
/// answers. The twin: the same install through the control socket of `serve` runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_package_operation_in_a_shard_is_refused() {
    let fixture = Fixture::new();
    let scene = Scene::start();
    let acme = Org::new("acme");
    opened_once(&scene, &fixture.app(), &acme).await;
    let build = prebuilt(&fixture.app(), acme.data()).await;
    scene.open(&acme, &fixture.app(), build.path()).await;
    let before = package_rows(acme.data());
    let extra = fixture.spec("extra-1.0.0");
    let with_app: [&[&str]; 4] = [&["install", &extra], &["upgrade", "demo"], &["downgrade", "demo@0.0.1"], &["uninstall", "applater"]];
    for args in with_app {
        let run = package_blocking(Some(&fixture.app()), acme.data(), args).await;
        assert_eq!(run.refused(), "package_ops_supervised", "{args:?}: {}", run.stdout);
    }
    for args in [["grant", "demo:fetch"], ["revoke", "demo:fetch"]] {
        let run = package_blocking(None, acme.data(), &args).await;
        assert_eq!(run.refused(), "package_ops_supervised", "{args:?}: {}", run.stdout);
    }
    assert_eq!(package_rows(acme.data()), before, "a refused operation changes no row");
    let list = package_blocking(None, acme.data(), &["list"]).await;
    assert_eq!(list.code, Some(0), "the read passes: {}\n{}", list.stdout, list.stderr);
    assert!(list.json()["packages"].as_array().is_some_and(|packages| !packages.is_empty()), "{}", list.stdout);
    scene.stop().await;

    // The twin: `serve` of the app source runs the same install live, through its control socket.
    let data = private_dir();
    let server = start_app(&fixture.app(), data.path());
    package(Some(&fixture.app()), data.path(), &["install", &extra]).done();
    drop(server);
    assert!(package_rows(data.path()).iter().any(|row| row.0 == "extra"), "serve installed extra");
}

/// D5: the flow of a supervisor for a package change of an org: the org closes, `ferrobase package install … --data`
/// runs with no server, `ferrobase build --data` builds the new set, and the org opens with the new build and serves the
/// new package. Before the install the org answers 404 at its route; after it, the build of the old set no longer opens
/// the org.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_offline_package_add_then_build_then_open() {
    let fixture = Fixture::new();
    let scene = Scene::start();
    let acme = Org::new("acme");
    let old = prebuilt(&fixture.app(), acme.data()).await;
    scene.open(&acme, &fixture.app(), old.path()).await;
    let (status, _) = scene.get("acme", EXTRA_ROUTE).await;
    assert_eq!(status, 404, "no package extra before the install");
    scene.close(&acme).await;

    package_blocking(Some(&fixture.app()), acme.data(), &["install", &fixture.spec("extra-1.0.0")]).await.done();
    assert!(package_rows(acme.data()).iter().any(|row| row.0 == "extra" && row.1 == "operator"), "the row of extra");

    let refused = guarded("the open", scene.shard.open(acme.request(&fixture.app(), old.path()))).await;
    let error = refused.expect_err("the build of the old set does not open the new set").to_string();
    assert!(error.starts_with("open_failed:") && error.contains("build the app again"), "{error}");

    let new = prebuilt(&fixture.app(), acme.data()).await;
    scene.open(&acme, &fixture.app(), new.path()).await;
    assert_eq!(scene.get("acme", EXTRA_ROUTE).await, (200, EXTRA_TEXT.to_string()), "the new build serves extra");
    scene.stop().await;
}
