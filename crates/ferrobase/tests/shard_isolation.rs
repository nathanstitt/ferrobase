//! Two orgs in one shard do not see each other (plan 9-1, Task 10) [Security]: their rows, `kv`, jobs, commits, pools,
//! kept runtimes, log lines, Sentry events, listener connections, the shard's sockets (to `fetch`) and the database
//! file of the other org (to raw SQL). The model is the two-app test of plan 9-0 (`tests/two_apps.rs`).
//!
//! Each test drives a `Shard` in this process and reaches its orgs through the shard's sockets only: the HTTP socket
//! (`ferrobase::shard::serve_http`, with one `Ferrobase-Org` header for each request, and the sync WebSocket through
//! it) and the listener socket (`ferrobase::shard::serve_listen`, with a first line `FERROBASE-ORG …`), both Unix
//! sockets in a 0700 directory. The binary has the one subscriber of a shard as its global subscriber; each org has its
//! own data directory (with its log database) and its own env file, whose DSN names its own test Sentry server. Each
//! org opens one copy of the example app with no JS listener, with the server code of the fixtures `two_apps`, `read_only`, `org_logs` and
//! `shard_isolation` (the package `isolation`, with the grants `sql` and `fetch`), and the Rust package `fbtest`; all
//! orgs open one build of it (an org never builds, ruling 2b). A test reads a log database or a job table only after
//! the stop of the shard, when each line is written. Two tests also read state of the shard in this process, which no
//! socket gives: I6 fills the kept count of one org with a seam and reads `kept()` of each org, and I8 reads the
//! `listenerConns` counter of each org.
//!
//! Rules: each assertion is made in both directions, and each "does not see" has a twin that sees the item in its own
//! org, so a test that wrote nothing cannot pass. No sleep, no poll, no fixed port: a test waits on an answer, a frame,
//! the end of a stream or the stop of the shard (which closes the Sentry client of each org, and so sends its events).
//! `HANG_GUARD` is a failure path only.
use crate::common;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, atomic::Ordering},
};

use common::{
    PUBLIC_URL, copy_dir,
    in_process::{convert_worker, prebuilt_of, process_log_routes},
    shard::{HttpConn, WebSocket, example_copy_with_no_js_listener, guarded, next_frame, supervisor_dir, text_of, websocket},
    token_for,
};
use ferrobase::shard::{OpenRequest, OrgApp, OrgName, Shard, protocol::preamble, serve_http, serve_listen};
use ferrobase::shard_settings::ShardSettings;
use ferrobase_log::test_support::SentryServer;
use ferrobase_sync::test_support::test_id;
use futures_util::SinkExt as _;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_tungstenite::tungstenite::Message;

/// The user of the sync sockets and the owner of each note. Each org has its own row of this user, with the same id.
const USER: &str = "alice";

/// The client address that the supervisor names in the first line of a listener connection.
const CLIENT: &str = "203.0.113.7:50123";

/// The app that each org opens, and its build.
struct Shared {
    app: tempfile::TempDir,
    prebuilt: tempfile::TempDir,
}

/// Adds the server code of the fixture `fixture` (its file `file` in `packages/notes/server`) to the copy `app`.
fn add_notes_code(app: &Path, fixture: &str, file: &str) {
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(fixture), app);
    let index = app.join("packages/notes/server/index.ts");
    let source = std::fs::read_to_string(&index).unwrap();
    std::fs::write(&index, format!("{source}import './{file}'\n")).unwrap();
}

/// The copy of the example with the fixtures of this binary and the package `fbtest`, and its build, made once.
fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| {
        let app = example_copy_with_no_js_listener();
        add_notes_code(app.path(), "two_apps", "two-apps");
        add_notes_code(app.path(), "read_only", "read-only");
        add_notes_code(app.path(), "org_logs", "org-logs");
        copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/shard_isolation"), app.path());
        let file = app.path().join("package.json");
        let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        package["ferrobase"]["packages"] = json!(["fbtest"]);
        std::fs::write(file, package.to_string()).unwrap();
        let prebuilt = prebuilt_of(app.path());
        Shared { app, prebuilt }
    })
}

/// An org: its name, its data directory, the private directory of its supervisor (the env file, with the DSN of its
/// Sentry server and the token that makes `fbtest` active), its Sentry server, and more keys of its `set`.
struct Org {
    name: &'static str,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
    sentry: SentryServer,
    set: Vec<(&'static str, String)>,
}

impl Org {
    /// An org with the `set` of each org. A test Sentry server owns a runtime of its own: make an org outside the
    /// runtime of the test.
    fn new(name: &'static str) -> Org {
        Org::with_set(name, Vec::new())
    }

    fn with_set(name: &'static str, set: Vec<(&'static str, String)>) -> Org {
        let sentry = SentryServer::start();
        let env = format!("FERROBASE_LOG_SENTRY_DSN={}\nFERROBASE_PKG_FBTEST_TOKEN=t1\n", sentry.dsn("orgkey"));
        Org { name, data: ferrobase_testlog::private_tempdir(), supervisor: supervisor_dir(&env), sentry, set }
    }

    fn org(&self) -> OrgName {
        OrgName::parse(self.name).unwrap()
    }

    /// The greeting of the listener `fbtest.greet` of this org.
    fn greeting(&self) -> String {
        format!("from-{}", self.name)
    }

    fn request(&self) -> OpenRequest {
        let mut set = json!({"http.publicUrl": PUBLIC_URL, "pkg.fbtest.greeting": self.greeting()});
        for (key, value) in &self.set {
            set[*key] = json!(value);
        }
        let body = json!({
            "org": self.name,
            "appDir": shared().app.path(),
            "data": self.data.path(),
            "prebuilt": shared().prebuilt.path(),
            "set": set,
            "envFile": self.supervisor.path().join("supervisor.env"),
        });
        OpenRequest::from_body(serde_json::from_value(body).unwrap()).unwrap()
    }

    /// A token of [`USER`] (the CLI reaches the open org through its control socket).
    async fn token(&self) -> String {
        let data = self.data.path().to_path_buf();
        ferrobase_log::spawn_blocking(move || token_for(&data, USER)).await.unwrap()
    }

    /// The database file of this org.
    fn database(&self) -> PathBuf {
        std::fs::canonicalize(self.data.path()).unwrap().join("db/data.sqlite")
    }

    /// The lines of the log database of this org (read after the stop of the shard) that hold `marker`.
    fn lines_with(&self, marker: &str) -> Vec<ferrobase_log::read::ReadLine> {
        lines_in(self.data.path(), Some(marker))
    }

    /// The events that came to the Sentry server of this org and hold `marker`.
    fn events_with(&self, marker: &str) -> Vec<Value> {
        self.sentry.events().into_iter().filter(|event| event.to_string().contains(marker)).collect()
    }
}

/// The lines of the log database of the data directory `data` that hold `marker` (each line for none).
fn lines_in(data: &Path, marker: Option<&str>) -> Vec<ferrobase_log::read::ReadLine> {
    // The read follows no link, and the temporary directory of macOS is below the link `/var`.
    let data = std::fs::canonicalize(data).unwrap();
    let grep = marker.map(str::to_string);
    let query = ferrobase_log::read::Query { min_level: tracing::Level::TRACE, since: None, grep, limit: 100_000 };
    let (lines, _) = ferrobase_log::read::read(&ferrobase_log::database::log_file(&data), &query, 0).expect("the log rows");
    lines
}

/// Runs `body` on a new runtime with four workers, outside the runtimes of the test Sentry servers.
fn run(body: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap().block_on(body);
}

/// A shard in this process with its HTTP socket and its listener socket, in a private directory.
struct Scene {
    shard: Arc<Shard>,
    http: PathBuf,
    listen: PathBuf,
    _dir: tempfile::TempDir,
}

impl Scene {
    /// A shard with the default settings: `shard.maxKeptRuntimes` is 32.
    fn start() -> Scene {
        let shard = Arc::new(Shard::new(ShardSettings::default(), process_log_routes().clone(), convert_worker()));
        let dir = ferrobase_testlog::private_tempdir();
        let (http, listen) = (dir.path().join("http.sock"), dir.path().join("listen.sock"));
        // The shard runs as the uid of the test, as the shard of `ferrobase shard` with no supervisor.
        let own = nix::unistd::geteuid().as_raw();
        ferrobase_log::spawn(serve_http(tokio::net::UnixListener::bind(&http).unwrap(), Arc::clone(&shard), own, None));
        ferrobase_log::spawn(serve_listen(tokio::net::UnixListener::bind(&listen).unwrap(), Arc::clone(&shard), own, None));
        Scene { shard, http, listen, _dir: dir }
    }

    /// Opens `org`, and makes [`USER`] in it.
    async fn open(&self, org: &Org) -> Arc<OrgApp> {
        guarded("the open", self.shard.open(org.request())).await.unwrap_or_else(|error| panic!("the open of {}: {error}", org.name));
        org.token().await;
        self.shard.app(&org.org()).unwrap()
    }

    /// Opens each org of `orgs`.
    async fn open_all(&self, orgs: &[&Org]) {
        for org in orgs {
            self.open(org).await;
        }
    }

    /// A new connection to the HTTP socket.
    async fn conn(&self) -> HttpConn {
        HttpConn::connect(&self.http).await
    }

    /// A connection of the listener socket that has sent the first line of `listener` of `org`, then `more`.
    async fn listener(&self, org: &str, listener: &str, more: &[u8]) -> tokio::net::UnixStream {
        let mut stream = guarded("the connect", tokio::net::UnixStream::connect(&self.listen)).await.unwrap();
        stream.write_all(preamble(org, listener, CLIENT.parse().unwrap(), None).as_bytes()).await.unwrap();
        stream.write_all(more).await.unwrap();
        stream
    }

    /// Stops the shard in order: each org closes, and its log writer writes each line that waits.
    async fn stop(&self) {
        guarded("the stop", self.shard.stop()).await.unwrap();
    }
}

/// A JSON request of the org `org` to `path` through the HTTP socket, which must answer 200.
async fn call(conn: &mut HttpConn, org: &str, method: &str, path: &str, body: Option<&Value>) -> Value {
    let answer = conn.send(method, path, &[("Ferrobase-Org", org)], body).await;
    assert_eq!(answer.status, 200, "{method} {path} of {org}: {answer:?}");
    answer.body
}

/// The note `name` of [`USER`], written in `org` by the route of the fixture `read_only`.
async fn write_note(conn: &mut HttpConn, org: &str, name: &str) {
    let body = json!({ "id": test_id(name), "owner": test_id(USER) });
    assert_eq!(call(conn, org, "POST", "/api/notes/ro/note", Some(&body)).await["ok"], true);
}

/// The note `name` as the org `org` reads it: `null` when the org has no such note.
async fn read_note(conn: &mut HttpConn, org: &str, name: &str) -> Value {
    call(conn, org, "GET", &format!("/api/notes/ro/note/{}", test_id(name)), None).await["note"].clone()
}

/// The sync socket of `org` through the HTTP socket, after `hello` with a token of [`USER`] and its `ready`.
async fn sync_socket(scene: &Scene, org: &Org) -> WebSocket {
    let token = org.token().await;
    let mut socket = websocket(&scene.http, &[("Ferrobase-Org", org.name)]).await.unwrap_or_else(|status| panic!("the upgrade: {status}"));
    let hello = json!({"t": "hello", "protocol": ferrobase_sync::protocol::PROTOCOL_VERSION, "token": token});
    socket.send(Message::text(hello.to_string())).await.unwrap();
    let ready = next_frame(&mut socket).await;
    assert_eq!(ready["t"], "ready", "{}: {ready}", org.name);
    socket
}

/// A sync socket of an org with one subscription, and the last commit seq that it got: the seq of its snapshot, then the
/// seq of each `commit` frame that the test read. A session drops each commit at or below the last one that it sent
/// (`seq <= last_commit`), so a leaked commit can be seen only when its seq is above this value.
struct Watch {
    org: &'static str,
    socket: WebSocket,
    seq: u64,
}

impl Watch {
    /// The next text frame; a `commit` frame moves `seq`.
    async fn next(&mut self) -> Value {
        let frame = next_frame(&mut self.socket).await;
        if frame["t"] == "commit" {
            self.seq = frame["seq"].as_u64().unwrap_or_else(|| panic!("a commit frame has a seq: {frame}"));
        }
        frame
    }
}

/// A sync socket of `org` with the subscription `s1` to `collection`, and the sorted ids of its snapshot.
async fn watcher(scene: &Scene, org: &Org, collection: &str) -> (Watch, Vec<String>) {
    let mut socket = sync_socket(scene, org).await;
    socket.send(Message::text(json!({"t": "sub", "id": "s1", "collection": collection, "where": null}).to_string())).await.unwrap();
    loop {
        let frame = next_frame(&mut socket).await;
        if frame["t"] == "snapshot" {
            let mut ids: Vec<String> =
                frame["rows"].as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap().to_string()).collect();
            ids.sort();
            let seq = frame["seq"].as_u64().unwrap_or_else(|| panic!("a snapshot has a seq: {frame}"));
            return (Watch { org: org.name, socket, seq }, ids);
        }
    }
}

/// The sorted ids of the notes that a new sync socket of `org` sees.
async fn notes_of(scene: &Scene, org: &Org) -> Vec<String> {
    watcher(scene, org, "notes/notes").await.1
}

/// Writes items of the package `isolation` in the org of `from` until the next write of that org has a seq above the
/// last commit that `other` got: each write moves the seq of the org by one (the seq of `from` is at least
/// `from.seq`). An item is not a note, so its commit gives the notes subscription of `from` a `commit` frame with no
/// row, which the next wait of `from` reads. A leaked write of `from` is then new to the session of `other`, which does
/// not drop it.
async fn pass_the_seq_of(conn: &mut HttpConn, from: &Watch, other: &Watch) {
    for index in 0..other.seq.saturating_sub(from.seq) {
        let body = json!({"id": test_id(&format!("f-{}-{index}", from.org)), "title": "a filler"});
        assert_eq!(call(conn, from.org, "POST", "/api/isolation/item", Some(&body)).await["ok"], true);
    }
}

/// The sorted test ids of `names`.
fn ids(names: &[&str]) -> Vec<String> {
    let mut ids: Vec<String> = names.iter().map(|name| test_id(name)).collect();
    ids.sort();
    ids
}

/// Reads frames of the sockets of two orgs until the socket of `own` gets the row `name`, which the server code of `own`
/// writes, and the `commit` after it; gives the seq of that commit. A row that comes to the socket of `other` fails at
/// once. That branch catches a write into the database of the other org (a run in the wrong org), whose seq is new to
/// that org; it does not prove that no commit fans out to the hub of the other org, as a leaked commit at or below the
/// last seq of the other session is dropped (I4 covers the hub, with the seq check of `a_commit_of`). A frame is never
/// lost when the other branch wins: `next_frame` gives a frame at the end of its read, with no wait after it.
async fn row_in_own(own: &mut Watch, other: &mut Watch, name: &str) -> u64 {
    let id = test_id(name);
    let mut seen = false;
    loop {
        tokio::select! {
            frame = own.next() => {
                seen |= frame.to_string().contains(&id);
                if seen && frame["t"] == "commit" {
                    return own.seq;
                }
            }
            frame = other.next() => {
                assert!(!frame.to_string().contains(&id), "the row {name} of {} came to the socket of {}: {frame}", own.org, other.org);
            }
        }
    }
}

/// Reads frames of the socket `watch` until its probe row `probe` and the `commit` after it, and fails at once at a
/// frame that names the row `foreign` of the other org. A leaked commit can stop the probe for ever (the probe's seq is
/// then at or below the last commit that the session sent), so the check is made at each frame, not after the probe.
async fn probe_without(watch: &mut Watch, probe: &str, foreign: &str) {
    let foreign_id = test_id(foreign);
    let probe_id = test_id(probe);
    let mut earlier = Vec::new();
    let mut seen = false;
    loop {
        let frame = watch.next().await;
        let text = frame.to_string();
        assert!(
            !text.contains(&foreign_id),
            "the socket of {} got the row {foreign} of the other org: {frame} after {earlier:?}",
            watch.org
        );
        seen |= text.contains(&probe_id);
        if seen && frame["t"] == "commit" {
            return;
        }
        earlier.push(frame);
    }
}

/// Asserts that the seq `leak` of a write of `from` is above the last commit that the socket of `other` got: a commit of
/// that seq that leaked to the session of `other` would be sent, not dropped.
fn assert_new_to(leak: u64, from: &str, other: &Watch) {
    assert!(
        leak > other.seq,
        "the write of {from} has the seq {leak}, not above the last seq {} of {}: a leak would be dropped",
        other.seq,
        other.org
    );
}

/// Sends a `ping` on `socket` and asserts that the first frame after it is its `pong`: no other frame came before.
async fn nothing_before_pong(socket: &mut WebSocket, what: &str) {
    socket.send(Message::text(json!({"t": "ping"}).to_string())).await.unwrap();
    let frame = next_frame(socket).await;
    assert_eq!(frame, json!({"t": "pong"}), "{what}");
}

/// I1: a row that one org writes is in its own snapshot and its own read, not in those of the other org.
#[test]
fn a_row_of_one_org_is_not_in_the_other() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    run(async {
        let scene = Scene::start();
        scene.open_all(&[&acme, &beta]).await;
        let mut conn = scene.conn().await;
        write_note(&mut conn, "acme", "n1").await;
        assert_eq!(notes_of(&scene, &acme).await, ids(&["n1"]), "acme has its row");
        assert_eq!(notes_of(&scene, &beta).await, ids(&[]), "the row of acme is in beta");
        write_note(&mut conn, "beta", "n2").await;
        assert_eq!(notes_of(&scene, &beta).await, ids(&["n2"]), "beta has its row only");
        assert_eq!(notes_of(&scene, &acme).await, ids(&["n1"]), "the row of beta is in acme");
        assert_eq!(read_note(&mut conn, "acme", "n1").await["id"], test_id("n1"), "acme reads its row");
        assert_eq!(read_note(&mut conn, "beta", "n1").await, Value::Null, "beta reads the row of acme");
        assert_eq!(read_note(&mut conn, "beta", "n2").await["id"], test_id("n2"), "beta reads its row");
        assert_eq!(read_note(&mut conn, "acme", "n2").await, Value::Null, "acme reads the row of beta");
        scene.stop().await;
    });
}

/// I2: a `kv` value that the server code of one org sets is read by its own route; the route of the other org reads
/// `null`, or its own value.
#[test]
fn kv_is_per_org() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    run(async {
        let scene = Scene::start();
        scene.open_all(&[&acme, &beta]).await;
        let mut conn = scene.conn().await;
        let kv = "/api/notes/two-apps/kv";
        assert_eq!(call(&mut conn, "acme", "POST", kv, Some(&json!({"value": "of acme"}))).await["ok"], true);
        assert_eq!(call(&mut conn, "acme", "GET", kv, None).await["value"], "of acme", "acme reads its value");
        assert_eq!(call(&mut conn, "beta", "GET", kv, None).await["value"], Value::Null, "beta reads the value of acme");
        assert_eq!(call(&mut conn, "beta", "POST", kv, Some(&json!({"value": "of beta"}))).await["ok"], true);
        assert_eq!(call(&mut conn, "beta", "GET", kv, None).await["value"], "of beta", "beta reads its value");
        assert_eq!(call(&mut conn, "acme", "GET", kv, None).await["value"], "of acme", "acme reads the value of beta");
        scene.stop().await;
    });
}

/// The ids of the payloads of the jobs `two-apps-row` in the job table of `org` (read after the stop).
fn jobs_in(org: &Org) -> Vec<String> {
    let conn = ferrobase_data::connection::open(org.database()).unwrap();
    conn.prepare("SELECT json_extract(payload, '$.id') FROM _jobs WHERE name = ?1 ORDER BY id")
        .unwrap()
        .query_map(["two-apps-row"], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// One direction of I3: `from` enqueues a job that runs now (`job`) and one that waits (`later`); the row of `job` comes
/// to the sync socket of `from`, with a seq above the last commit of the socket of `other` (fillers make it so). Then
/// `other` writes `probe`, and its socket sees it with no frame of the row of `job` before it.
async fn a_job_of(conn: &mut HttpConn, from: &mut Watch, other: &mut Watch, job: &str, later: &str, probe: &str) {
    pass_the_seq_of(conn, from, other).await;
    let owner = test_id(USER);
    for body in [json!({"id": test_id(job), "owner": owner}), json!({"id": test_id(later), "owner": owner, "delay": 3_600_000})] {
        let enqueued = call(conn, from.org, "POST", "/api/notes/two-apps/job", Some(&body)).await;
        assert_eq!(enqueued["ok"], true, "{enqueued}");
    }
    let leak = row_in_own(from, other, job).await;
    assert_new_to(leak, from.org, other);
    write_note(conn, other.org, probe).await;
    probe_without(other, probe, job).await;
}

/// I3: a job runs in the pool of its own org: its row is in that org only, and the job table of the other org has no
/// row of it.
#[test]
fn a_job_runs_in_its_own_org() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    run(async {
        let scene = Scene::start();
        scene.open_all(&[&acme, &beta]).await;
        let mut conn = scene.conn().await;
        let (mut watch_acme, empty_acme) = watcher(&scene, &acme, "notes/notes").await;
        let (mut watch_beta, empty_beta) = watcher(&scene, &beta, "notes/notes").await;
        assert_eq!((empty_acme, empty_beta), (ids(&[]), ids(&[])));
        a_job_of(&mut conn, &mut watch_acme, &mut watch_beta, "j1", "j1-later", "p1").await;
        a_job_of(&mut conn, &mut watch_beta, &mut watch_acme, "j2", "j2-later", "p2").await;
        assert_eq!(notes_of(&scene, &acme).await, ids(&["j1", "p2"]), "acme has its job row and its probe only");
        assert_eq!(notes_of(&scene, &beta).await, ids(&["j2", "p1"]), "beta has its job row and its probe only");
        drop((watch_acme, watch_beta));
        scene.stop().await;
    });
    assert_eq!(jobs_in(&acme), ids(&["j1-later"]), "the job table of acme has its waiting job only");
    assert_eq!(jobs_in(&beta), ids(&["j2-later"]), "the job table of beta has its waiting job only");
}

/// One direction of I4: `name` is written in `from`; the sync socket of `from` gets the commit with the row, with a seq
/// above the last commit of the socket of `other` (fillers make it so: a leak of a lower seq would be dropped). Then the
/// probe `probe` is written in `other`, and the socket of `other` gets it with no frame of `name` before it. The probe
/// orders the result: a commit that leaked to the socket of `other` comes on the same commit stream, before the probe,
/// so the check does not depend on when the session of `other` reads its commits (its loop takes the socket first).
async fn a_commit_of(conn: &mut HttpConn, from: &mut Watch, other: &mut Watch, name: &str, probe: &str) {
    pass_the_seq_of(conn, from, other).await;
    write_note(conn, from.org, name).await;
    // `other` is read in the same wait: a frame of the row there fails at once.
    let leak = row_in_own(from, other, name).await;
    assert_new_to(leak, from.org, other);
    write_note(conn, other.org, probe).await;
    probe_without(other, probe, name).await;
}

/// I4: the sync sockets of acme and beta subscribe to the same collection name; a commit of one org reaches only its
/// own sockets.
#[test]
fn a_commit_reaches_only_its_own_sockets() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    run(async {
        let scene = Scene::start();
        scene.open_all(&[&acme, &beta]).await;
        let mut conn = scene.conn().await;
        let (mut watch_acme, _) = watcher(&scene, &acme, "notes/notes").await;
        let (mut watch_beta, _) = watcher(&scene, &beta, "notes/notes").await;
        a_commit_of(&mut conn, &mut watch_acme, &mut watch_beta, "n1", "p1").await;
        a_commit_of(&mut conn, &mut watch_beta, &mut watch_acme, "n2", "p2").await;
        for watch in [&mut watch_acme, &mut watch_beta] {
            nothing_before_pong(&mut watch.socket, &format!("the socket of {} got a frame after its last commit", watch.org)).await;
        }
        drop((watch_acme, watch_beta));
        scene.stop().await;
    });
}

/// The pool ids (`<start id>-<index>`) in the spans of `line`.
fn pools_of(line: &ferrobase_log::read::ReadLine) -> Vec<String> {
    let mut pools = Vec::new();
    collect_pools(&line.spans, &mut pools);
    pools
}

fn collect_pools(value: &Value, pools: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(pool)) = map.get("pool") {
                pools.push(pool.clone());
            }
            map.values().for_each(|value| collect_pools(value, pools));
        }
        Value::Array(values) => values.iter().for_each(|value| collect_pools(value, pools)),
        _ => {}
    }
}

/// I5 (B3): the pools of acme and beta have different ids, and no JS call of one org runs in a runtime of the other.
/// Each org runs two jobs and two route calls of the package `isolation`, whose server code logs a marker at `warn`
/// (a job also writes an item). The span of each job and of each route call names the pool of its run (`pool`). The
/// lines of the jobs and the routes of one org give one pool id, and the two orgs give two, with two start ids. Each line
/// of the log database of an org that names a pool names the pool of that org.
#[test]
fn the_pools_differ() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    run(async {
        let scene = Scene::start();
        scene.open_all(&[&acme, &beta]).await;
        let mut conn = scene.conn().await;
        let (mut watch_acme, _) = watcher(&scene, &acme, "isolation/items").await;
        let (mut watch_beta, _) = watcher(&scene, &beta, "isolation/items").await;
        // The orgs take turns: acme 1, beta 1, acme 2, beta 2.
        for job in ["1", "2"] {
            for org in [&acme, &beta] {
                let item = format!("{}-job-{job}", org.name);
                let body = json!({"id": test_id(&item), "marker": format!("pool-job-{job}-of-{}", org.name)});
                assert_eq!(call(&mut conn, org.name, "POST", "/api/isolation/job", Some(&body)).await["ok"], true);
                let (own, other) = if org.name == "acme" { (&mut watch_acme, &mut watch_beta) } else { (&mut watch_beta, &mut watch_acme) };
                row_in_own(own, other, &item).await;
                let body = json!({"marker": format!("pool-route-{job}-of-{}", org.name)});
                assert_eq!(call(&mut conn, org.name, "POST", "/api/isolation/warn", Some(&body)).await["ok"], true);
            }
        }
        drop((watch_acme, watch_beta));
        scene.stop().await;
    });
    let pool_of = |org: &Org| {
        let mut pools = Vec::new();
        for (kind, job) in [("job", "1"), ("job", "2"), ("route", "1"), ("route", "2")] {
            let marker = format!("pool-{kind}-{job}-of-{}", org.name);
            let lines = org.lines_with(&marker);
            assert!(!lines.is_empty(), "the {kind} {job} of {} has its line", org.name);
            for line in &lines {
                assert!(!pools_of(line).is_empty(), "the line {marker} names a pool: {}", line.spans);
            }
            pools.extend(lines.iter().flat_map(pools_of));
        }
        pools.sort();
        pools.dedup();
        assert_eq!(pools.len(), 1, "the jobs and routes of {} ran on one pool: {pools:?}", org.name);
        pools.remove(0)
    };
    let (pool_acme, pool_beta) = (pool_of(&acme), pool_of(&beta));
    let start = |pool: &str| pool.split_once('-').unwrap_or_else(|| panic!("the pool {pool} has no two parts")).0.to_string();
    assert_ne!(start(&pool_acme), start(&pool_beta), "the pools of acme and beta have one start id");
    for (org, own) in [(&acme, &pool_acme), (&beta, &pool_beta)] {
        let named: Vec<String> = lines_in(org.data.path(), None).iter().flat_map(pools_of).collect();
        assert!(named.iter().all(|pool| pool == own), "a line of {} names a pool that is not its own {own}: {named:?}", org.name);
    }
}

/// One direction of I6: the kept runtimes of the pool of `full` pass their bound (its own `EngineCounts`), below the
/// ceiling of the shard; `other` counts nothing, and answers a write that it reads and `full` does not.
async fn the_bound_of(scene: &Scene, conn: &mut HttpConn, full: &Org, other: &Org, note: &str) {
    let full_app = scene.shard.app(&full.org()).unwrap();
    let other_app = scene.shard.app(&other.org()).unwrap();
    for _ in 0..=ferrobase_js::MAX_KEPT_RUNTIMES {
        full_app.engine_counts().note_kept_for_tests();
    }
    guarded("the bound of the pool", Arc::clone(full_app.engine_counts()).full()).await;
    assert_eq!(full_app.kept(), ferrobase_js::MAX_KEPT_RUNTIMES + 1, "the bound of {} is full", full.name);
    assert_eq!(other_app.kept(), 0, "the kept runtimes of {} count in {}", full.name, other.name);
    write_note(conn, other.name, note).await;
    assert_eq!(read_note(conn, other.name, note).await["id"], test_id(note), "{} answers after the bound of {}", other.name, full.name);
    assert_eq!(read_note(conn, full.name, note).await, Value::Null, "the note of {} is in {}", other.name, full.name);
}

/// I6: the kept runtimes of each org count in that org only. The test fills the bound of the pool of one org
/// (`MAX_KEPT_RUNTIMES` + 1 = 9 in its own `EngineCounts`, through the seam `note_kept_for_tests`): `kept()` of the
/// other org stays 0. In a shard a full bound of one org closes nothing: only the kept total of the shard is a ceiling
/// (ruling 12: past `shard.maxKeptRuntimes`, 32 here, the shard exits 70). The total stays below it after both
/// directions (18), so the check that the other org answers a write (and the full org does not see it) is that the
/// full bound of one org closed neither org. The shard is not over its ceiling at the end.
#[test]
fn kept_runtimes_count_in_their_own_org() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    run(async {
        let scene = Scene::start();
        assert!(2 * (ferrobase_js::MAX_KEPT_RUNTIMES + 1) <= scene.shard.settings().max_kept_runtimes, "below the shard ceiling");
        scene.open_all(&[&acme, &beta]).await;
        let mut conn = scene.conn().await;
        the_bound_of(&scene, &mut conn, &acme, &beta, "after-acme").await;
        // The other direction: beta fills its own bound; acme keeps its count of 9 and answers.
        let beta_app = scene.shard.app(&beta.org()).unwrap();
        for _ in 0..=ferrobase_js::MAX_KEPT_RUNTIMES {
            beta_app.engine_counts().note_kept_for_tests();
        }
        guarded("the bound of the pool", Arc::clone(beta_app.engine_counts()).full()).await;
        assert_eq!(scene.shard.app(&acme.org()).unwrap().kept(), ferrobase_js::MAX_KEPT_RUNTIMES + 1, "beta counts in acme");
        write_note(&mut conn, "acme", "after-beta").await;
        assert_eq!(read_note(&mut conn, "acme", "after-beta").await["id"], test_id("after-beta"), "acme answers after the bound of beta");
        assert_eq!(read_note(&mut conn, "beta", "after-beta").await, Value::Null, "the note of acme is in beta");
        assert!(!scene.shard.kept_is_over(), "the shard is below its ceiling");
        scene.stop().await;
    });
}

/// I7: a `warn` line that a route of one org logs goes to the log database and the Sentry server of that org only:
/// not to the other org, and not to the Sentry of the shard itself (plan ruling 16, the final ruling I1). The twin: a
/// line of the shard (with no org) goes to the Sentry of the shard, and to the Sentry of no org. The process delivery
/// of this binary gets the client of the shard from `bind_process_sentry`, as `ferrobase shard` gives it
/// (`tests/shard_open.rs` tests that wiring).
#[test]
fn log_lines_and_sentry_events_stay_in_their_org() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let shard_sentry = SentryServer::start();
    let process = process_log_routes().process();
    let dsn = zeroize::Zeroizing::new(shard_sentry.dsn("shardkey"));
    ferrobase::log_service::bind_process_sentry(process, Some(dsn), &ferrobase::log_settings::LogSettings::default());
    run(async {
        let scene = Scene::start();
        scene.open_all(&[&acme, &beta]).await;
        let mut conn = scene.conn().await;
        for org in [&acme, &beta] {
            let body = json!({"marker": format!("log-line-of-{}", org.name)});
            assert_eq!(call(&mut conn, org.name, "POST", "/api/isolation/warn", Some(&body)).await["ok"], true);
        }
        // The thread of the test runs the work of no org: this line is of the shard.
        tracing::warn!(target: "ferrobase::test", context = "log-line-of-the-shard", "a line of the shard");
        // The close of each org closes its Sentry client, which sends each event that waits.
        scene.stop().await;
    });
    // The close of the client of the shard sends each event that waits.
    process.set_sentry(None);
    let shard_marker = "log-line-of-the-shard";
    let shard_events = |marker: &str| shard_sentry.events().into_iter().filter(|event| event.to_string().contains(marker)).count();
    assert_eq!(shard_events(shard_marker), 1, "the line of the shard is in the Sentry of the shard");
    for (own, other) in [(&acme, &beta), (&beta, &acme)] {
        let marker = format!("log-line-of-{}", own.name);
        assert!(!own.lines_with(&marker).is_empty(), "the line {marker} is in the log database of {}", own.name);
        assert!(other.lines_with(&marker).is_empty(), "the line {marker} is in the log database of {}", other.name);
        assert_eq!(own.events_with(&marker).len(), 1, "the event {marker} is in the Sentry of {}", own.name);
        assert!(other.events_with(&marker).is_empty(), "the event {marker} is in the Sentry of {}", other.name);
        assert_eq!(shard_events(&marker), 0, "the event {marker} of {} is in the Sentry of the shard", own.name);
        assert!(own.events_with(shard_marker).is_empty(), "the line of the shard is in the Sentry of {}", own.name);
    }
}

/// The `listenerConns` count of `org`.
fn listener_conns(scene: &Scene, org: &Org) -> u64 {
    scene.shard.app(&org.org()).unwrap().counters().listener_conns.load(Ordering::SeqCst)
}

/// A connection of `fbtest.secure` of `org` that answered `WHO` (it stays open).
async fn open_connection(scene: &Scene, org: &Org) -> tokio::net::UnixStream {
    let mut open = scene.listener(org.name, "fbtest.secure", b"WHO\r\n").await;
    let mut answer = [0_u8; 7];
    let read = guarded("the answer of WHO", open.read_exact(&mut answer)).await;
    assert!(read.is_ok() && &answer == b"plain\r\n", "the connection of {} answers: {read:?} {answer:?}", org.name);
    open
}

/// I8: a listener connection reaches the listener of its own org, and counts in that org only. The line of
/// `fbtest.greet` of each org gets the greeting of that org. An open connection of acme counts in acme and not in
/// beta; then an open connection of beta counts in beta, and acme keeps its count of 1.
#[test]
fn a_listener_connection_stays_in_its_org() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    run(async {
        let scene = Scene::start();
        scene.open_all(&[&acme, &beta]).await;
        for org in [&acme, &beta] {
            let mut greet = scene.listener(org.name, "fbtest.greet", b"").await;
            assert_eq!(text_of(&mut greet).await, format!("{}\r\n", org.greeting()), "the line of {} reaches its own listener", org.name);
        }
        let mut of_acme = open_connection(&scene, &acme).await;
        assert_eq!((listener_conns(&scene, &acme), listener_conns(&scene, &beta)), (1, 0), "the connection of acme counts in acme only");
        let mut of_beta = open_connection(&scene, &beta).await;
        assert_eq!((listener_conns(&scene, &acme), listener_conns(&scene, &beta)), (1, 1), "the connection of beta counts in beta only");
        for stream in [&mut of_acme, &mut of_beta] {
            stream.write_all(b"QUIT\r\n").await.unwrap();
            assert_eq!(text_of(stream).await, "221 bye\r\n");
        }
        scene.stop().await;
    });
}

/// The answer of a `fetch` of `url` by the server code of `org`: `{status, text}`, or `{code, message}`.
async fn fetch_of(conn: &mut HttpConn, org: &str, url: &str) -> Value {
    call(conn, org, "POST", "/api/isolation/fetch", Some(&json!({ "url": url }))).await
}

/// I9: a server-code `fetch` of an org cannot reach the sockets of the shard: a Unix path cannot be fetched (each
/// scheme that names one is refused), and loopback is refused by the egress rules of the shard (`fetch.allowCidr` is
/// shard-level, Task 3), for acme and for beta. The twin: the same route of the org gamma, whose supervisor gives
/// `fetch.allowCidr=127.0.0.1/32`, reaches a loopback server (the test Sentry server of acme), so the refusal is the rule
/// of the shard, not a fault of the route.
#[test]
fn a_fetch_cannot_reach_the_sockets_of_the_shard() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    let gamma = Org::with_set("gamma", vec![("fetch.allowCidr", "127.0.0.1/32".to_string())]);
    let loopback = format!("http://127.0.0.1:{}/", acme.sentry.port());
    let named = format!("http://localhost:{}/", acme.sentry.port());
    run(async {
        let scene = Scene::start();
        scene.open_all(&[&acme, &beta, &gamma]).await;
        let mut conn = scene.conn().await;
        let http = scene.http.to_str().unwrap().to_string();
        let listen = scene.listen.to_str().unwrap().to_string();
        let encoded = http.replace('/', "%2F");
        let socket_urls =
            [format!("file://{http}"), format!("file://{listen}"), format!("unix:{http}"), format!("http+unix://{encoded}/api/")];
        for org in ["acme", "beta"] {
            for url in &socket_urls {
                let answer = fetch_of(&mut conn, org, url).await;
                assert_eq!(answer["code"], "scheme_refused", "{org} fetches {url}: {answer}");
            }
            for url in [&loopback, &named] {
                let answer = fetch_of(&mut conn, org, url).await;
                assert_eq!(answer["code"], "egress_refused", "{org} fetches {url}: {answer}");
            }
        }
        let twin = fetch_of(&mut conn, "gamma", &loopback).await;
        assert!(twin["status"].is_u64(), "the twin reaches loopback with the range of its supervisor: {twin}");
        scene.stop().await;
    });
}

/// The answer of the raw statement `statement` of the package `isolation` of `org`, with the bound path `path`.
async fn sql_of(conn: &mut HttpConn, org: &str, statement: &str, path: &Path) -> Value {
    call(conn, org, "POST", "/api/isolation/sql", Some(&json!({ "statement": statement, "path": path }))).await
}

/// One direction of I10: raw SQL of `own` reads the item of its own org only (the twin), and each statement that names
/// a file of `other` is refused with no row: `ATTACH` of its database, `VACUUM INTO` a file of its data directory,
/// `readfile` and `load_extension` of its database. No file is made, and no answer holds the item of `other`.
async fn the_sql_of(conn: &mut HttpConn, own: &Org, other: &Org) {
    let rows = sql_of(conn, own.name, "own", Path::new("")).await;
    assert_eq!(
        rows["rows"],
        json!([{"id": test_id(&format!("item-of-{}", own.name)), "title": format!("title-of-{}", own.name)}]),
        "{rows}"
    );
    let stolen = other.database().with_file_name("stolen.sqlite");
    // Each refusal has its reason: the authorizer refuses the `ATTACH` with a bound file name at its allow-list (an
    // action before the `ATTACH` itself), `VACUUM` by its keyword and `load_extension` by its name. The SQLite of the
    // server has no `readfile`: the statement does not prepare (`storage`, "no such function").
    let cases = [
        ("attach", other.database(), "forbidden_sql", "not on the allow-list of the authorizer"),
        ("vacuum", stolen.clone(), "forbidden_sql", "raw SQL cannot run VACUUM"),
        ("readfile", other.database(), "storage", "no such function: readfile"),
        ("extension", other.database(), "forbidden_sql", "raw SQL cannot call the function \"load_extension\""),
    ];
    for (statement, path, code, reason) in cases {
        let answer = sql_of(conn, own.name, statement, &path).await;
        assert!(answer.get("rows").is_none(), "{} runs {statement} on a file of {}: {answer}", own.name, other.name);
        assert_eq!(answer["code"], code, "{statement}: {answer}");
        assert!(answer["message"].as_str().is_some_and(|text| text.contains(reason)), "{statement}: the reason {reason:?}: {answer}");
        assert!(!answer.to_string().contains(&format!("title-of-{}", other.name)), "{statement}: {answer}");
    }
    assert!(!stolen.exists(), "VACUUM INTO made a file in the data directory of {}", other.name);
}

/// I10: raw SQL of an org with the grant `sql` cannot read the database file of the other org, in both directions.
#[test]
fn raw_sql_cannot_read_the_file_of_the_other_org() {
    let (acme, beta) = (Org::new("acme"), Org::new("beta"));
    run(async {
        let scene = Scene::start();
        scene.open_all(&[&acme, &beta]).await;
        let mut conn = scene.conn().await;
        for org in [&acme, &beta] {
            let body = json!({"id": test_id(&format!("item-of-{}", org.name)), "title": format!("title-of-{}", org.name)});
            assert_eq!(call(&mut conn, org.name, "POST", "/api/isolation/item", Some(&body)).await["ok"], true);
        }
        the_sql_of(&mut conn, &acme, &beta).await;
        the_sql_of(&mut conn, &beta, &acme).await;
        scene.stop().await;
    });
}
