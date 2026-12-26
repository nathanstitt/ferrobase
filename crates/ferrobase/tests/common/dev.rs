//! The harness of the tests of the dev session: a copy of a fixture app, a temporary data directory, a `ChannelSource`
//! that the test drives, the session's router on a port of its own, and the loop in a task. Each wait is on an event
//! of the session, a frame of a dev socket, or an HTTP answer; `HANG_GUARD` is a failure, not a wait.
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{body::Body, http::Request, response::Response};
use ferrobase::Settings;
use ferrobase::dev::change::{ChangeKind, ChannelSource, FileChange, Waiting};
use ferrobase::dev::clients::Clients;
use ferrobase::dev::events::Event;
use ferrobase::dev::native_sockets::StockSockets;
use ferrobase::dev::session::{BackendHooks, BackendThreads, DevSession, KeptCounts, SessionOptions, TurnRecord};
use ferrobase::dev::watcher::WatchControl;
use ferrobase::test_hooks::NativeHooks;
use ferrobase_build::Platform;
use ferrobase_sync::test_support::HANG_GUARD;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{net::TcpStream, sync::broadcast, sync::mpsc::UnboundedSender, sync::oneshot, task::JoinHandle};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tower::ServiceExt;

/// The repository root.
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// One call that a session made to its [`WatchControl`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchCall {
    /// `add_root(dir)`.
    Add(PathBuf),
    /// `remove_root(dir)`.
    Remove(PathBuf),
}

/// The recording twin of the file watcher's control (ruling 56): a session on a `ChannelSource` has no watcher, so a test
/// reads the roots that the session asked for. A call to a directory in `failing` answers with an error and is recorded
/// too.
#[derive(Default)]
pub struct RecordingWatch {
    calls: std::sync::Mutex<Vec<WatchCall>>,
    failing: std::sync::Mutex<Vec<PathBuf>>,
}

impl RecordingWatch {
    /// The calls since the start of the session or since the last [`RecordingWatch::take`], oldest first.
    pub fn calls(&self) -> Vec<WatchCall> {
        self.calls.lock().unwrap().clone()
    }

    /// The calls so far; the list is empty after it.
    pub fn take(&self) -> Vec<WatchCall> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    /// Makes each later `add_root(dir)` fail (`fail` true) or work again.
    pub fn fail_add(&self, dir: &Path, fail: bool) {
        let mut failing = self.failing.lock().unwrap();
        failing.retain(|known| known != dir);
        if fail {
            failing.push(dir.to_path_buf());
        }
    }
}

impl WatchControl for RecordingWatch {
    fn add_root(&self, dir: &Path) -> anyhow::Result<()> {
        self.calls.lock().unwrap().push(WatchCall::Add(dir.to_path_buf()));
        if self.failing.lock().unwrap().iter().any(|known| known == dir) {
            anyhow::bail!("the file watcher cannot watch {}", dir.display());
        }
        Ok(())
    }

    fn remove_root(&self, dir: &Path) -> anyhow::Result<()> {
        self.calls.lock().unwrap().push(WatchCall::Remove(dir.to_path_buf()));
        Ok(())
    }
}

/// A dev session that runs on a copy of a fixture.
pub struct Harness {
    /// The roots that the session asked its file watcher to add or to drop (the recording twin of the control).
    pub watch: Arc<RecordingWatch>,
    /// The app directory, canonical.
    pub app: PathBuf,
    /// The data directory.
    pub data: PathBuf,
    /// The port of the listener.
    pub port: u16,
    /// The `ready` event of the start.
    pub ready: Event,
    /// The sockets of the session (its test hooks).
    pub clients: Arc<Clients>,
    /// The turns of the loop, in order (a test hook of the session).
    pub turns: Arc<std::sync::Mutex<Vec<TurnRecord>>>,
    /// The test hooks of the backend procedure.
    pub hooks: BackendHooks,
    /// The counts of what the session keeps for its pages.
    pub kept: KeptCounts,
    /// The kept sockets of the listeners of the Rust packages (a test hook of the session).
    pub listeners: Arc<std::sync::Mutex<ferrobase::listener_settings::KeptListeners>>,
    /// The thumbnail work of the file routes of the session.
    pub thumbs: Arc<ferrobase::thumbs_http::ThumbWork>,
    /// `event` skips the `backend` events (the tests of the web steps; a config file is a Server path too).
    pub web_only: bool,
    /// The router of the session, for a request with no listener ([`Harness::request`]).
    pub router: axum::Router,
    /// The router of `/api/` alone, with no guard of a listener before it (the rule of a native sign-in).
    pub api: axum::Router,
    /// The router of a TLS listener with the loopback lists and the peers `10.9.9.8` and `10.9.9.9`, for a request with
    /// no listener (the marker of the transport reaches the auth router). `plain_peers` is the same with no marker.
    pub tls_router: axum::Router,
    pub plain_peers: axum::Router,
    /// `plain_peers` with the loopback address in the list of peers too, so one router sees a remote peer and a
    /// loopback peer (the twin of a refusal for a remote peer).
    pub plain_peers_loopback: axum::Router,
    /// The test hooks of the native engines (5e).
    pub native_hooks: NativeHooks,
    /// The `/message` and `/hot` sockets of the session (5e).
    pub stock: Arc<StockSockets>,
    dirs: Vec<tempfile::TempDir>,
    sender: Option<UnboundedSender<Waiting>>,
    events: broadcast::Receiver<Event>,
    run: Option<JoinHandle<anyhow::Result<()>>>,
    /// The stop of the loop, as the first signal of `ferrobase dev` gives it (`DevSession::run_until`).
    signal: Option<oneshot::Sender<()>>,
    /// Ends when the loop asks the caller to close its listener (after the stop).
    listener_closed: Option<oneshot::Receiver<()>>,
    server: JoinHandle<()>,
    /// The port of the second ("LAN") listener of a test that set `options.lan`.
    pub lan_port: Option<u16>,
    lan_server: Option<JoinHandle<()>>,
    /// The port of the HTTPS listener of a test that started with [`Harness::start_on_tls`].
    pub tls_port: Option<u16>,
    tls_server: Option<JoinHandle<()>>,
    /// The port of the HTTPS twin of the "LAN" listener (with `options.lan` and TLS).
    pub lan_tls_port: Option<u16>,
    lan_tls_server: Option<JoinHandle<()>>,
    sockets: std::sync::atomic::AtomicU64,
}

/// Copies `from` into `to` (no `node_modules`).
fn copy_tree(from: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(from).into_iter().filter_map(Result::ok) {
        let relative = entry.path().strip_prefix(from).unwrap();
        if relative.components().any(|c| c.as_os_str() == "node_modules") {
            continue;
        }
        let target = to.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// `node_modules` of `app`: a link to each entry of the example's, and `tailwindcss` (from the uniwind fixture of the
/// build crate) for a stylesheet with Tailwind.
fn link_modules(app: &Path) {
    let modules = app.join("node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    for entry in std::fs::read_dir(repo().join("example/node_modules")).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
    }
    let tailwind = repo().join("crates/ferrobase-build/tests/fixture-uniwind/node_modules/tailwindcss");
    std::os::unix::fs::symlink(tailwind, modules.join("tailwindcss")).unwrap();
}

/// A copy of `fixture` with the files `added` written into it, and its `node_modules`: the directory, the app and the
/// path of a data directory (not made).
pub fn copy_app(fixture: &Path, added: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    copy_tree(fixture, &app);
    for (path, text) in added {
        let path = app.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    link_modules(&app);
    let data = dir.path().join("data");
    (dir, app, data)
}

/// A copy of `e2e-native/fixture` (no `node_modules`, no native projects) with the files `added` written into it, and a
/// `node_modules` with a link to each package of the fixture's own, with `uniwind` copied (uniwind's build code reads
/// `uniwind/uniwind.css`, and the read rule grants only a file inside the app): the directory, the app and the path of
/// a data directory (not made).
pub fn copy_native_app(added: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    copy_native_app_into(ferrobase_testlog::private_tempdir(), added)
}

/// As [`copy_native_app`], into the empty directory `dir`.
fn copy_native_app_into(dir: tempfile::TempDir, added: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let fixture = repo().join("e2e-native/fixture");
    assert!(fixture.join("node_modules").is_dir(), "the native fixture has no node_modules; run `pnpm install --frozen-lockfile` in it");
    let app = dir.path().join("app");
    for entry in walkdir::WalkDir::new(&fixture).into_iter().filter_entry(|entry| {
        let relative = entry.path().strip_prefix(&fixture).unwrap();
        !matches!(
            relative.components().next().map(|c| c.as_os_str().to_string_lossy()).as_deref(),
            Some("node_modules" | "ios" | "android")
        )
    }) {
        let entry = entry.unwrap();
        let target = app.join(entry.path().strip_prefix(&fixture).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    let modules = app.join("node_modules");
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(fixture.join("node_modules")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != "uniwind" {
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
        }
    }
    let uniwind = fixture.join("node_modules/uniwind");
    for entry in walkdir::WalkDir::new(&uniwind).into_iter().filter_entry(|entry| entry.path() != uniwind.join("node_modules")) {
        let entry = entry.unwrap();
        let target = modules.join("uniwind").join(entry.path().strip_prefix(&uniwind).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    std::os::unix::fs::symlink(uniwind.join("node_modules"), modules.join("uniwind/node_modules")).unwrap();
    for (path, text) in added {
        let path = app.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let data = dir.path().join("data");
    (dir, app, data)
}

/// The whole body of `response` as text.
pub async fn body(response: Response) -> String {
    let bytes = tokio::time::timeout(HANG_GUARD, axum::body::to_bytes(response.into_body(), usize::MAX))
        .await
        .expect("no body within the hang guard")
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The value of the head line of a bundle text (`var __FERROBASE_DEV__={…};`, its first line).
pub fn head_of(text: &str) -> Value {
    let line = text.lines().next().unwrap();
    let json = line.strip_prefix("var __FERROBASE_DEV__=").and_then(|rest| rest.strip_suffix(';')).unwrap_or_else(|| panic!("{line}"));
    serde_json::from_str(json).unwrap()
}

/// The answer of `router` (on the port `port`) to `request`, with no listener: the request gets the loopback peer and,
/// when it has none, the `Host` of the listener.
async fn route(router: &axum::Router, port: u16, mut request: Request<Body>) -> Response {
    request.extensions_mut().insert(axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 50_000))));
    if !request.headers().contains_key("host") {
        request.headers_mut().insert("host", format!("localhost:{port}").parse().unwrap());
    }
    tokio::time::timeout(HANG_GUARD, router.clone().oneshot(request)).await.expect("no answer within the hang guard").unwrap()
}

/// A GET of `path` with the header `accept` when given.
fn get_request(path: &str, accept: Option<&str>) -> Request<Body> {
    let mut request = Request::get(path);
    if let Some(accept) = accept {
        request = request.header("accept", accept);
    }
    request.body(Body::empty()).unwrap()
}

/// The head line of a plain bundle answer of `platform` (as JSON) and the whole body.
async fn plain_bundle(router: &axum::Router, port: u16, platform: &str) -> (Value, String) {
    let response = route(router, port, get_request(&format!("/index.bundle?platform={platform}&dev=true&minify=false"), None)).await;
    let status = response.status().as_u16();
    let text = body(response).await;
    assert_eq!(status, 200, "{text}");
    (head_of(&text), text)
}

/// A session with the iOS engine on a copy of the native fixture, shared by the tests of one test binary that read it
/// and change nothing: no file, no event stream, no hook and no socket of it (ruling 1 of Task 16: each native first
/// build of the debug test binary costs about 7 s of one core). The session runs on a runtime of its own thread, for
/// the whole process; each test sends its requests to the router from its own runtime.
pub struct SharedNative {
    /// The router of the session.
    pub router: axum::Router,
    /// The port of its listener.
    pub port: u16,
    /// The app directory, canonical.
    pub app: PathBuf,
}

impl SharedNative {
    /// The answer of the router to `request` (as [`Harness::request`]).
    pub async fn request(&self, request: Request<Body>) -> Response {
        route(&self.router, self.port, request).await
    }

    /// A GET of `path` with the header `accept` when given (as [`Harness::get_with`]).
    pub async fn get_with(&self, path: &str, accept: Option<&str>) -> Response {
        route(&self.router, self.port, get_request(path, accept)).await
    }

    /// The head line of a plain bundle answer of `platform` and the whole body (as [`Harness::bundle`]).
    pub async fn bundle(&self, platform: &str) -> (Value, String) {
        plain_bundle(&self.router, self.port, platform).await
    }
}

/// Removes each directory of `parent` whose name is the id of a process that is not alive (a copy of an earlier test
/// process; Review 16, item 6). A directory of a live process, and an entry whose name is no process id, stay.
pub fn remove_stale_copies(parent: &Path) {
    for entry in std::fs::read_dir(parent).unwrap().filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.parse::<u32>().is_err() {
            continue;
        }
        // `kill -0` fails also for a live process of another user ("Operation not permitted"): only "No such process"
        // is an ended process.
        let check = std::process::Command::new("kill").args(["-0", &name]).output().unwrap();
        let ended = !check.status.success() && String::from_utf8_lossy(&check.stderr).contains("No such process");
        if ended && let Err(error) = std::fs::remove_dir_all(entry.path()) {
            eprintln!("the stale copy {} was not removed: {error}", entry.path().display());
        }
    }
}

/// The user id of this process: the owner of a directory that it has just made (no unsafe call).
pub fn own_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    let probe = ferrobase_testlog::private_tempdir();
    std::fs::metadata(probe.path()).unwrap_or_else(|e| panic!("{}: {e}", probe.path().display())).uid()
}

/// `path` as a directory that only the user `uid` can open. A missing one is made with mode 0700. `DirBuilder::mode`
/// does nothing to a directory that exists, so an existing one must be a directory (not a link) of `uid`, else the
/// test stops; a wider mode of it is set back to 0700.
pub fn private_dir_of(path: &Path, uid: u32) {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => panic!("{}: {error}", path.display()),
    }
    let found = std::fs::symlink_metadata(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(found.is_dir(), "{} is not a directory; remove it", path.display());
    assert_eq!(found.uid(), uid, "{} belongs to another user: another user could read the copy; remove it", path.display());
    if found.mode() & 0o077 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
}

/// The shared iOS session of this test binary ([`SharedNative`]), started by the first test that asks for it. Its copy
/// of the fixture is in `<temp>/ferrobase-shared-native-<uid>/<process id>`, mode 0700; a directory there of a process
/// that ended is removed at the start.
pub fn shared_ios() -> &'static SharedNative {
    static SHARED: std::sync::OnceLock<SharedNative> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| {
        // Not below the repository: the Tailwind scan of the app walks up to the root of its git work tree. The name
        // holds the user id, so each user of the machine has their own parent.
        let uid = own_uid();
        let parent = std::env::temp_dir().join(format!("ferrobase-shared-native-{uid}"));
        private_dir_of(&parent, uid);
        remove_stale_copies(&parent);
        let own = parent.join(std::process::id().to_string());
        let _ = std::fs::remove_dir_all(&own);
        private_dir_of(&own, uid);
        let (sender, receiver) = std::sync::mpsc::channel();
        // A process-wide worker: detached, so that the lines of the session are not in the span of the test that
        // started it (`crate::log_lines`).
        let _session = ferrobase_log::thread("shared-native")
            .spawn_detached(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
                runtime.block_on(async move {
                    let dir = ferrobase_testlog::private_tempdir_in_with_prefix(&own, "app");
                    let (dir, app, data) = copy_native_app_into(dir, &[]);
                    let h = Harness::start_on(&app, &data, vec![dir], |options| options.native = vec![Platform::Ios]).await;
                    assert!(matches!(&h.ready, Event::Ready { native, .. } if native.len() == 1), "{:?}", h.ready);
                    sender.send(SharedNative { router: h.router.clone(), port: h.port, app: h.app.clone() }).unwrap();
                    // The session lives as long as the process.
                    std::future::pending::<()>().await;
                    drop(h);
                });
            })
            .expect("the thread of the shared native session starts");
        receiver.recv().expect("the shared native session did not start")
    })
}

/// A `/message` or `/hot` socket of a stock binary.
pub struct StockSocket(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl StockSocket {
    /// Sends the text `text`, as the stock HMR client sends its frames on `/hot`.
    pub async fn send(&mut self, text: &str) {
        self.0.send(Message::text(text)).await.unwrap();
    }

    /// Closes the socket from the binary's side and reads to its end: the text frames that the server sent before the
    /// close. The server sends a frame that waits before it reads the close, so a frame of a step before this call is in
    /// the list.
    pub async fn close_and_read(mut self) -> Vec<String> {
        self.0.close(None).await.unwrap();
        let mut texts = Vec::new();
        loop {
            match tokio::time::timeout(HANG_GUARD, self.0.next()).await.expect("the socket did not end within the hang guard") {
                Some(Ok(Message::Text(text))) => texts.push(text.to_string()),
                Some(Ok(Message::Close(_)) | Err(_)) | None => return texts,
                Some(Ok(_)) => {}
            }
        }
    }
}

/// Percent-encodes `text` for a query value.
pub fn encode(text: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte);
    text.bytes().map(|byte| if plain(byte) { char::from(byte).to_string() } else { format!("%{byte:02X}") }).collect()
}

impl Harness {
    /// A session on a copy of `fixture` with the files `added` written into the copy, a new data directory, and the
    /// options that `edit` changes.
    pub async fn start(fixture: &Path, added: &[(&str, &str)], edit: impl FnOnce(&mut SessionOptions)) -> Harness {
        let (dir, app, data) = copy_app(fixture, added);
        Harness::start_on(&app, &data, vec![dir], edit).await
    }

    /// The options of a session on `app` and `data`, with no Fast Refresh and the port `port`. The users are made with
    /// `ferrobase auth` (`common::token_for`), through the control socket of the session.
    pub fn options(app: &Path, data: &Path, port: u16) -> SessionOptions {
        SessionOptions {
            app: app.to_path_buf(),
            data: data.to_path_buf(),
            fast_refresh: false,
            watch: Arc::new(RecordingWatch::default()),
            settings: Settings::default(),
            port,
            threads: BackendThreads::default(),
            native: Vec::new(),
            lan: None,
            lan_port: None,
            tls: None,
            seed: None,
        }
    }

    /// A session on a copy of `e2e-native/fixture` with the files `added`, a native engine for each of `native`, and the
    /// options that `edit` changes.
    pub async fn start_native(native: &[Platform], added: &[(&str, &str)], edit: impl FnOnce(&mut SessionOptions)) -> Harness {
        let (dir, app, data) = copy_native_app(added);
        let native = native.to_vec();
        Harness::start_on(&app, &data, vec![dir], move |options| {
            options.native = native;
            edit(options);
        })
        .await
    }

    /// The answer of the router to `request`, with no listener: the request gets the loopback peer and, when it has
    /// none, the `Host` of the listener.
    pub async fn request(&self, request: Request<Body>) -> Response {
        route(&self.router, self.port, request).await
    }

    /// The head line of a plain bundle answer of `platform` (as JSON) and the whole body.
    pub async fn bundle(&self, platform: &str) -> (Value, String) {
        plain_bundle(&self.router, self.port, platform).await
    }

    /// A socket of a stock binary to `path` (`/message?…` or `/hot`), with no `Origin`, as the Android binary opens it.
    pub async fn stock_socket(&self, path: &str) -> StockSocket {
        let url = format!("ws://127.0.0.1:{}{path}", self.port);
        let (stream, _) = tokio::time::timeout(HANG_GUARD, connect_async(url)).await.expect("no upgrade within the hang guard").unwrap();
        StockSocket(stream)
    }

    /// A phone of `platform`: a bundle request, then a dev socket that says `hello` with the values of the head line.
    /// The socket, the head line, and the first frame of the server.
    pub async fn phone(&self, platform: &str) -> (DevSocket, Value, Value) {
        let (head, _) = self.bundle(platform).await;
        let (socket, first) = self.phone_hello(&head, head["build"].as_u64().unwrap()).await;
        (socket, head, first)
    }

    /// A dev socket that says the `hello` of the head line `head`, with the build `build`, and the first frame.
    pub async fn phone_hello(&self, head: &Value, build: u64) -> (DevSocket, Value) {
        let client = head["client"].as_str().unwrap();
        let mut socket = self.connect(client).await;
        socket.build = build;
        socket
            .send(json!({
                "t": "hello", "client": client, "session": head["session"], "build": build,
                "platform": head["platform"], "secret": head["secret"],
            }))
            .await;
        let first = socket.next().await;
        (socket, first)
    }

    /// The `built` and `failed` events of the next batch: one for each of `engines` engines; the other events before
    /// and between them are skipped.
    pub async fn engine_events(&mut self, engines: usize) -> Vec<Event> {
        let mut found = Vec::new();
        while found.len() < engines {
            let event = self.event().await;
            if matches!(event, Event::Built { .. } | Event::Failed { .. }) {
                found.push(event);
            }
        }
        found
    }

    /// A GET of `path` with the header `accept` when given, through [`Harness::request`].
    pub async fn get_with(&self, path: &str, accept: Option<&str>) -> Response {
        route(&self.router, self.port, get_request(path, accept)).await
    }

    /// A session on the app `app` (made already) and the data directory `data`.
    pub async fn start_on(app: &Path, data: &Path, dirs: Vec<tempfile::TempDir>, edit: impl FnOnce(&mut SessionOptions)) -> Harness {
        Harness::start_on_tls(app, data, dirs, None, edit).await
    }

    /// As [`Harness::start_on`]; with `tls` (the CA certificate as PEM, and a server certificate), an HTTPS listener on
    /// another loopback port with the lists of the loopback listener and its own port, as `ferrobase dev --tls` binds.
    pub async fn start_on_tls(
        app: &Path,
        data: &Path,
        dirs: Vec<tempfile::TempDir>,
        tls: Option<(String, ferrobase::dev::ca::ServerCertificate)>,
        edit: impl FnOnce(&mut SessionOptions),
    ) -> Harness {
        let app = app.canonicalize().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut options = Harness::options(&app, data, port);
        edit(&mut options);
        let watch = Arc::new(RecordingWatch::default());
        options.watch = watch.clone();
        // With `options.lan`, the "LAN" listener of a test is a second loopback port, bound before the start so that
        // the sync origins of the hub can name it. Its lists have the host of `lan.address` and the peers `lan.devices`.
        let lan_listener = match options.lan {
            Some(_) => Some(tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()),
            None => None,
        };
        let lan_port = lan_listener.as_ref().map(|tcp| tcp.local_addr().unwrap().port());
        options.lan_port = lan_port;
        let lan_lists = options.lan.as_ref().zip(lan_port).map(|(lan, port)| lan.lists(port));
        let (tls_listener, certificate) = match tls {
            Some((ca_pem, certificate)) => {
                let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let tls_port = tcp.local_addr().unwrap().port();
                options.tls = Some(ferrobase::dev::session::SessionTls { port: tls_port, ca_pem });
                (Some(tcp), Some(certificate))
            }
            None => (None, None),
        };
        let tls_port = options.tls.as_ref().map(|tls| tls.port);
        let lan = options.lan.clone();
        let (sender, source) = ChannelSource::new();
        let session = DevSession::start(options, Box::new(source)).await.unwrap();
        let lan_server = lan_listener.zip(lan_lists).map(|(tcp, lists)| session.serve_on(tcp, lists));
        let config = certificate.map(|certificate| ferrobase::dev::tls::server_config(certificate).unwrap());
        let tls_server = tls_listener.zip(config.clone()).map(|(tcp, config)| {
            let lists = session.loopback_lists_on(tcp.local_addr().unwrap().port());
            session.serve_tls_on(tcp, config, lists)
        });
        // With `options.lan` too, the HTTPS twin of the "LAN" listener: a third loopback port with the lists of the TLS
        // twin of the LAN listener.
        let mut lan_tls_port = None;
        let lan_tls_server = match (config, &lan) {
            (Some(config), Some(lan)) => {
                let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = tcp.local_addr().unwrap().port();
                lan_tls_port = Some(port);
                Some(session.serve_tls_on(tcp, config, lan.tls_lists(port)))
            }
            _ => None,
        };
        let events = session.events();
        let clients = session.clients();
        let turns = session.turns();
        let hooks = session.backend_hooks();
        let native_hooks = session.native_hooks();
        let stock = session.stock_sockets();
        let kept = session.kept();
        let listeners = session.listener_hook();
        let thumbs = session.thumb_work_for_tests();
        let ready = session.ready(&format!("http://127.0.0.1:{port}"));
        let router = session.router();
        let api = session.api_router_for_tests().await.expect("a backend runs after the start");
        let peer_lists = ferrobase::dev::guard::Lists {
            peers: Some(vec!["10.9.9.8".parse().unwrap(), "10.9.9.9".parse().unwrap()]),
            ..session.loopback_lists_on(port)
        };
        let tls_router = session.router_for_tls(peer_lists.clone());
        let plain_peers_loopback = session.router_for(ferrobase::dev::guard::Lists {
            peers: Some(vec!["10.9.9.8".parse().unwrap(), "10.9.9.9".parse().unwrap(), "127.0.0.1".parse().unwrap()]),
            ..session.loopback_lists_on(port)
        });
        let plain_peers = session.router_for(peer_lists);
        let served = router.clone();
        let server = ferrobase_log::spawn(async move {
            let _ = axum::serve(listener, served.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
        });
        let (signal, on_signal) = oneshot::channel::<()>();
        let (close, listener_closed) = oneshot::channel();
        let run = ferrobase_log::spawn(session.run_until(
            async {
                // A harness that drops the sender stops the loop too.
                let _ = on_signal.await;
            },
            async move {
                let _ = close.send(());
            },
        ));
        Harness {
            watch,
            app,
            data: data.to_path_buf(),
            port,
            ready,
            clients,
            turns,
            hooks,
            kept,
            listeners,
            thumbs,
            web_only: false,
            router,
            api,
            tls_router,
            plain_peers,
            plain_peers_loopback,
            native_hooks,
            stock,
            dirs,
            sender: Some(sender),
            events,
            run: Some(run),
            signal: Some(signal),
            listener_closed: Some(listener_closed),
            server,
            lan_port,
            lan_server,
            tls_port,
            tls_server,
            lan_tls_port,
            lan_tls_server,
            sockets: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Ends the change source and waits for the end of the loop; the directories stay for the caller.
    pub async fn stop(mut self) -> Vec<tempfile::TempDir> {
        drop(self.sender.take());
        let run = self.run.take().unwrap();
        tokio::time::timeout(HANG_GUARD, run).await.expect("the loop did not end within the hang guard").unwrap().unwrap();
        self.server.abort();
        for extra in self.lan_server.iter().chain(&self.tls_server).chain(&self.lan_tls_server) {
            extra.abort();
        }
        std::mem::take(&mut self.dirs)
    }

    /// Stops the loop as the first signal does (the running turn is cancelled), and gives the task of the loop.
    pub fn signal(&mut self) -> JoinHandle<anyhow::Result<()>> {
        let _ = self.signal.take().unwrap().send(());
        self.run.take().unwrap()
    }

    /// Ends when the loop, after a stop, asks the caller to close its listener.
    pub async fn until_listener_closed(&mut self) {
        let closed = self.listener_closed.take().unwrap();
        tokio::time::timeout(HANG_GUARD, closed).await.expect("the listener was not closed within the hang guard").unwrap();
    }

    /// The absolute path of `relative`.
    pub fn path(&self, relative: &str) -> PathBuf {
        self.app.join(relative)
    }

    /// Writes `text` to `relative`: the change is `Create` for a new file, else `Update`.
    pub fn write(&self, relative: &str, text: &str) -> FileChange {
        let path = self.path(relative);
        let kind = if path.exists() { ChangeKind::Update } else { ChangeKind::Create };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        FileChange { path, kind }
    }

    /// Removes the file or the directory `relative`: the change is one `Delete`, as the watcher gives it.
    pub fn remove(&self, relative: &str) -> FileChange {
        let path = self.path(relative);
        if path.is_dir() {
            std::fs::remove_dir_all(&path).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        FileChange { path, kind: ChangeKind::Delete }
    }

    /// The text of `relative`.
    pub fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.path(relative)).unwrap()
    }

    /// Gives the loop the batches that wait.
    pub fn send(&self, waiting: Waiting) {
        self.sender.as_ref().unwrap().send(waiting).unwrap();
    }

    /// One batch of one change.
    pub fn send_one(&self, change: FileChange) {
        self.send(vec![vec![change]]);
    }

    /// The next event of the session.
    pub async fn event(&mut self) -> Event {
        loop {
            let event = tokio::time::timeout(HANG_GUARD, self.events.recv())
                .await
                .expect("no event within the hang guard")
                .expect("the events ended");
            if !(self.web_only && matches!(event, Event::Backend { .. })) {
                return event;
            }
        }
    }

    /// The status and the body of a GET of `path`.
    pub async fn get(&self, path: &str) -> (u16, String) {
        let url = format!("http://127.0.0.1:{}{path}", self.port);
        ferrobase_log::spawn_blocking(move || match ureq::get(&url).call() {
            Ok(response) => (response.status(), response.into_string().unwrap()),
            Err(ureq::Error::Status(status, response)) => (status, response.into_string().unwrap_or_default()),
            Err(error) => panic!("GET {url}: {error}"),
        })
        .await
        .unwrap()
    }

    /// The status and the headers (lower case names) of a request of the text `head` (the request line and the
    /// headers, with no end line): the test writes each header itself.
    pub async fn raw(&self, head: &str) -> (u16, Vec<(String, String)>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        stream.write_all(format!("{head}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        let read = async {
            let mut buffer = [0u8; 4096];
            loop {
                let count = stream.read(&mut buffer).await.unwrap_or(0);
                if count == 0 {
                    break;
                }
                answer.extend_from_slice(&buffer[..count]);
                if answer.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
        };
        tokio::time::timeout(HANG_GUARD, read).await.expect("no answer within the hang guard");
        let text = String::from_utf8_lossy(&answer).to_string();
        let mut lines = text.split("\r\n");
        let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
        let headers = lines
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        (status, headers)
    }

    /// The status and the whole answer (head and body) of a request of the text `head` on the loopback listener.
    pub async fn raw_text(&self, head: &str) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        stream.write_all(format!("{head}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        tokio::time::timeout(HANG_GUARD, stream.read_to_end(&mut answer)).await.expect("no answer within the hang guard").unwrap();
        let text = String::from_utf8_lossy(&answer).to_string();
        let status = text.split(' ').nth(1).unwrap_or_else(|| panic!("no status: {text:?}")).parse().unwrap();
        (status, text)
    }

    /// The session id and the build number of the page that `GET /` gives.
    pub async fn page_meta(&self) -> (String, u64) {
        let (status, html) = self.get("/").await;
        assert_eq!(status, 200, "{html}");
        let at = html.find("name=\"ferrobase-dev\" content=\"").expect("the page has the meta") + "name=\"ferrobase-dev\" content=\"".len();
        let content = &html[at..at + html[at..].find('"').unwrap()];
        let (session, build) = content.rsplit_once(' ').unwrap();
        (session.to_string(), build.parse().unwrap())
    }

    /// A new client id.
    pub fn new_client(&self) -> String {
        let n = self.sockets.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        format!("{n:08x}-0000-4000-8000-{:012x}", u64::from(self.port))
    }

    /// A dev socket of a page as `GET /` gives it, after `hello` and its `ready` (returned).
    pub async fn socket(&self) -> (DevSocket, Value) {
        let client = self.new_client();
        self.socket_as(&client).await
    }

    /// As `socket`, with the client id `client` and the build of the page.
    pub async fn socket_as(&self, client: &str) -> (DevSocket, Value) {
        let (session, build) = self.page_meta().await;
        self.socket_hello(client, &session, build).await
    }

    /// A dev socket that is open and has said nothing, for the client `client`.
    pub async fn connect(&self, client: &str) -> DevSocket {
        let url = format!("ws://127.0.0.1:{}/__ferrobase/dev/ws", self.port);
        let (stream, _) = connect_async(url).await.unwrap();
        DevSocket { stream, client: client.to_string(), build: 0 }
    }

    /// A dev socket that says `hello` with these values, and the first frame of the server.
    pub async fn socket_hello(&self, client: &str, session: &str, build: u64) -> (DevSocket, Value) {
        let url = format!("ws://127.0.0.1:{}/__ferrobase/dev/ws", self.port);
        let (stream, _) = connect_async(url).await.unwrap();
        let mut socket = DevSocket { stream, client: client.to_string(), build };
        socket.send(json!({"t": "hello", "client": client, "session": session, "build": build})).await;
        let first = socket.next().await;
        (socket, first)
    }

    /// What a page does when it opens a route: it asks for the lazy chunk of `file` (relative to the app), runs it
    /// (`delivered`), and says `applied`. Returns the code, and the events of the session up to that `applied`.
    pub async fn visit(&mut self, socket: &mut DevSocket, file: &str) -> (String, Vec<Event>) {
        let (status, code) = self.lazy(&format!("{file}?rolldown-lazy=1"), &socket.client).await;
        assert_eq!(status, 200, "the lazy chunk of {file}: {code}");
        let at = code.rfind("payloadDelivered(\"").expect("the chunk reports its delivery") + "payloadDelivered(\"".len();
        let name = &code[at..at + code[at..].find('"').unwrap()];
        socket.send(json!({"t": "delivered", "file": name})).await;
        socket.send(json!({"t": "applied", "build": socket.build, "result": "none"})).await;
        let mut seen = Vec::new();
        loop {
            match self.event().await {
                Event::Applied { client, .. } if client == socket.client => return (code, seen),
                other => seen.push(other),
            }
        }
    }

    /// The status and the body of `GET /__ferrobase/dev/lazy` for the id `id` and the client `client`.
    pub async fn lazy(&self, id: &str, client: &str) -> (u16, String) {
        self.get(&format!("/__ferrobase/dev/lazy?id={}&client={}", encode(id), encode(client))).await
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
        if let Some(run) = &self.run {
            run.abort();
        }
    }
}

/// Polls `answer` (a lazy request, or a wait of `Clients::wait_for_page`) until `count` lazy requests wait for a
/// `hello`; panics when `answer` ends first: the request was answered with no hold.
pub async fn held_first<F>(clients: &Clients, count: usize, answer: std::pin::Pin<&mut F>)
where
    F: std::future::Future,
    F::Output: std::fmt::Debug,
{
    let race = async {
        tokio::select! {
            biased;
            answer = answer => panic!("answered before the hold: {answer:?}"),
            () = clients.until_lazy_held(count) => {}
        }
    };
    tokio::time::timeout(HANG_GUARD, race).await.expect("no hold and no answer within the hang guard");
}

/// The dev socket of a page.
pub struct DevSocket {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// The client id of the page.
    pub client: String,
    /// The build number of the page.
    pub build: u64,
}

impl DevSocket {
    /// Sends one frame.
    pub async fn send(&mut self, frame: Value) {
        self.stream.send(Message::text(frame.to_string())).await.unwrap();
    }

    /// The next text frame; panics on a close.
    pub async fn next(&mut self) -> Value {
        loop {
            let frame = tokio::time::timeout(HANG_GUARD, self.stream.next())
                .await
                .expect("no frame within the hang guard")
                .expect("the socket closed")
                .expect("the socket failed");
            match frame {
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(text.as_str()).unwrap();
                    if let Some(build) = value["build"].as_u64() {
                        self.build = build;
                    }
                    return value;
                }
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("not a text frame: {other:?}"),
            }
        }
    }

    /// The next frame whose `t` is `t`; the frames before it are returned too.
    pub async fn next_of(&mut self, t: &str) -> (Value, Vec<Value>) {
        let mut before = Vec::new();
        loop {
            let frame = self.next().await;
            if frame["t"] == t {
                return (frame, before);
            }
            before.push(frame);
        }
    }

    /// Sends one text frame as it is.
    pub async fn send_text(&mut self, text: String) {
        self.stream.send(Message::text(text)).await.unwrap();
    }

    /// Waits for the end of the socket: the code of the close frame (`None` with no close frame), and the text frames
    /// before it.
    pub async fn close_code(&mut self) -> (Option<u16>, Vec<Value>) {
        let mut before = Vec::new();
        loop {
            let frame = tokio::time::timeout(HANG_GUARD, self.stream.next()).await.expect("no close within the hang guard");
            match frame {
                Some(Ok(Message::Close(close))) => return (close.map(|close| u16::from(close.code)), before),
                None | Some(Err(_)) => return (None, before),
                Some(Ok(Message::Text(text))) => before.push(serde_json::from_str(text.as_str()).unwrap()),
                Some(Ok(_)) => {}
            }
        }
    }

    /// Closes the socket.
    pub async fn close(mut self) {
        let _ = self.stream.close(None).await;
    }

    /// Closes the socket as a browser does when it unloads the page: with the code 1001 ("going away").
    pub async fn leave(mut self) {
        use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
        let _ = self.stream.close(Some(CloseFrame { code: CloseCode::Away, reason: "".into() })).await;
    }

    /// Waits for the end of the socket: the text frames before it are returned.
    pub async fn closed(&mut self) -> Vec<Value> {
        let mut before = Vec::new();
        loop {
            let frame = tokio::time::timeout(HANG_GUARD, self.stream.next()).await.expect("no close within the hang guard");
            match frame {
                None | Some(Err(_) | Ok(Message::Close(_))) => return before,
                Some(Ok(Message::Text(text))) => before.push(serde_json::from_str(text.as_str()).unwrap()),
                Some(Ok(_)) => {}
            }
        }
    }
}
