//! `ferrobase build --data` and the package operations of an org of a shard (plan 9-1, Task 9; ruling 2).
//!
//! `ferrobase build --app <dir> --data <dir> --out <dir>` builds the package set of the data directory (the base set of
//! the app and the operator packages of `_packages`) with the layers of the open of the org (`--set`, `--env-file`,
//! `<data>/.env`, `ferrobase.toml`, `package.json`; never the environment of the process), with the options of the build
//! of `serve`, so that its build id is the one that `serve` gives for the same app, data and values. `build.json` records
//! the inputs of the set; an org of a shard opens only a build of its own inputs (`prebuilt_mismatch`), and never writes a
//! build of its own. A package operation of an org of a shard is refused with `package_ops_supervised`: the supervisor
//! runs it with no server (close, `ferrobase package … --data`, `ferrobase build --data`, open).
//!
//! The tests run the real binary (`build`, `serve`, `package`) on a copy of `tests/fixtures/ops`: the app with
//! `packages/demo` and `packages/applater`, the operator package `extra` (its route `GET /api/extra/hello`) and the
//! operator package `nodown` (no server code) beside it. The shard runs in this process through its lib API, and its HTTP
//! socket is served on a Unix socket in a private directory. The CLI reaches an open org through the control socket of
//! its data directory.
//!
//! Test rules: no sleep, no poll, no fixed port. A test waits on an answer or on the exit of a process. `HANG_GUARD` is a
//! failure path only. Each refusal has a twin that passes.
use crate::common;

use std::{
    collections::BTreeMap,
    future::Future,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use common::{PUBLIC_URL, copy_dir, ferrobase, guarded_output, serve_command, start_app, start_command_ready};
use ferrobase::shard::{OpenRequest, OrgName, Shard, serve_http};
use ferrobase_sync::test_support::HANG_GUARD;
use http_body_util::{BodyExt as _, Full};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ops");

/// The route of the operator package `extra`.
const EXTRA_ROUTE: &str = "/api/extra/hello";

/// The answer of [`EXTRA_ROUTE`].
const EXTRA_TEXT: &str = "extra 1.0.0";

/// A public env value of the tests.
const PUBLIC_NAME: &str = "FERROBASE_PUBLIC_GREETING";

/// A copy of the fixture: the app and the operator directories.
struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        let root = ferrobase_testlog::private_tempdir();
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

/// Writes `text` into the file `path` with mode 0600 (an env file).
fn write_private(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// `ferrobase build --app <app> --data <data> --out <out> <more> --json`.
fn build_data(app: &Path, data: &Path, out: &Path, more: &[&str]) -> Run {
    let mut command = ferrobase(&["build", "--app", path_text(app), "--data", path_text(data), "--out", path_text(out), "--json"]);
    command.args(more);
    Run::of(&mut command)
}

/// [`build_data`] that must pass: its JSON result.
fn built(app: &Path, data: &Path, out: &Path, more: &[&str]) -> Value {
    let run = build_data(app, data, out, more);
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
    /// Runs `command` to its end (within the guard).
    fn of(command: &mut std::process::Command) -> Run {
        let output = guarded_output(command);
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

/// `serve` of `app` on `data` with the environment `env`, and the `buildId` of its ready line.
fn serve_with_build_id(app: &Path, data: &Path, env: &[(&str, &str)]) -> (common::Server, String) {
    let mut command = serve_command(app, data);
    command.envs(env.iter().copied());
    let (server, ready) = start_command_ready(&mut command);
    let id = ready["buildId"].as_str().unwrap_or_else(|| panic!("no buildId in {ready}")).to_string();
    (server, id)
}

/// `future` within the guard.
async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.unwrap_or_else(|_| panic!("{what}: no end within the guard"))
}

/// `work` (a child process of the binary) on a blocking thread, so that the shard of this process goes on serving.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    guarded("a command", ferrobase_log::spawn_blocking(work)).await.unwrap()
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

/// An org: its name, its data directory, the private directory of its supervisor (which holds the env file) and the
/// `set` of the supervisor beside the public URL.
struct Org {
    name: String,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
    set: BTreeMap<String, String>,
}

impl Org {
    fn new(name: &str) -> Org {
        Org::with_set(name, &[])
    }

    fn with_set(name: &str, more: &[(&str, &str)]) -> Org {
        let supervisor = ferrobase_testlog::private_tempdir();
        write_private(&supervisor.path().join("supervisor.env"), "");
        let mut set: BTreeMap<String, String> = more.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect();
        set.insert("http.publicUrl".to_string(), PUBLIC_URL.to_string());
        Org { name: name.to_string(), data: ferrobase_testlog::private_tempdir(), supervisor, set }
    }

    fn org(&self) -> OrgName {
        OrgName::parse(&self.name).unwrap()
    }

    fn data(&self) -> &Path {
        self.data.path()
    }

    fn env_file(&self) -> PathBuf {
        self.supervisor.path().join("supervisor.env")
    }

    /// The flags of `ferrobase build --data` that give the layers of its open: each `--set` and the env file.
    fn build_flags(&self) -> Vec<String> {
        let mut flags: Vec<String> = self.set.iter().flat_map(|(key, value)| ["--set".to_string(), format!("{key}={value}")]).collect();
        flags.extend(["--env-file".to_string(), self.env_file().to_string_lossy().into_owned()]);
        flags
    }

    /// The request of its open with the app `app` and the build `prebuilt`.
    fn request(&self, app: &Path, prebuilt: &Path) -> OpenRequest {
        let body = json!({
            "org": self.name,
            "appDir": app,
            "data": self.data(),
            "prebuilt": prebuilt,
            "set": self.set,
            "envFile": self.env_file(),
        });
        OpenRequest::from_body(serde_json::from_value(body).unwrap()).unwrap()
    }
}

/// The build of the set of `org` (with the layers of its open), on a blocking thread, into a new private directory.
async fn prebuilt(app: &Path, org: &Org) -> tempfile::TempDir {
    let (app, data, flags) = (app.to_path_buf(), org.data().to_path_buf(), org.build_flags());
    blocking(move || {
        let out = ferrobase_testlog::private_tempdir();
        let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
        built(&app, &data, out.path(), &flags);
        out
    })
    .await
}

/// A shard in this process and its HTTP socket, served on a Unix socket in a private directory.
struct Scene {
    shard: Arc<Shard>,
    _dir: tempfile::TempDir,
    socket: PathBuf,
}

impl Scene {
    fn start() -> Scene {
        let shard = Arc::new(Shard::new(Default::default(), ferrobase_log::LogRoutes::new(false), common::in_process::convert_worker()));
        let dir = ferrobase_testlog::private_tempdir();
        let socket = dir.path().join("http.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        // The shard runs as the uid of the test, as the shard of `ferrobase shard` with no supervisor.
        ferrobase_log::spawn(serve_http(listener, Arc::clone(&shard), nix::unistd::geteuid().as_raw(), None));
        Scene { shard, _dir: dir, socket }
    }

    /// Opens `org` with the app `app` and the build `prebuilt`; the open must pass.
    async fn open(&self, org: &Org, app: &Path, prebuilt: &Path) {
        guarded("the open", self.shard.open(org.request(app, prebuilt)))
            .await
            .unwrap_or_else(|error| panic!("the open of {}: {error}", org.name));
    }

    /// The refusal of the open of `org` with `prebuilt`: its code and its text.
    async fn refused(&self, org: &Org, app: &Path, prebuilt: &Path) -> (String, String) {
        let result = guarded("the open", self.shard.open(org.request(app, prebuilt))).await;
        assert!(result.is_err(), "the open of {} with {} must be refused", org.name, prebuilt.display());
        let error = result.err().unwrap();
        (error.code.as_str().to_string(), error.to_string())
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
    let base = prebuilt(app, org).await;
    scene.open(org, app, base.path()).await;
    scene.close(org).await;
}

/// D1: the build id of `ferrobase build --data` is the one that `serve` gives in its ready line for the same app, data and
/// values: an operator package in the data directory and a public env value in `<data>/.env`. `serve` writes its build
/// into `<data>/build`, whose `build.json` has the same id. A public value in the environment of the build command does
/// not reach the build (the id stays the one of `serve`, which has no such value); the same value in `<data>/.env` does
/// (another id). The base set alone is another build too.
#[test]
fn build_with_data_matches_the_serve_build() {
    let fixture = Fixture::new();
    let data = ferrobase_testlog::private_tempdir();
    write_private(&data.path().join(".env"), &format!("{PUBLIC_NAME}=hello\n"));
    drop(start_app(&fixture.app(), data.path()));
    package(Some(&fixture.app()), data.path(), &["install", &fixture.spec("extra-1.0.0")]).done();
    let (server, served) = serve_with_build_id(&fixture.app(), data.path(), &[]);
    // A data directory that a server holds is refused: its set can change while the build reads it.
    let held = build_data(&fixture.app(), data.path(), ferrobase_testlog::private_tempdir().path(), &[]);
    assert_eq!((held.code, held.json()["error"]["code"].as_str()), (Some(1), Some("data_dir_locked")), "{}", held.stdout);
    drop(server);
    let written: Value = serde_json::from_slice(&std::fs::read(data.path().join("build/build.json")).unwrap()).unwrap();
    assert_eq!(written["buildId"].as_str(), Some(served.as_str()), "serve wrote its build into <data>/build");

    let out = ferrobase_testlog::private_tempdir();
    let mut command = ferrobase(&["build", "--app", path_text(&fixture.app()), "--data", path_text(data.path())]);
    command.args(["--out", path_text(out.path()), "--json"]).env(PUBLIC_NAME, "from the process").env("FERROBASE_PUBLIC_OTHER", "x");
    let run = Run::of(&mut command);
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    let result = run.json();
    assert_eq!(result["buildId"].as_str(), Some(served.as_str()), "the build of --data is the build of serve: {result}");
    let manifest: Value = serde_json::from_slice(&std::fs::read(out.path().join("build.json")).unwrap()).unwrap();
    assert_eq!(manifest["buildId"], result["buildId"]);
    assert!(manifest["inputs"]["packages"].as_array().is_some_and(|list| list.iter().any(|entry| entry["name"] == "extra")), "{manifest}");

    // The twin of the env: another value in <data>/.env is another build, for serve and for build --data alike.
    write_private(&data.path().join(".env"), &format!("{PUBLIC_NAME}=another\n"));
    let other = built(&fixture.app(), data.path(), ferrobase_testlog::private_tempdir().path(), &[]);
    assert_ne!(other["buildId"].as_str(), Some(served.as_str()), "the value of <data>/.env is in the build");
    let (_, served_other) = serve_with_build_id(&fixture.app(), data.path(), &[]);
    assert_eq!(other["buildId"].as_str(), Some(served_other.as_str()), "serve reads the same value");

    let (empty, base_out) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let base = built(&fixture.app(), empty.path(), base_out.path(), &[]);
    assert_ne!(base["buildId"].as_str(), Some(served.as_str()), "the base set alone is another build");

    // An option that would make another build than the one of `serve` is a usage error with `--data`; a layer of the
    // org with no `--data` is one too.
    let app = fixture.app();
    for option in ["--no-minify", "--no-react-compiler", "--source-maps"] {
        let mut args = vec!["build", "--app", path_text(&app), "--data", path_text(empty.path()), "--out"];
        let (out, maps) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
        args.extend([path_text(out.path()), option]);
        if option == "--source-maps" {
            args.push(path_text(maps.path()));
        }
        assert_eq!(Run::of(&mut ferrobase(&args)).code, Some(2), "{option}");
    }
    for more in [&["--set", "auth.managerRoles=admin"][..], &["--env-file", "/x"], &["--allow-acl"]] {
        let out = ferrobase_testlog::private_tempdir();
        let mut args = vec!["build", "--app", path_text(&app), "--out", path_text(out.path())];
        args.extend(more);
        assert_eq!(Run::of(&mut ferrobase(&args)).code, Some(2), "{more:?} with no --data");
    }
}

/// The check load of `build --data` has the `serverCode.loadedMemoryMaxMb` of the org (G148), as its open has. The twin
/// is the build with the default, which passes.
#[test]
fn build_with_data_checks_the_load_with_the_loaded_memory_max_of_the_org() {
    let fixture = Fixture::new();
    let data = ferrobase_testlog::private_tempdir();
    built(&fixture.app(), data.path(), ferrobase_testlog::private_tempdir().path(), &[]);
    let out = ferrobase_testlog::private_tempdir();
    let run = build_data(&fixture.app(), data.path(), out.path(), &["--set", "serverCode.loadedMemoryMaxMb=1"]);
    assert_eq!(run.code, Some(1), "{}\nstderr: {}", run.stdout, run.stderr);
    assert!(run.stdout.contains("serverCode.loadedMemoryMaxMb"), "{}", run.stdout);
}

/// `build --loaded-memory-max-mb` is the limit of its check load, with `--data` (above the value of the org) and
/// without it (G148). The twins are the builds with no flag, which the default refuses.
#[test]
fn build_checks_the_load_with_its_loaded_memory_max_flag() {
    let fixture = Fixture::new();
    common::keep_80_mib_at_load(&fixture.app().join("packages/demo/server/index.ts"));
    let data = ferrobase_testlog::private_tempdir();
    let app = fixture.app();
    let raised = ["--loaded-memory-max-mb", "128"];

    let out = ferrobase_testlog::private_tempdir();
    let args = ["build", "--app", path_text(&app), "--out", path_text(out.path()), "--json"];
    let refused = Run::of(&mut ferrobase(&args));
    assert_eq!(refused.code, Some(1), "{}\nstderr: {}", refused.stdout, refused.stderr);
    assert!(refused.stdout.contains("serverCode.loadedMemoryMaxMb"), "{}", refused.stdout);
    let passed = Run::of(ferrobase(&args).args(raised));
    assert_eq!(passed.code, Some(0), "{}\nstderr: {}", passed.stdout, passed.stderr);

    let out = ferrobase_testlog::private_tempdir();
    let refused = build_data(&app, data.path(), out.path(), &[]);
    assert_eq!(refused.code, Some(1), "{}\nstderr: {}", refused.stdout, refused.stderr);
    built(&app, data.path(), out.path(), &raised);
}

/// D2 (ruling 2b): two orgs with the same set open with one prebuilt build and write no build of their own: after the
/// opens, a request to each and the closes, neither data directory has `build` and the prebuilt directory is as it was.
/// (The twin, a `serve` of the app source that writes `<data>/build`, is D1.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_supervised_org_opens_with_the_prebuilt_build() {
    let fixture = Fixture::new();
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let build = prebuilt(&fixture.app(), &acme).await;
    let before = tree_state(build.path());
    let scene = Scene::start();
    scene.open(&acme, &fixture.app(), build.path()).await;
    scene.open(&beta, &fixture.app(), build.path()).await;
    for org in ["acme", "beta"] {
        let (status, text) = scene.get(org, "/").await;
        assert_eq!(status, 200, "{org} serves its page from the shared build: {text}");
    }
    scene.close(&acme).await;
    scene.close(&beta).await;
    for org in [&acme, &beta] {
        assert!(!org.data().join("build").exists(), "{} wrote no build into its data directory", org.name);
    }
    assert_eq!(tree_state(build.path()), before, "the orgs did not change the prebuilt directory");
    scene.stop().await;
}

/// D3 (ruling 2): two orgs of one shard with other package sets serve their own server code. acme has the operator
/// package `extra` (its route `GET /api/extra/hello`), beta has none: acme answers the route, beta answers 404. Both open
/// in one shard, each with the build of its own data directory. The requests go to the two orgs in turn, two times. beta
/// does not open with the build of acme (`prebuilt_mismatch`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_orgs_with_different_packages_serve_their_own_code() {
    let fixture = Fixture::new();
    let scene = Scene::start();
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    opened_once(&scene, &fixture.app(), &acme).await;
    package_blocking(Some(&fixture.app()), acme.data(), &["install", &fixture.spec("extra-1.0.0")]).await.done();
    let acme_build = prebuilt(&fixture.app(), &acme).await;
    let beta_build = prebuilt(&fixture.app(), &beta).await;
    let (code, text) = scene.refused(&beta, &fixture.app(), acme_build.path()).await;
    assert_eq!(code, "prebuilt_mismatch", "beta does not run the code of acme: {text}");
    assert!(text.contains("package extra is not in the set of the org"), "{text}");
    scene.open(&acme, &fixture.app(), acme_build.path()).await;
    scene.open(&beta, &fixture.app(), beta_build.path()).await;
    for _ in 0..2 {
        assert_eq!(scene.get("acme", EXTRA_ROUTE).await, (200, EXTRA_TEXT.to_string()), "acme serves the route of its package");
        let (status, text) = scene.get("beta", EXTRA_ROUTE).await;
        assert_eq!(status, 404, "beta has no package extra: {text}");
    }
    scene.stop().await;
}

/// P2 (the Task 9 ruling I1): the open compares the whole set and the layers with the inputs of the build. An operator
/// package with no server code (`nodown`) installed after the build, a changed file of its local directory with no new
/// version, other manager roles, and a build of `ferrobase build` with no data directory (no inputs) are each refused
/// with `prebuilt_mismatch`. The twins: the build of the set as it is now, and the build with the same roles, open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_build_of_other_inputs_is_refused() {
    let fixture = Fixture::new();
    let scene = Scene::start();
    let acme = Org::new("acme");
    opened_once(&scene, &fixture.app(), &acme).await;
    let old = prebuilt(&fixture.app(), &acme).await;
    package_blocking(Some(&fixture.app()), acme.data(), &["install", &fixture.spec("nodown")]).await.done();
    let (code, text) = scene.refused(&acme, &fixture.app(), old.path()).await;
    assert_eq!(code, "prebuilt_mismatch", "{text}");
    assert!(text.contains("package nodown is not in the build"), "{text}");
    let new = prebuilt(&fixture.app(), &acme).await;
    scene.open(&acme, &fixture.app(), new.path()).await;
    scene.close(&acme).await;

    // A file of the local directory of nodown changes, and its version does not.
    let schema = Path::new(&fixture.spec("nodown")).join("schema.ts");
    let text = std::fs::read_to_string(&schema).unwrap();
    std::fs::write(&schema, text + "// a change with no new version\n").unwrap();
    let (code, text) = scene.refused(&acme, &fixture.app(), new.path()).await;
    assert_eq!(code, "prebuilt_mismatch", "{text}");
    assert!(text.contains("package nodown differs"), "{text}");
    let again = prebuilt(&fixture.app(), &acme).await;
    scene.open(&acme, &fixture.app(), again.path()).await;
    scene.close(&acme).await;

    // Other manager roles: the build has them, the open of the org has none.
    let roles: &[(&str, &str)] = &[("auth.roles", "admin,member"), ("auth.managerRoles", "admin")];
    let beta = Org::with_set("beta", roles);
    let with_roles = prebuilt(&fixture.app(), &beta).await;
    let plain = Org::new("gamma");
    let (code, text) = scene.refused(&plain, &fixture.app(), with_roles.path()).await;
    assert_eq!(code, "prebuilt_mismatch", "{text}");
    assert!(text.contains("managerRoles"), "{text}");
    scene.open(&beta, &fixture.app(), with_roles.path()).await;

    // A build of `ferrobase build` (no data directory) has no inputs.
    let (app, out) = (fixture.app(), ferrobase_testlog::private_tempdir());
    let out_path = out.path().to_path_buf();
    let run =
        blocking(move || Run::of(&mut ferrobase(&["build", "--app", path_text(&app), "--out", path_text(&out_path), "--json"]))).await;
    assert_eq!(run.code, Some(0), "{}\n{}", run.stdout, run.stderr);
    let (code, text) = scene.refused(&plain, &fixture.app(), out.path()).await;
    assert_eq!(code, "prebuilt_mismatch", "{text}");
    assert!(text.contains("has no inputs"), "{text}");
    scene.stop().await;
}

/// P2 (the Task 9 rulings I1 and I3): the public env values of the bundle are inputs too. The build of acme has
/// `FERROBASE_PUBLIC_GREETING=hello` from `<data>/.env`; after the build the file gives another value, and the open is
/// refused with `prebuilt_mismatch` (`publicEnv`). The twin: the file gives the same value again, and the same build
/// opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_public_value_after_the_build_is_refused() {
    let fixture = Fixture::new();
    let scene = Scene::start();
    let acme = Org::new("acme");
    let env = acme.data().join(".env");
    write_private(&env, &format!("{PUBLIC_NAME}=hello\n"));
    let build = prebuilt(&fixture.app(), &acme).await;
    write_private(&env, &format!("{PUBLIC_NAME}=another\n"));
    let (code, text) = scene.refused(&acme, &fixture.app(), build.path()).await;
    assert_eq!(code, "prebuilt_mismatch", "{text}");
    assert!(text.contains("publicEnv"), "{text}");
    write_private(&env, &format!("{PUBLIC_NAME}=hello\n"));
    scene.open(&acme, &fixture.app(), build.path()).await;
    scene.stop().await;
}

/// D4 (ruling 2c): each package operation of an org of a shard is refused with `package_ops_supervised` through the
/// control socket of the org (the CLI reaches the open org there), and changes no row; the reads (`package list`, and
/// `package ops`, which reaches the operations of the org) still answer, and an op that the server does not have is
/// `unknown_op`. The twin: the same install through the control socket of `serve` runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_package_operation_in_a_shard_is_refused() {
    let fixture = Fixture::new();
    let scene = Scene::start();
    let acme = Org::new("acme");
    opened_once(&scene, &fixture.app(), &acme).await;
    let nodown = package_blocking(Some(&fixture.app()), acme.data(), &["install", &fixture.spec("nodown")]).await.done();
    let id = nodown["operation"].as_str().unwrap().to_string();
    let build = prebuilt(&fixture.app(), &acme).await;
    scene.open(&acme, &fixture.app(), build.path()).await;
    let before = package_rows(acme.data());
    let extra = fixture.spec("extra-1.0.0");
    let with_app: [&[&str]; 4] = [&["install", &extra], &["upgrade", "demo"], &["downgrade", "demo@0.0.1"], &["uninstall", "nodown"]];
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
    let ops = package_blocking(None, acme.data(), &["ops", &id]).await;
    assert_eq!(ops.code, Some(0), "package ops answers in a shard: {}\n{}", ops.stdout, ops.stderr);
    assert_eq!((ops.json()["id"].as_str(), ops.json()["state"].as_str()), (Some(id.as_str()), Some("done")), "{}", ops.stdout);
    let data = acme.data().to_path_buf();
    let bogus = blocking(move || {
        let Ok(ferrobase_auth::control::Reach::Socket(stream)) = ferrobase_auth::control::reach(&data) else {
            panic!("the open org answers on its control socket");
        };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(ferrobase_auth::control::call(stream, &json!({"v": 1, "op": "package.bogus", "args": {}}))).unwrap()
    })
    .await;
    assert_eq!(bogus["error"]["code"], "unknown_op", "{bogus}");
    scene.stop().await;

    // The twin: `serve` of the app source runs the same install live, through its control socket.
    let data = ferrobase_testlog::private_tempdir();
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
    let old = prebuilt(&fixture.app(), &acme).await;
    scene.open(&acme, &fixture.app(), old.path()).await;
    let (status, _) = scene.get("acme", EXTRA_ROUTE).await;
    assert_eq!(status, 404, "no package extra before the install");
    scene.close(&acme).await;

    package_blocking(Some(&fixture.app()), acme.data(), &["install", &fixture.spec("extra-1.0.0")]).await.done();
    assert!(package_rows(acme.data()).iter().any(|row| row.0 == "extra" && row.1 == "operator"), "the row of extra");

    let (code, text) = scene.refused(&acme, &fixture.app(), old.path()).await;
    assert_eq!(code, "prebuilt_mismatch", "the build of the old set does not open the new set: {text}");

    let new = prebuilt(&fixture.app(), &acme).await;
    scene.open(&acme, &fixture.app(), new.path()).await;
    assert_eq!(scene.get("acme", EXTRA_ROUTE).await, (200, EXTRA_TEXT.to_string()), "the new build serves extra");
    scene.stop().await;
}
