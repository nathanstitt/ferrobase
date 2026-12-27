//! Durability of Yjs edits (plan 2d-3 Task 20; spec 26, spike S2 cases 1 to 3; ruling 9): a kill after the ack, a
//! kill before the commit, a backup restore and a lost WAL tail. The server is a `ferrobase serve` child on a copy of
//! `e2e/fixture-yjs` with one route that makes and restores versions (the server edit). The client is a sync client with
//! its own document that lives through each restart.
//!
//! A "power loss" is an image (ruling 9): the test stops the child with SIGSTOP, copies the three database files, lets
//! the child go on, and after a SIGKILL puts the copy back.
//!
//! No sleep, no poll, no bound on elapsed time, a free port, fixed client ids.
use std::{
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, PoisonError, Weak,
        mpsc::{Receiver, channel},
    },
};

use ferrobase_data::Extractor;
use ferrobase_sync::{
    test_support::{Client, Frame, HANG_GUARD, test_id},
    yjs_wire::{FrameKind, YjsFrame, read_state_reply, ulid_bytes},
};
use ferrobase_yjs::{YDoc, extract_text, server_client_id};
use nix::{
    sys::{
        signal::{Signal, kill},
        wait::{WaitPidFlag, WaitStatus, waitpid},
    },
    unistd::Pid,
};
use serde_json::{Value, json};

use crate::{
    common::{EXAMPLE, Server, copy_dir, exit_output, ferrobase, serve_command, start_command, token_for},
    yjs_api::{At, clients_of, item, update},
};

/// The client id of the test's own edits.
const CLIENT: u64 = 5;

/// The route of the server edit: `?id=` makes a version of the document; `?id=&restore=` restores one.
const ROUTE: &str = "import { routes, yjs } from 'ferrobase:server'

routes.post('/version', async (request) => {
    const query = new URL(request.url).searchParams
    const target = { collection: 'docs/docs', id: query.get('id') ?? '', field: 'body' }
    const version = query.get('restore')
    if (version === null) {
        return Response.json(await yjs.createVersion(target))
    }
    await yjs.restore(target, version)
    return Response.json({})
})
";

/// A copy of `e2e/fixture-yjs` with the route, its migration and its web build. The tests that run at one time in one
/// process share it, and the last one removes it.
struct App {
    _root: tempfile::TempDir,
    app: PathBuf,
    web: PathBuf,
}

fn run_ok(args: &[&str]) {
    let output = ferrobase(args).output().unwrap();
    assert!(output.status.success(), "ferrobase {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

fn app() -> Arc<App> {
    static APP: Mutex<Weak<App>> = Mutex::new(Weak::new());
    let mut shared = APP.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(app) = shared.upgrade() {
        return app;
    }
    let made = Arc::new({
        let root = ferrobase_testlog::private_tempdir();
        let app = root.path().join("app");
        copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2e/fixture-yjs"), &app);
        std::os::unix::fs::symlink(Path::new(EXAMPLE).join("node_modules").canonicalize().unwrap(), app.join("node_modules")).unwrap();
        let package = app.join("packages/docs");
        std::fs::create_dir(package.join("server")).unwrap();
        std::fs::write(package.join("server/index.ts"), ROUTE).unwrap();
        std::fs::write(
            package.join("manifest.ts"),
            "export default { name: 'docs', version: '1.0.0', description: 'Test package docs', peerVersions: { ferrobase: '*' }, server: 'server/index.ts' }\n",
        )
        .unwrap();
        let app_arg = app.to_str().unwrap();
        run_ok(&["migrate", "generate", "--app", app_arg, "--package", "docs", "--name", "init"]);
        let web = root.path().join("web");
        run_ok(&["build", "--app", app_arg, "--out", web.to_str().unwrap()]);
        App { _root: root, app, web }
    });
    *shared = Arc::downgrade(&made);
    made
}

fn serve(app: &App, data: &Path) -> Command {
    let mut command = serve_command(&app.app, data);
    command.arg("--prebuilt").arg(&app.web);
    command
}

fn start(app: &App, data: &Path) -> Server {
    start_command(&mut serve(app, data))
}

/// SIGKILL, and the end of the process. `Child::wait` closes the stdin of the child before it waits, and the end of stdin
/// releases a held append (`--test-hold-yjs-append`). A SIGKILL does not end the process at once: on a loaded machine its
/// writer thread could see the end of stdin and commit before the process ends. So the stdin stays open until the
/// process is gone.
fn crash(mut server: Server) {
    let stdin = server.child.stdin.take();
    server.child.kill().unwrap();
    server.child.wait().unwrap();
    drop(stdin);
}

/// `ferrobase backup <args> --data <data> --json`, and its answer.
fn backup(data: &Path, args: &[&str]) -> Value {
    let mut command = ferrobase(&["backup"]);
    command.args(args).args(["--data", data.to_str().unwrap(), "--json"]);
    let output = exit_output(&mut command);
    assert_eq!(output.status.code(), Some(0), "backup {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The server client id of the database of `data` (ruling 9: one for each database id).
fn server_id(data: &Path) -> u64 {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let id: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |row| row.get(0)).unwrap();
    server_client_id(u64::from_le_bytes(id.to_le_bytes()))
}

fn post(server: &Server, data: &Path, more: &str) -> Value {
    let url = format!("{}/api/docs/version?id={}{more}", server.url, test_id("d1"));
    let answer = ureq::post(&url).set("Authorization", &format!("Bearer {}", token_for(data, "alice"))).call().unwrap();
    serde_json::from_str(&answer.into_string().unwrap()).unwrap()
}

fn create_version(server: &Server, data: &Path) -> String {
    post(server, data, "")["id"].as_str().unwrap().to_string()
}

/// The server edit: a restore of `version`.
fn restore(server: &Server, data: &Path, version: &str) {
    post(server, data, &format!("&restore={version}"));
}

fn text(doc: &YDoc) -> String {
    extract_text(doc, &Extractor::parse("text:t").unwrap()).unwrap()
}

fn bits() -> [u8; 16] {
    ulid_bytes(&ferrobase_data::RowId::from(test_id("bd1"))).unwrap()
}

/// The sync client: `doc` holds all that it typed and all that it got, through each restart of the server.
struct Peer {
    doc: YDoc,
    /// The next clock of its own items.
    clock: u64,
    /// The last client frame number.
    sent: u64,
}

/// One socket of the peer with the document open.
struct Socket(Client);

impl Socket {
    async fn open(server: &Server, data: &Path) -> Socket {
        let port = server.url.rsplit_once(':').unwrap().1.trim_end_matches('/').parse().unwrap();
        let (client, _ready) = Client::connect_with_token(port, &token_for(data, "alice")).await;
        Socket(client)
    }

    async fn send(&mut self, kind: FrameKind, seq: u64, payload: Vec<u8>) {
        self.0.send_yjs(&YjsFrame { kind, document: bits(), seq, payload: payload.into() }).await;
    }

    /// The next binary frame; the JSON frames are skipped.
    async fn next(&mut self) -> YjsFrame {
        loop {
            if let Frame::Binary(frame) = self.0.next_frame().await {
                return frame;
            }
        }
    }

    /// The state reply to `state_vector`: the server's state vector and its diff.
    async fn state(&mut self, state_vector: Vec<u8>) -> (Vec<u8>, Vec<u8>) {
        self.send(FrameKind::StateRequest, 0, state_vector).await;
        let reply = self.next().await;
        assert_eq!(reply.kind, FrameKind::StateReply, "{reply:?}");
        let reply = read_state_reply(&reply.payload).unwrap();
        (reply.state_vector.to_vec(), reply.diff.to_vec())
    }

    /// Waits for the ack of the update `seq`.
    async fn ack(&mut self, seq: u64) {
        let frame = self.next().await;
        assert_eq!((frame.kind, frame.seq), (FrameKind::Ack, seq), "{}", String::from_utf8_lossy(&frame.payload));
    }
}

/// The committed document of the server, as a new client reads it.
async fn stored(server: &Server, data: &Path) -> (YDoc, Vec<u8>) {
    let mut socket = Socket::open(server, data).await;
    let (_, diff) = socket.state(vec![0]).await;
    let doc = YDoc::new(1);
    doc.apply(&diff).unwrap();
    (doc, diff)
}

impl Peer {
    fn new() -> Peer {
        // A `YDoc` refuses new items of its own id, so the id of the document is not the id of the edits.
        Peer { doc: YDoc::new(2), clock: 0, sent: 0 }
    }

    /// Inserts the row of the document and opens it.
    async fn create(server: &Server, data: &Path) -> (Peer, Socket) {
        let mut socket = Socket::open(server, data).await;
        let row = json!({"id": test_id("d1"), "title": "t", "body": test_id("bd1")});
        let ops = json!([{"op": "insert", "collection": "docs/docs", "row": row}]);
        socket.0.send(json!({"t": "write", "id": "w1", "key": "0123456789abcdef", "ops": ops})).await;
        loop {
            if let Frame::Json(message) = socket.0.next_frame().await
                && message["t"] == "writeResult"
            {
                assert_eq!(message["ok"], true, "{message}");
                break;
            }
        }
        socket.state(vec![0]).await;
        (Peer::new(), socket)
    }

    /// Applies an own edit to its document and sends it; the number of the frame.
    async fn send(&mut self, socket: &mut Socket, edit: Vec<u8>) -> u64 {
        self.doc.apply(&edit).unwrap();
        self.sent += 1;
        socket.send(FrameKind::Update, self.sent, edit).await;
        self.sent
    }

    /// The update that adds `words` after its last own item.
    fn words(&mut self, words: &str) -> Vec<u8> {
        let at = if self.clock == 0 { At::Root("t") } else { At::After(CLIENT, self.clock - 1) };
        let edit = item(CLIENT, self.clock, at, words);
        self.clock += u64::try_from(words.len()).unwrap();
        edit
    }

    /// Types `words` and waits for the ack; the first clock of the item.
    async fn type_acked(&mut self, socket: &mut Socket, words: &str) -> u64 {
        let first = self.clock;
        let edit = self.words(words);
        let seq = self.send(socket, edit).await;
        socket.ack(seq).await;
        first
    }

    async fn delete_acked(&mut self, socket: &mut Socket, first: u64, length: usize) {
        let edit = update(&[], &[(CLIENT, first, u64::try_from(length).unwrap())]);
        let seq = self.send(socket, edit).await;
        socket.ack(seq).await;
    }

    /// Waits for the update of a server edit, applies it and gives it.
    async fn receive(&mut self, socket: &mut Socket) -> Vec<u8> {
        let frame = socket.next().await;
        assert_eq!(frame.kind, FrameKind::Update, "{frame:?}");
        self.doc.apply(&frame.payload).unwrap();
        frame.payload.to_vec()
    }

    /// Reconnects as the provider does: it takes what the server has and it does not, and sends what the server lacks.
    async fn reconnect(&mut self, server: &Server, data: &Path) {
        let mut socket = Socket::open(server, data).await;
        let (server_vector, diff) = socket.state(self.doc.state_vector().unwrap()).await;
        self.doc.apply(&diff).unwrap();
        let missing = self.doc.encode_diff(&server_vector).unwrap();
        self.sent += 1;
        socket.send(FrameKind::Update, self.sent, missing).await;
        socket.ack(self.sent).await;
    }
}

/// Two versions of the document, made and then removed by the client: a restore of one is a server edit that writes
/// new items of the server client id. The two texts differ in length, so that a reused server client id shows.
async fn two_versions(peer: &mut Peer, socket: &mut Socket, server: &Server, data: &Path) -> (String, String) {
    let first = peer.type_acked(socket, "lost").await;
    let older = create_version(server, data);
    peer.delete_acked(socket, first, 4).await;
    let first = peer.type_acked(socket, "fresh!").await;
    let newer = create_version(server, data);
    peer.delete_acked(socket, first, 6).await;
    (older, newer)
}

/// The server's document and the client's document have equal content, with each of `words`.
async fn assert_converged(peer: &Peer, server: &Server, data: &Path, words: &[&str]) {
    let (doc, _) = stored(server, data).await;
    assert_eq!(text(&doc), text(&peer.doc), "the server and the client differ");
    for word in words {
        assert!(text(&doc).contains(word), "{word} is not in {:?}", text(&doc));
    }
}

/// A server whose first Yjs append waits just before its commit, until a line on its stdin; and the lines of its stderr.
fn start_held(app: &App, data: &Path) -> (Server, Receiver<String>) {
    let mut command = serve(app, data);
    // A stdin that the test holds: the end of stdin would release the append too.
    command.arg("--test-hold-yjs-append").stdin(Stdio::piped()).stderr(Stdio::piped());
    let mut server = start_command(&mut command);
    let lines = lines_of(server.child.stderr.take().unwrap());
    (server, lines)
}

/// S1: an ack comes only after the commit, and the update of an ack is in the state after a SIGKILL.
#[tokio::test]
async fn an_acked_update_survives_a_kill() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let (mut server, lines) = start_held(&app, data.path());
    let (mut peer, mut socket) = Peer::create(&server, data.path()).await;
    let edit = peer.words("kept");
    let seq = peer.send(&mut socket, edit).await;
    wait_for(&lines, "yjs_append_held");
    // An ack would come before this pong: the server sends one socket's messages in order.
    socket.0.expect_nothing_before_pong().await;
    server.child.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
    socket.ack(seq).await;
    crash(server);
    let server = start(&app, data.path());
    let (doc, _) = stored(&server, data.path()).await;
    assert_eq!(text(&doc), "kept");
}

/// S1b: after a kill before the commit the update is not in the state; the client sends it again and gets one ack.
#[tokio::test]
async fn an_unacked_update_is_sent_again() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let (server, lines) = start_held(&app, data.path());
    let (mut peer, mut socket) = Peer::create(&server, data.path()).await;
    let edit = peer.words("held");
    peer.send(&mut socket, edit.clone()).await;
    wait_for(&lines, "yjs_append_held");
    socket.0.expect_nothing_before_pong().await;
    crash(server);

    let server = start(&app, data.path());
    let (doc, _) = stored(&server, data.path()).await;
    assert_eq!(text(&doc), "", "an update with no ack was committed");
    let mut socket = Socket::open(&server, data.path()).await;
    socket.state(vec![0]).await;
    socket.send(FrameKind::Update, 1, edit).await;
    socket.ack(1).await;
    socket.0.expect_nothing_before_pong().await;
    let (doc, _) = stored(&server, data.path()).await;
    assert_eq!(text(&doc), "held");
}

fn lines_of(pipe: std::process::ChildStderr) -> Receiver<String> {
    let (send, lines) = channel();
    // The thread reads to the end of the pipe, so the child never blocks on it.
    ferrobase_log::spawn_thread(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            let _ = send.send(line);
        }
    });
    lines
}

fn wait_for(lines: &Receiver<String>, needle: &str) {
    loop {
        let line = lines.recv_timeout(HANG_GUARD).unwrap_or_else(|error| panic!("no line with {needle}: {error}"));
        if line.contains(needle) {
            return;
        }
    }
}

/// S2 (spike S2 case 1): after a restore of an older backup, the client's diff gives the server each edit back.
#[tokio::test]
async fn backup_restore_then_newer_clients_merge() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let server = start(&app, data.path());
    let (mut peer, mut socket) = Peer::create(&server, data.path()).await;
    peer.type_acked(&mut socket, "one").await;
    let set = backup(data.path(), &["now"])["set"].as_str().unwrap().to_string();
    peer.type_acked(&mut socket, "two").await;
    peer.type_acked(&mut socket, "three").await;
    drop(socket);
    drop(server);
    backup(data.path(), &["restore", &set, "--replace"]);

    let server = start(&app, data.path());
    let (doc, _) = stored(&server, data.path()).await;
    assert_eq!(text(&doc), "one", "the restore lost the later edits");
    peer.reconnect(&server, data.path()).await;
    assert_converged(&peer, &server, data.path(), &["one", "two", "three"]).await;
}

/// S2b (spike S2 case 2): a restore loses a server edit that the client holds. The server writes with a new client id,
/// so the client's diff gives the lost edit back and both get the next server edit.
#[tokio::test]
async fn a_restore_gives_a_new_server_id_and_a_lost_server_edit_converges() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let server = start(&app, data.path());
    let (mut peer, mut socket) = Peer::create(&server, data.path()).await;
    let (older, newer) = two_versions(&mut peer, &mut socket, &server, data.path()).await;
    let set = backup(data.path(), &["now"])["set"].as_str().unwrap().to_string();
    let old_id = server_id(data.path());
    restore(&server, data.path(), &older);
    let lost = peer.receive(&mut socket).await;
    assert!(clients_of(&lost).contains(&old_id), "the server edit has the server client id");
    assert_eq!(text(&peer.doc), "lost");
    drop(socket);
    drop(server);
    backup(data.path(), &["restore", &set, "--replace"]);

    let server = start(&app, data.path());
    let new_id = server_id(data.path());
    let (doc, _) = stored(&server, data.path()).await;
    assert_eq!(text(&doc), "", "the restore lost the server edit");
    restore(&server, data.path(), &newer);
    peer.reconnect(&server, data.path()).await;
    assert_converged(&peer, &server, data.path(), &["lost", "fresh!"]).await;
    assert_ne!(new_id, old_id, "a restore gives a new server client id");
    let (_, state) = stored(&server, data.path()).await;
    assert!(clients_of(&state).contains(&new_id), "the new server edit has the new id");
}

/// The database files of an image.
const FILES: [&str; 3] = ["data.sqlite", "data.sqlite-wal", "data.sqlite-shm"];

/// Copies the database files while the child is stopped: what a power loss could leave.
fn image_of(server: &Server, data: &Path) -> tempfile::TempDir {
    let image = ferrobase_testlog::private_tempdir();
    let pid = Pid::from_raw(i32::try_from(server.child.id()).unwrap());
    kill(pid, Signal::SIGSTOP).unwrap();
    let stopped = waitpid(pid, Some(WaitPidFlag::WUNTRACED));
    let copied: Vec<_> = FILES.iter().map(|name| std::fs::copy(data.join("db").join(name), image.path().join(name))).collect();
    // Before each assert: a stopped child must not stay.
    kill(pid, Signal::SIGCONT).unwrap();
    assert!(matches!(stopped, Ok(WaitStatus::Stopped(_, Signal::SIGSTOP))), "{stopped:?}");
    for copy in copied {
        copy.unwrap();
    }
    image
}

/// S3 (spike S2 case 3): a power loss loses acknowledged commits. The start is unclean, so the server writes with a new
/// client id, and the client's diff gives each of its edits back.
#[tokio::test]
async fn a_power_loss_gives_a_new_server_id_and_converges() {
    let app = app();
    let data = ferrobase_testlog::private_tempdir();
    let server = start(&app, data.path());
    let (mut peer, mut socket) = Peer::create(&server, data.path()).await;
    let (older, newer) = two_versions(&mut peer, &mut socket, &server, data.path()).await;
    let old_id = server_id(data.path());
    let image = image_of(&server, data.path());
    restore(&server, data.path(), &older);
    let lost = peer.receive(&mut socket).await;
    assert!(clients_of(&lost).contains(&old_id), "the server edit has the server client id");
    peer.type_acked(&mut socket, "mine").await;
    drop(socket);
    crash(server);
    for name in FILES {
        std::fs::copy(image.path().join(name), data.path().join("db").join(name)).unwrap();
    }

    let server = start(&app, data.path());
    let new_id = server_id(data.path());
    let (doc, _) = stored(&server, data.path()).await;
    assert_eq!(text(&doc), "", "the image lost the later commits");
    restore(&server, data.path(), &newer);
    peer.reconnect(&server, data.path()).await;
    assert_converged(&peer, &server, data.path(), &["lost", "mine", "fresh!"]).await;
    assert_ne!(new_id, old_id, "an unclean start gives a new server client id");
    let (_, state) = stored(&server, data.path()).await;
    assert!(clients_of(&state).contains(&new_id), "the new server edit has the new id");
}
