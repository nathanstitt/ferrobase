//! The harness of the tests of the dev session: a copy of a fixture app, a temporary data directory, a `ChannelSource`
//! that the test drives, the session's router on a port of its own, and the loop in a task. Each wait is on an event
//! of the session, a frame of a dev socket, or an HTTP answer; `HANG_GUARD` is a failure, not a wait.
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use ferrobase::Settings;
use ferrobase::dev::change::{ChangeKind, ChannelSource, FileChange, Waiting};
use ferrobase::dev::clients::Clients;
use ferrobase::dev::events::Event;
use ferrobase::dev::session::{BackendHooks, BackendThreads, DevSession, KeptCounts, SessionOptions, TurnRecord};
use ferrobase_sync::test_support::HANG_GUARD;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{net::TcpStream, sync::broadcast, sync::mpsc::UnboundedSender, sync::oneshot, task::JoinHandle};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

/// The repository root.
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// A dev session that runs on a copy of a fixture.
pub struct Harness {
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
    /// `event` skips the `backend` events (the tests of the web steps; a config file is a Server path too).
    pub web_only: bool,
    dirs: Vec<tempfile::TempDir>,
    sender: Option<UnboundedSender<Waiting>>,
    events: broadcast::Receiver<Event>,
    run: Option<JoinHandle<anyhow::Result<()>>>,
    /// The stop of the loop, as the first signal of `ferrobase dev` gives it (`DevSession::run_until`).
    signal: Option<oneshot::Sender<()>>,
    /// Ends when the loop asks the caller to close its listener (after the stop).
    listener_closed: Option<oneshot::Receiver<()>>,
    server: JoinHandle<()>,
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
    let dir = tempfile::tempdir().unwrap();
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
            settings: Settings::default(),
            port,
            threads: BackendThreads::default(),
        }
    }

    /// A session on the app `app` (made already) and the data directory `data`.
    pub async fn start_on(app: &Path, data: &Path, dirs: Vec<tempfile::TempDir>, edit: impl FnOnce(&mut SessionOptions)) -> Harness {
        let app = app.canonicalize().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut options = Harness::options(&app, data, port);
        edit(&mut options);
        let (sender, source) = ChannelSource::new();
        let session = DevSession::start(options, Box::new(source)).await.unwrap();
        let events = session.events();
        let clients = session.clients();
        let turns = session.turns();
        let hooks = session.backend_hooks();
        let kept = session.kept();
        let ready = session.ready(&format!("http://127.0.0.1:{port}"));
        let router = session.router();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let (signal, on_signal) = oneshot::channel::<()>();
        let (close, listener_closed) = oneshot::channel();
        let run = tokio::spawn(session.run_until(
            async {
                // A harness that drops the sender stops the loop too.
                let _ = on_signal.await;
            },
            async move {
                let _ = close.send(());
            },
        ));
        Harness {
            app,
            data: data.to_path_buf(),
            port,
            ready,
            clients,
            turns,
            hooks,
            kept,
            web_only: false,
            dirs,
            sender: Some(sender),
            events,
            run: Some(run),
            signal: Some(signal),
            listener_closed: Some(listener_closed),
            server,
            sockets: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Ends the change source and waits for the end of the loop; the directories stay for the caller.
    pub async fn stop(mut self) -> Vec<tempfile::TempDir> {
        drop(self.sender.take());
        let run = self.run.take().unwrap();
        tokio::time::timeout(HANG_GUARD, run).await.expect("the loop did not end within the hang guard").unwrap().unwrap();
        self.server.abort();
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
        tokio::task::spawn_blocking(move || match ureq::get(&url).call() {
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
