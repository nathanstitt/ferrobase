//! The HTTP front (plan 9-2, Task 7: F1-F19; rulings 12, 13, 14, R-7-1, R-7-2; checklist 10-14, 19-21, 26, 28, 29).
//!
//! The front runs in the test's process over the `Lifecycle` of `Privileged::Direct`, on a `TestClock`. Each shard is a
//! fake `ferrobase` (a shell script that writes the ready line and lives); after its ready line the hook of
//! `Shards::on_ready` binds a `FakeShard` on its three socket paths. The HTTP socket of the fake echoes each request
//! (its line, its headers, its body, its trailers) and accepts an upgrade, whose bytes it echoes (the frames of a
//! WebSocket are bytes to the front: the test sends bytes and reads them back). A client is a raw TCP connection to the
//! front on loopback (port 0), or an in-memory stream given to `Front::connection` with a peer address that the test
//! picks (a peer that is not loopback, with no network).
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. The waits of 3 s, 30 s and 20 s
//! run on the test clock. The head and idle limits of F17 run on tokio's clock, which F17 pauses. Each refusal has a
//! twin that passes.
use std::{
    net::SocketAddr,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ferrobase_data::Clock as _;
use ferrobase_router::{
    builds::{Builds, build_stamp},
    front::{Front, NOT_FOUND_PAGE, body::Inbound, caps::Caps, pages::STARTING_PAGE},
    lifecycle::{Lifecycle, RouteState},
    org_files::OrgFiles,
    place::Placement,
    privileged::{Direct, Privileged, sha256_file},
    root::Root,
    settings::{PrivMode, RouterSettings},
    store::{NewOrg, OrgStatus, Store},
    supervise::{ShardHandle, Shards},
    test_support::{FakeShard, HttpScript, SmtpScript},
};
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::Timer,
};
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    net::TcpStream,
    sync::{Semaphore, watch},
};

use crate::common::{fake_bin, private_dir, unlock_tree};

/// The hash of the binary in the shard key of the tests.
const BINARY: [u8; 32] = [9; 32];

/// The fake `ferrobase shard`: it writes the ready line that names the three socket paths of its arguments and lives.
const FAKE: &str = r#"if [ "$1" = shard ]; then
    printf '{"event":"ready","configSocket":"%s","httpSocket":"%s","listenSocket":"%s"}\n' "$3" "$5" "$7"
    exec sleep 300
fi
exit 1"#;

/// Ten MiB: the size of the upload and of the download of F7.
const TEN_MIB: usize = 10 * 1024 * 1024;

/// A started shard and the fake that serves its sockets.
pub(crate) struct Attached {
    pub(crate) handle: ShardHandle,
    pub(crate) fake: FakeShard,
}

/// The lifecycle of a test, with its root, clock and fake shards. `tests/tls.rs` uses it too.
pub(crate) struct World {
    _parent: tempfile::TempDir,
    pub(crate) root: PathBuf,
    bin: PathBuf,
    app: PathBuf,
    pub(crate) clock: TestClock,
    pub(crate) timer: Arc<dyn Timer>,
    pub(crate) settings: Arc<RouterSettings>,
    pub(crate) store: Store,
    pub(crate) lifecycle: Lifecycle,
    pub(crate) open_gate: Arc<Mutex<Option<Arc<Semaphore>>>>,
    /// The script of the small SMTP server of each fake shard that starts after a change (plan 9-3, Task 8).
    pub(crate) smtp: Arc<Mutex<SmtpScript>>,
    attached: Arc<Mutex<Vec<Arc<Attached>>>>,
    count: watch::Receiver<usize>,
}

impl Drop for World {
    fn drop(&mut self) {
        unlock_tree(&self.root.join("builds"));
    }
}

/// The text of `router.toml` of the tests: `router` and `http` are more lines of `[router]` and `[router.http]`.
fn settings_text(bin: &Path, app: &Path, router: &str, http: &str) -> String {
    format!(
        "[router]\nbaseDomain = \"example.test\"\npublicScheme = \"http\"\npublicPort = 8080\nferrobaseBin = \"{}\"\n{router}\n\n\
         [router.http]\nbind = \"127.0.0.1:0\"\n{http}\n\n[apps]\none = \"{}\"\n\n\
         [plans.shared]\nshared = true\n\n[shards]\ncap = 4\n",
        bin.display(),
        app.display(),
    )
}

/// A build key of the tests: `<64 hex of n>-<16 hex of n>`.
fn key_for(n: u8) -> String {
    format!("{n:064x}-{n:016x}")
}

impl World {
    pub(crate) async fn start() -> World {
        let parent = private_dir();
        let root = parent.path().join("root");
        let app = parent.path().join("app");
        std::fs::create_dir(&app).unwrap();
        let bin = fake_bin(parent.path(), "ferrobase", FAKE);
        let clock = TestClock::at(1_000_000);
        let timer: Arc<dyn Timer> = Arc::new(clock.clone());
        let text = settings_text(&bin, &app, "", "");
        let settings = Arc::new(RouterSettings::parse(root.clone(), &text).unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        for (path, body) in [(root.join("router.toml"), text.as_str()), (root.join("operator.env"), "FERROBASE_TEST_VALUE=1\n")] {
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        Root::check(&root, PrivMode::Direct).unwrap();
        let privileged = Arc::new(Privileged::Direct(Direct::with(&root, &bin, None, Arc::clone(&timer)).unwrap()));
        let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer)).unwrap();
        let store = Store::open_file(&parent.path().join("router.sqlite")).unwrap();
        let builds =
            Builds::start(Arc::clone(&settings), Arc::clone(&privileged), shards.clone(), store.clone(), Arc::clone(&timer)).await.unwrap();
        let placement = Placement::new(&settings, shards.clone(), BINARY, Arc::clone(&timer));
        let lifecycle =
            Lifecycle::new(Arc::clone(&settings), store.clone(), placement, builds, privileged, shards.clone(), Arc::clone(&timer));
        let open_gate: Arc<Mutex<Option<Arc<Semaphore>>>> = Arc::new(Mutex::new(None));
        let smtp: Arc<Mutex<SmtpScript>> = Arc::new(Mutex::new(SmtpScript::default()));
        let attached = Arc::new(Mutex::new(Vec::new()));
        let (counter, count) = watch::channel(0usize);
        {
            let (open_gate, attached, timer) = (Arc::clone(&open_gate), Arc::clone(&attached), Arc::clone(&timer));
            let smtp = Arc::clone(&smtp);
            shards.on_ready(Arc::new(move |handle: &ShardHandle| {
                let fake = FakeShard::bind(&handle.config, &handle.http, &handle.listen, Arc::clone(&timer)).unwrap();
                fake.state().open_gate = open_gate.lock().unwrap_or_else(PoisonError::into_inner).clone();
                fake.state().smtp = smtp.lock().unwrap_or_else(PoisonError::into_inner).clone();
                let mut attached = attached.lock().unwrap_or_else(PoisonError::into_inner);
                attached.push(Arc::new(Attached { handle: handle.clone(), fake }));
                counter.send_replace(attached.len());
            }));
        }
        World { _parent: parent, root, bin, app, clock, timer, settings, store, lifecycle, open_gate, smtp, attached, count }
    }

    /// Makes the org `slug` of the plan `shared`, `active`, with a valid build.
    pub(crate) async fn ready(&self, slug: &str, n: u8) {
        self.add(slug, false).await;
        self.store.set_status(slug, OrgStatus::Active).await.unwrap();
        let row = self.store.org_by_slug(slug).await.unwrap().unwrap();
        let hash = OrgFiles::hash(&row, &self.settings.plans["shared"], &self.settings).unwrap();
        let stamp = build_stamp(&hash, &sha256_file(&self.settings.ferrobase_bin).unwrap());
        self.store.set_build(slug, &key_for(n), &stamp).await.unwrap();
    }

    /// Makes the org row `slug` (`provisioning`).
    async fn add(&self, slug: &str, hidden: bool) {
        let new = NewOrg { slug: slug.into(), plan: "shared".into(), app: "one".into(), hidden };
        self.store.create_org(new, self.clock.now_ms()).await.unwrap();
    }

    /// The `i`th shard that started (from 0), after it started.
    pub(crate) async fn shard(&self, i: usize) -> Arc<Attached> {
        let mut count = self.count.clone();
        tokio::time::timeout(HANG_GUARD, count.wait_for(|count| *count > i)).await.expect("the shard started").unwrap();
        Arc::clone(&self.attached.lock().unwrap_or_else(PoisonError::into_inner)[i])
    }

    /// The count of shards that started.
    pub(crate) fn started(&self) -> usize {
        self.attached.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// The settings with more lines of `[router]` and `[router.http]`.
    pub(crate) fn settings_with(&self, router: &str, http: &str) -> Result<RouterSettings, ferrobase_router::settings::SettingsError> {
        RouterSettings::parse(self.root.clone(), &settings_text(&self.bin, &self.app, router, http))
    }

    /// A front with more lines of `[router]` and `[router.http]`, served on a loopback port.
    async fn front(&self, router: &str, http: &str) -> Served {
        let settings = Arc::new(self.settings_with(router, http).unwrap());
        let front = Front::new(self.lifecycle.clone(), settings, Arc::clone(&self.timer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let serving = front.clone();
        let task = ferrobase_spawn::spawn(async move { serving.serve(listener).await });
        Served { front, address, task }
    }
}

/// A front that serves a loopback port; the drop stops its accept.
struct Served {
    front: Front,
    address: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// An answer of the front, read from its bytes.
#[derive(Debug)]
pub(crate) struct Answer {
    raw: Vec<u8>,
    pub(crate) status: u16,
    headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Answer {
    /// Parses one answer (`Connection: close`, so the body is the rest, or chunked).
    pub(crate) fn parse(raw: Vec<u8>) -> Answer {
        let end = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("no head in {:?}", String::from_utf8_lossy(&raw)));
        let head = String::from_utf8(raw[..end].to_vec()).unwrap();
        let mut lines = head.split("\r\n");
        let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
        let headers: Vec<(String, String)> = lines
            .map(|line| {
                let (name, value) = line.split_once(':').unwrap();
                (name.trim().to_ascii_lowercase(), value.trim().to_string())
            })
            .collect();
        let rest = raw[end + 4..].to_vec();
        let chunked = headers.iter().any(|(name, value)| name == "transfer-encoding" && value.contains("chunked"));
        let body = if chunked { dechunk(&rest) } else { rest };
        Answer { raw, status, headers, body }
    }

    /// The values of the header `name`.
    pub(crate) fn header(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(one, _)| one == name).map(|(_, value)| value.as_str()).collect()
    }

    /// The raw bytes with the `Date` line removed: hyper adds the time of the answer, which is the same information
    /// for each answer.
    fn without_date(&self) -> Vec<u8> {
        let text = String::from_utf8_lossy(&self.raw).into_owned();
        text.split("\r\n").filter(|line| !line.to_ascii_lowercase().starts_with("date:")).collect::<Vec<_>>().join("\r\n").into_bytes()
    }

    /// The echo of the fake shard.
    pub(crate) fn echo(&self) -> Echo {
        assert_eq!(self.status, 200, "an echo: {}", String::from_utf8_lossy(&self.raw));
        let value: Value = serde_json::from_slice(&self.body).unwrap();
        let pairs = |value: &Value| -> Vec<(String, String)> {
            value
                .as_array()
                .unwrap()
                .iter()
                .map(|pair| (pair[0].as_str().unwrap().to_string(), pair[1].as_str().unwrap().to_string()))
                .collect()
        };
        Echo {
            line: value["line"].as_str().unwrap().to_string(),
            headers: pairs(&value["headers"]),
            body: value["body"].as_str().unwrap().to_string(),
            trailers: pairs(&value["trailers"]),
        }
    }

    /// The code of a JSON error answer; an empty text for another body.
    pub(crate) fn code(&self) -> String {
        let value: Value = serde_json::from_slice(&self.body).unwrap_or_default();
        value["error"]["code"].as_str().unwrap_or_default().to_string()
    }
}

/// The body of a chunked answer.
fn dechunk(mut bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let Some(line_end) = bytes.windows(2).position(|window| window == b"\r\n") else { return body };
        let size = usize::from_str_radix(String::from_utf8_lossy(&bytes[..line_end]).trim(), 16).unwrap();
        if size == 0 {
            return body;
        }
        let start = line_end + 2;
        body.extend_from_slice(&bytes[start..start + size]);
        bytes = &bytes[start + size + 2..];
    }
}

/// What the fake shard saw of one request.
#[derive(Debug)]
pub(crate) struct Echo {
    line: String,
    headers: Vec<(String, String)>,
    body: String,
    trailers: Vec<(String, String)>,
}

impl Echo {
    /// The values of the header `name` (the names are in lower case).
    pub(crate) fn values(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(one, _)| one == name).map(|(_, value)| value.as_str()).collect()
    }
}

/// Writes `request` on `stream` and reads to the end of the connection.
pub(crate) async fn exchange_on(mut stream: impl AsyncRead + AsyncWrite + Unpin, request: &[u8]) -> Vec<u8> {
    tokio::time::timeout(HANG_GUARD, async {
        stream.write_all(request).await.unwrap();
        let mut raw = Vec::new();
        // A connection that the front cut ends with an error: the bytes so far are the answer.
        let _ = stream.read_to_end(&mut raw).await;
        raw
    })
    .await
    .expect("the answer ended")
}

/// Sends `request` to the front at `address` over TCP and gives the answer.
async fn exchange(address: SocketAddr, request: &[u8]) -> Answer {
    Answer::parse(exchange_on(TcpStream::connect(address).await.unwrap(), request).await)
}

/// Sends `request` to `front` from the peer `peer` over an in-memory stream and gives the answer.
async fn exchange_as(front: &Front, peer: &str, request: &[u8]) -> Answer {
    let (client, server) = tokio::io::duplex(1 << 16);
    ferrobase_spawn::spawn(front.clone().connection(server, peer.parse().unwrap()));
    Answer::parse(exchange_on(client, request).await)
}

/// A GET of `path` on the host `host`, with the more header lines `more` (each ends with `\r\n`).
pub(crate) fn get(host: &str, path: &str, more: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{more}Connection: close\r\n\r\n").into_bytes()
}

/// Waits for `future` with the hang guard.
pub(crate) async fn guarded<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the wait ended")
}

/// Reads a head (to its empty line) from `stream`.
async fn read_head(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let count = guarded(stream.read(&mut byte)).await.unwrap();
        assert_ne!(count, 0, "the connection ended in the head: {}", String::from_utf8_lossy(&head));
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}

/// Reads exactly `n` bytes from `stream`.
async fn read_exact(stream: &mut (impl AsyncRead + Unpin), n: usize) -> Vec<u8> {
    let mut bytes = vec![0_u8; n];
    guarded(stream.read_exact(&mut bytes)).await.unwrap();
    bytes
}

/// True when `stream` ends (EOF or an error) with no more bytes.
async fn ends(stream: &mut (impl AsyncRead + Unpin)) -> bool {
    let mut byte = [0_u8; 1];
    matches!(guarded(stream.read(&mut byte)).await, Ok(0) | Err(_))
}

// ---------------------------------------------------------------------------------------------------------------------

/// F1: `a.<base>` reaches org `a` with one `Ferrobase-Org: a`; the answer headers `Ferrobase-Org` and the hop-by-hop
/// ones (`Connection`, the name that it lists, `Keep-Alive`) of the shard do not reach the client; the others do.
#[tokio::test]
async fn f1_a_host_reaches_its_org_with_one_org_header() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    let answer = exchange(served.address, &get("a.example.test", "/x?y=1", "")).await;
    let echo = answer.echo();
    assert_eq!(echo.line, "GET /x?y=1 HTTP/1.1");
    assert_eq!(echo.values("ferrobase-org"), ["a"]);
    assert_eq!(answer.header("x-app"), ["kept"], "the other answer headers pass");
    for name in ["ferrobase-org", "x-hop", "keep-alive"] {
        assert!(answer.header(name).is_empty(), "the answer header {name} does not reach the client: {:?}", answer.headers);
    }
    assert!(!answer.header("connection").iter().any(|value| value.contains("x-hop")), "{:?}", answer.headers);
}

/// F2: a host outside the base domain (also an IP address) is 421; the twin in the base domain passes.
#[tokio::test]
async fn f2_a_foreign_host_is_421() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    for host in ["a.other.test", "example.test.evil", "127.0.0.1", "[::1]:80"] {
        let answer = exchange(served.address, &get(host, "/", "")).await;
        assert_eq!((answer.status, answer.code()), (421, "unknown_host".to_string()), "host {host}");
    }
    assert_eq!(world.started(), 0, "a foreign host opens nothing");
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200, "the twin passes");
}

/// F3: client copies of `Ferrobase-Org` in any case, two of them, in a trailer, and named in `Connection:` never reach
/// the shard; the router's own header is there, once; a name that `Connection` lists goes; no trailer passes.
#[tokio::test]
async fn f3_client_copies_of_the_org_header_never_reach_the_shard() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    let request = b"POST /f3 HTTP/1.1\r\nHost: a.example.test\r\nFerrobase-Org: b\r\nferrobase-org: c\r\nFERROBASE-ORG: d\r\n\
Connection: ferrobase-org, x-drop\r\nConnection: close\r\nX-Drop: 1\r\nX-Keep: 1\r\nTrailer: Ferrobase-Org, X-Trailer\r\n\
Transfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\nFerrobase-Org: e\r\nX-Trailer: 1\r\n\r\n";
    let echo = exchange(served.address, request).await.echo();
    assert_eq!(echo.values("ferrobase-org"), ["a"], "the router's own header, once: {:?}", echo.headers);
    assert!(echo.values("x-drop").is_empty(), "a name that Connection lists goes");
    assert_eq!(echo.values("x-keep"), ["1"], "the twin: a header that Connection does not list passes");
    assert_eq!(echo.trailers, Vec::<(String, String)>::new(), "no trailer reaches the shard");
    assert!(echo.values("trailer").is_empty() && echo.values("connection").is_empty());
    assert_eq!(echo.body, "hello");
}

/// F4: an unknown, a suspended, an archived, a purging, a reserved and a hidden slug give byte-equal answers (the one
/// 404, with no reason), and none of them opens; the twin, an active org, opens.
#[tokio::test]
async fn f4_each_slug_that_is_not_served_gets_the_same_404() {
    let world = World::start().await;
    for (slug, status, hidden) in [
        ("sus", OrgStatus::Suspended, false),
        ("arc", OrgStatus::Archived, false),
        ("pur", OrgStatus::Purging, false),
        ("hid", OrgStatus::Active, true),
    ] {
        world.add(slug, hidden).await;
        world.store.set_status(slug, status).await.unwrap();
    }
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    let mut answers = Vec::new();
    for slug in ["nobody", "sus", "arc", "pur", "mail", "archived-x", "hid"] {
        let answer = exchange(served.address, &get(&format!("{slug}.example.test"), "/", "")).await;
        assert_eq!(answer.status, 404, "{slug}");
        assert_eq!(answer.body, NOT_FOUND_PAGE, "{slug}");
        answers.push((slug, answer.without_date()));
    }
    for (slug, bytes) in &answers {
        assert_eq!(bytes, &answers[0].1, "the answer of {slug} is the answer of {}", answers[0].0);
    }
    assert_eq!(world.started(), 0, "no slug of these opens");
    for slug in ["sus", "arc", "pur", "hid"] {
        assert!(matches!(world.lifecycle.route_state(slug), RouteState::Closed), "{slug}");
    }
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200, "the twin opens");
    assert_eq!(world.started(), 1);
}

/// F5: `X-Forwarded-For` is exactly one address: the peer, or, from a trusted proxy, the right-most address past it;
/// each client copy of `X-Forwarded-*` and of `Forwarded` goes; the router sets its own proto and host.
#[tokio::test]
async fn f5_x_forwarded_for_is_one_address() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let more = "X-Forwarded-For: 1.2.3.4\r\nForwarded: for=1.2.3.4\r\nX-Forwarded-Proto: https\r\nX-Forwarded-Host: evil.test\r\n\
X-Forwarded-Port: 1\r\nX-Forwarded-Prefix: /evil\r\n";
    let direct = world.front("", "").await;
    let echo = exchange(direct.address, &get("a.example.test", "/", more)).await.echo();
    assert_eq!(echo.values("x-forwarded-for"), ["127.0.0.1"], "loopback is not a trusted proxy: the peer");
    assert_eq!(echo.values("x-forwarded-proto"), ["http"]);
    assert_eq!(echo.values("x-forwarded-host"), ["a.example.test"]);
    for name in ["forwarded", "x-forwarded-port", "x-forwarded-prefix"] {
        assert!(echo.values(name).is_empty(), "{name}: {:?}", echo.headers);
    }
    let proxied = world.front("", "trustedProxy = [\"127.0.0.0/8\"]").await;
    let chain = "X-Forwarded-For: 192.0.2.1, 198.51.100.9\r\nX-Forwarded-For: 203.0.113.7, 127.0.0.5\r\n";
    let echo = exchange(proxied.address, &get("a.example.test", "/", chain)).await.echo();
    assert_eq!(echo.values("x-forwarded-for"), ["203.0.113.7"], "the right-most address past the trusted proxies");
    let echo = exchange(proxied.address, &get("a.example.test", "/", "X-Forwarded-For: not-an-address, 203.0.113.8\r\n")).await.echo();
    assert_eq!(echo.values("x-forwarded-for"), ["203.0.113.8"]);
}

/// Opens an upgraded socket of org `a` on the front at `address`, and reads the 101.
async fn upgraded(address: SocketAddr) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = b"GET /sync HTTP/1.1\r\nHost: a.example.test\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
    stream.write_all(request).await.unwrap();
    let head = read_head(&mut stream).await.to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 101"), "{head}");
    assert!(head.contains("upgrade: websocket") && !head.contains("ferrobase-org"), "{head}");
    stream
}

/// F6: a WebSocket upgrade passes frames both ways; when the shard ends, the client ends; when the client ends, the
/// shard ends; the stop of the front ends a joined socket.
#[tokio::test]
async fn f6_an_upgrade_is_joined_both_ways() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    let mut first = upgraded(served.address).await;
    first.write_all(b"frame-one").await.unwrap();
    assert_eq!(read_exact(&mut first, 9).await, b"frame-one");
    first.write_all(b"bye").await.unwrap();
    assert_eq!(read_exact(&mut first, 3).await, b"bye");
    assert!(ends(&mut first).await, "the shard ended the socket: the client side ends");

    let fake = &world.shard(0).await.fake;
    let mut second = upgraded(served.address).await;
    second.write_all(b"frame-two").await.unwrap();
    assert_eq!(read_exact(&mut second, 9).await, b"frame-two");
    second.shutdown().await.unwrap();
    guarded(fake.sockets_ended(1)).await;
    assert!(ends(&mut second).await);

    let mut third = upgraded(served.address).await;
    third.write_all(b"frame-3").await.unwrap();
    assert_eq!(read_exact(&mut third, 7).await, b"frame-3");
    served.front.stop();
    assert!(ends(&mut third).await, "the stop ends a joined socket");
    guarded(fake.sockets_ended(2)).await;
}

/// F7: a 10 MiB upload and a 10 MiB download stream: the shard reads the first upload byte before the client sends the
/// last, and the client reads the first download bytes before the shard sends the rest.
#[tokio::test]
async fn f7_bodies_stream_with_no_buffer() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200);
    let fake = &world.shard(0).await.fake;

    let mut upload = TcpStream::connect(served.address).await.unwrap();
    let head = format!("POST /upload HTTP/1.1\r\nHost: a.example.test\r\nContent-Length: {TEN_MIB}\r\nConnection: close\r\n\r\n");
    upload.write_all(head.as_bytes()).await.unwrap();
    let chunk = vec![b'u'; 64 * 1024];
    for _ in 0..(TEN_MIB / chunk.len() - 1) {
        guarded(upload.write_all(&chunk)).await.unwrap();
    }
    guarded(fake.uploads_started(1)).await;
    upload.write_all(&chunk).await.unwrap();
    let answer = Answer::parse(exchange_on(upload, b"").await);
    assert_eq!((answer.status, String::from_utf8(answer.body).unwrap()), (200, TEN_MIB.to_string()));

    let gate = Arc::new(Semaphore::new(0));
    fake.state().download_gate = Some(Arc::clone(&gate));
    let mut download = TcpStream::connect(served.address).await.unwrap();
    download.write_all(&get("a.example.test", &format!("/download?bytes={TEN_MIB}"), "")).await.unwrap();
    let head = read_head(&mut download).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(read_exact(&mut download, 1024).await, vec![b'd'; 1024], "the first bytes come before the rest is sent");
    gate.add_permits(1);
    let mut rest = Vec::new();
    guarded(download.read_to_end(&mut rest)).await.unwrap();
    assert_eq!(rest.len() + 1024, TEN_MIB);
}

/// Sends `request` on its own task, and gives the task of its answer.
fn spawn_exchange(address: SocketAddr, request: Vec<u8>) -> tokio::task::JoinHandle<Answer> {
    ferrobase_spawn::spawn(async move { exchange(address, &request).await })
}

/// F8: a browser request that waits for the open gets the starting page after 3 s of the test clock (twin: at 2.999 s
/// it still waits, and gets the org); any other request gets 503 after 30 s (twin: at 29.999 s it still waits).
#[tokio::test]
async fn f8_a_request_that_waits_gets_the_starting_page_or_503() {
    let world = World::start().await;
    world.ready("a", 1).await;
    world.ready("b", 2).await;
    let gate = Arc::new(Semaphore::new(0));
    *world.open_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let served = world.front("", "").await;
    let html = "Accept: text/html,application/xhtml+xml\r\n";

    let browser = spawn_exchange(served.address, get("a.example.test", "/", html));
    guarded(world.lifecycle.waiting("a", 1)).await;
    // The shard is ready and the open waits at the gate: the moves of the clock reach only the waits of the front.
    guarded(world.shard(0).await.fake.opens_came(1)).await;
    world.clock.advance(Duration::from_secs(3));
    let answer = guarded(browser).await.unwrap();
    assert_eq!(answer.status, 503);
    assert_eq!(answer.body, STARTING_PAGE);
    assert_eq!((answer.header("retry-after"), answer.header("refresh")), (vec!["2"], vec!["2"]));

    let api = spawn_exchange(served.address, get("a.example.test", "/", "Accept: application/json\r\n"));
    guarded(world.lifecycle.waiting("a", 1)).await;
    world.clock.advance(Duration::from_secs(30));
    let answer = guarded(api).await.unwrap();
    assert_eq!((answer.status, answer.code(), answer.header("retry-after")), (503, "unavailable".to_string(), vec!["2"]));

    // The twins. The open of `a` waits at the gate; one permit lets it open.
    let browser = spawn_exchange(served.address, get("a.example.test", "/", html));
    guarded(world.lifecycle.waiting("a", 1)).await;
    world.clock.advance(Duration::from_millis(2_999));
    gate.add_permits(1);
    assert_eq!(guarded(browser).await.unwrap().status, 200, "at 2.999 s a browser request still waits");

    let api = spawn_exchange(served.address, get("b.example.test", "/", ""));
    guarded(world.lifecycle.waiting("b", 1)).await;
    world.clock.advance(Duration::from_millis(29_999));
    gate.add_permits(1);
    assert_eq!(guarded(api).await.unwrap().status, 200, "at 29.999 s another request still waits");
}

/// F9: `www` redirects to the apex with 308 (path and query kept); the apex follows `router.apexRedirect` (307), and
/// with no redirect it gets its fixed page.
#[tokio::test]
async fn f9_www_and_the_apex() {
    let world = World::start().await;
    let served = world.front("", "").await;
    let answer = exchange(served.address, &get("www.example.test", "/p?q=1", "")).await;
    assert_eq!((answer.status, answer.header("location")), (308, vec!["http://example.test:8080/p?q=1"]));
    let answer = exchange(served.address, &get("example.test", "/", "")).await;
    assert_eq!((answer.status, answer.body.as_slice()), (200, ferrobase_router::front::pages::APEX_PAGE));
    let redirected = world.front("apexRedirect = \"https://www.example.org/\"", "").await;
    let answer = exchange(redirected.address, &get("Example.Test.", "/x", "")).await;
    assert_eq!((answer.status, answer.header("location")), (307, vec!["https://www.example.org/"]));
    assert_eq!(world.started(), 0);
}

/// The error body of a shard with `code`.
fn shard_error(code: &str) -> String {
    format!("{{\"error\":{{\"code\":\"{code}\",\"message\":\"of the fake shard\"}}}}")
}

/// F10: a 421 `misdirected` or a 503 `closing` that the shard marks as its own (ruling R-7-1) with no request body makes
/// one more lookup (the second send gets the echo), and only one: two in a row give 503. A body that the shard did not
/// read and that the client did not send yet goes with the second send. With a body that the shard read, the answer is
/// 503 `Retry-After: 2` and nothing is sent again. An app's own 421 and 503 pass on with no retry, also one with the
/// code `misdirected` and no mark; the mark never reaches the client.
#[tokio::test]
async fn f10_a_misdirected_answer_makes_one_more_lookup() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200);
    let fake = &world.shard(0).await.fake;
    let script = |status: u16, body: String, read_body: bool, shard_answer: bool| HttpScript { status, body, read_body, shard_answer };
    let count = || fake.state().http_requests.len();

    for (status, code) in [(421, "misdirected"), (503, "closing")] {
        let before = count();
        fake.state().http_next.push_back(script(status, shard_error(code), false, true));
        let echo = exchange(served.address, &get("a.example.test", "/again", "")).await.echo();
        assert_eq!(echo.line, "GET /again HTTP/1.1", "{code}");
        assert_eq!(count(), before + 2, "{code}: one more send");
    }

    let before = count();
    for _ in 0..2 {
        fake.state().http_next.push_back(script(421, shard_error("misdirected"), false, true));
    }
    let answer = exchange(served.address, &get("a.example.test", "/twice", "")).await;
    assert_eq!((answer.status, answer.code(), answer.header("retry-after")), (503, "unavailable".to_string(), vec!["2"]));
    assert_eq!(count(), before + 2, "one more lookup only");

    let before = count();
    fake.state().http_next.push_back(script(421, shard_error("misdirected"), false, true));
    let mut late = TcpStream::connect(served.address).await.unwrap();
    late.write_all(b"POST /late HTTP/1.1\r\nHost: a.example.test\r\nContent-Length: 5\r\nConnection: close\r\n\r\n").await.unwrap();
    guarded(fake.http_requests_came(before + 2)).await;
    late.write_all(b"hello").await.unwrap();
    let echo = Answer::parse(exchange_on(late, b"").await).echo();
    assert_eq!((echo.line.as_str(), echo.body.as_str()), ("POST /late HTTP/1.1", "hello"), "the body goes with the second send");
    assert_eq!(count(), before + 2);

    let before = count();
    fake.state().http_next.push_back(script(421, shard_error("misdirected"), true, true));
    let post = b"POST /body HTTP/1.1\r\nHost: a.example.test\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
    let answer = exchange(served.address, post).await;
    assert_eq!((answer.status, answer.header("retry-after")), (503, vec!["2"]));
    assert_eq!(count(), before + 1, "a body that was read is not sent again");

    for (status, body, marked) in [
        (421, shard_error("misdirected"), false),
        (503, shard_error("closing"), false),
        (421, shard_error("app_own"), true),
        (503, "busy".to_string(), false),
        (421, "x".repeat(5000), true),
    ] {
        let before = count();
        fake.state().http_next.push_back(script(status, body.clone(), false, marked));
        let answer = exchange(served.address, &get("a.example.test", "/", "")).await;
        assert!(answer.header("ferrobase-shard-answer").is_empty(), "the mark does not reach the client: {:?}", answer.headers);
        assert_eq!((answer.status, answer.body), (status, body.into_bytes()), "an app's own answer passes on");
        assert_eq!(count(), before + 1, "no retry");
    }
}

/// F11: a peer that is not loopback and not a trusted proxy gets 403 `insecure_transport` before any lookup (also with
/// a bad host); the twins, loopback and a trusted peer, pass. A trusted range that holds each address is a start error.
#[tokio::test]
async fn f11_a_peer_that_is_not_trusted_gets_403() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let plain = world.front("", "").await;
    for host in ["a.example.test", "bad_host"] {
        let answer = exchange_as(&plain.front, "192.0.2.9:40000", &get(host, "/", "")).await;
        assert_eq!((answer.status, answer.code()), (403, "insecure_transport".to_string()), "{host}");
    }
    assert_eq!(world.started(), 0, "no lookup and no open");
    assert!(matches!(world.lifecycle.route_state("a"), RouteState::Closed));
    let answer = exchange_as(&plain.front, "[::ffff:192.0.2.9]:40000", &get("a.example.test", "/", "")).await;
    assert_eq!(answer.status, 403, "a mapped address is the IPv4 peer");

    let trusted = world.front("", "trustedProxy = [\"192.0.2.0/24\"]").await;
    let echo = exchange_as(&trusted.front, "192.0.2.9:40000", &get("a.example.test", "/", "")).await.echo();
    assert_eq!(echo.values("x-forwarded-for"), ["192.0.2.9"]);
    let echo = exchange_as(&plain.front, "127.0.0.1:40000", &get("a.example.test", "/", "")).await.echo();
    assert_eq!(echo.values("ferrobase-org"), ["a"]);

    // Ruling R-7-2: a range shorter than /8 (IPv4) or /16 (IPv6) is a start error, so a list cannot hold each address
    // in two halves.
    for list in
        ["\"0.0.0.0/0\"", "\"::/0\"", "\"0.0.0.0/1\", \"128.0.0.0/1\"", "\"::/1\", \"8000::/1\"", "\"10.0.0.0/7\"", "\"2001:db8::/15\""]
    {
        assert!(world.settings_with("", &format!("trustedProxy = [{list}]")).is_err(), "{list}");
    }
    assert!(world.settings_with("", "trustedProxy = [\"10.0.0.0/8\", \"2001:db8::/16\"]").is_ok(), "the twin: /8 and /16");
}

/// F12: two `Host` headers, none, a bad one, and an absolute URI whose authority differs from `Host` are 400 and reach
/// no shard; a port, a last dot and upper case are made normal (twin: `A.Example.Test.:80` reaches `a`).
#[tokio::test]
async fn f12_the_host_is_one_valid_host() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    let echo = exchange(served.address, &get("A.Example.Test.:80", "/", "")).await.echo();
    assert_eq!(echo.values("ferrobase-org"), ["a"]);
    let echo =
        exchange(served.address, b"GET http://a.example.test:80/abs?q HTTP/1.1\r\nHost: a.example.test\r\nConnection: close\r\n\r\n")
            .await
            .echo();
    assert_eq!(echo.line, "GET /abs?q HTTP/1.1", "an absolute URI that names the host passes in origin form");
    let fake = &world.shard(0).await.fake;
    let before = fake.state().http_requests.len();
    let bad: [&[u8]; 8] = [
        b"GET / HTTP/1.1\r\nHost: x-.example.test\r\nConnection: close\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost: a.example.test\r\nHost: a.example.test\r\nConnection: close\r\n\r\n",
        b"GET / HTTP/1.1\r\nConnection: close\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost: a_b.example.test\r\nConnection: close\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost: a.example.test:99999\r\nConnection: close\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost: a..example.test\r\nConnection: close\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost: \r\nConnection: close\r\n\r\n",
        b"GET http://b.example.test/ HTTP/1.1\r\nHost: a.example.test\r\nConnection: close\r\n\r\n",
    ];
    for request in bad {
        let answer = exchange(served.address, request).await;
        assert_eq!(answer.status, 400, "{}", String::from_utf8_lossy(request));
    }
    assert_eq!(fake.state().http_requests.len(), before, "no bad host reaches the shard");
}

/// F13: a connection that the shard closed in the middle of an answer is not used again, and the next request of
/// another org on the same shard gets its own answer.
#[tokio::test]
async fn f13_a_cut_connection_is_not_used_again() {
    let world = World::start().await;
    world.ready("a", 1).await;
    world.ready("b", 2).await;
    let served = world.front("", "").await;
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200);
    assert_eq!(exchange(served.address, &get("b.example.test", "/", "")).await.status, 200);
    let fake = &world.shard(0).await.fake;
    let (accepts, _) = fake.http_connections();
    assert_eq!(accepts, 1, "the second request used the pooled connection");
    // The front cuts the client's connection too: hyper may not have sent the head yet, so the client gets no answer or
    // a short one, never a whole one.
    let cut = exchange_on(TcpStream::connect(served.address).await.unwrap(), &get("a.example.test", "/cut", "")).await;
    let body = cut.windows(4).position(|window| window == b"\r\n\r\n").map_or(0, |end| cut.len() - end - 4);
    assert!(body < 100, "the client gets a cut answer: {}", String::from_utf8_lossy(&cut));
    let echo = exchange(served.address, &get("b.example.test", "/next", "")).await.echo();
    assert_eq!((echo.line.as_str(), echo.values("ferrobase-org")), ("GET /next HTTP/1.1", vec!["b"]));
    assert_eq!(fake.http_connections().0, 2, "the cut connection was not used again");
}

/// F13 twin: a connection whose request body was not all sent when the answer ended is not used again. The shard
/// answers before it reads the body; the client sends part of a `Content-Length` body, and the rest only after the
/// request of org `b` started. The request of `b` is served on a new connection.
#[tokio::test]
async fn f13_a_connection_with_a_request_body_in_flight_is_not_used_again() {
    let world = World::start().await;
    world.ready("a", 1).await;
    world.ready("b", 2).await;
    let served = world.front("", "").await;
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200);
    let fake = &world.shard(0).await.fake;
    fake.state().http_next.push_back(HttpScript { status: 200, body: "early".into(), read_body: false, shard_answer: false });
    let mut early = TcpStream::connect(served.address).await.unwrap();
    early.write_all(b"POST /early HTTP/1.1\r\nHost: a.example.test\r\nContent-Length: 100\r\n\r\n0123456789").await.unwrap();
    let head = read_head(&mut early).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(read_exact(&mut early, 5).await, b"early");
    let (accepts, _) = fake.http_connections();
    let next = spawn_exchange(served.address, get("b.example.test", "/next", ""));
    early.write_all(&[b'x'; 90]).await.unwrap();
    let echo = guarded(next).await.unwrap().echo();
    assert_eq!((echo.line.as_str(), echo.values("ferrobase-org")), ("GET /next HTTP/1.1", vec!["b"]));
    assert_eq!(fake.http_connections().0, accepts + 1, "the connection with a body in flight was not used again");
}

/// F14: `Content-Length` with `Transfer-Encoding`, in each order, is 400 and reaches no shard; the twins (each
/// framing alone, also pipelined on one connection) pass.
#[tokio::test]
async fn f14_two_lengths_are_400() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200);
    let fake = &world.shard(0).await.fake;
    let before = fake.state().http_requests.len();
    let smuggled: [&[u8]; 2] = [
        b"POST / HTTP/1.1\r\nHost: a.example.test\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n",
        b"POST / HTTP/1.1\r\nHost: a.example.test\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\nConnection: close\r\n\r\n0\r\n\r\n",
    ];
    for request in smuggled {
        let answer = exchange(served.address, request).await;
        assert_eq!(answer.status, 400, "{}", String::from_utf8_lossy(request));
    }
    assert_eq!(fake.state().http_requests.len(), before, "no request with two lengths reaches the shard");

    let pipelined = b"POST /one HTTP/1.1\r\nHost: a.example.test\r\nContent-Length: 5\r\n\r\nhello\
POST /two HTTP/1.1\r\nHost: a.example.test\r\nTransfer-Encoding: chunked\r\n\r\n3;ext=1\r\nabc\r\n0\r\nX-Trailer: 1\r\n\r\n\
GET /three HTTP/1.1\r\nHost: a.example.test\r\nConnection: close\r\n\r\n";
    let raw = exchange_on(TcpStream::connect(served.address).await.unwrap(), pipelined).await;
    let text = String::from_utf8_lossy(&raw);
    assert_eq!(text.matches("HTTP/1.1 200").count(), 3, "three answers: {text}");
    for line in ["POST /one HTTP/1.1", "POST /two HTTP/1.1", "GET /three HTTP/1.1"] {
        assert!(text.contains(line), "{line}: {text}");
    }
}

/// Opens a connection to `front` from `peer` and sends one request for `www` (no shard): true when it is served (308),
/// false when it was closed at its accept. The connection stays open with the stream.
async fn connect_as(front: &Front, peer: &str) -> (bool, tokio::io::DuplexStream) {
    let (mut client, server) = tokio::io::duplex(1 << 16);
    ferrobase_spawn::spawn(front.clone().connection(server, peer.parse().unwrap()));
    if client.write_all(b"GET / HTTP/1.1\r\nHost: www.example.test\r\n\r\n").await.is_err() {
        return (false, client);
    }
    let mut first = [0_u8; 1];
    let read = guarded(client.read(&mut first)).await;
    let served = matches!(read, Ok(1)) && read_head(&mut client).await.contains("308");
    (served, client)
}

/// F15: the connection over the total cap and the connection over the cap of one address are closed at the accept
/// (twins: at the cap they are served); a trusted proxy is not one client: its requests count for the address that it
/// gives (twin: two client addresses through one proxy are served).
#[tokio::test]
async fn f15_connection_caps() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let per_address = world.front("", "maxConnectionsPerAddress = 1").await;
    let (first, _keep_first) = connect_as(&per_address.front, "127.0.0.2:1").await;
    let (second, _keep_second) = connect_as(&per_address.front, "127.0.0.2:2").await;
    let (other, _keep_other) = connect_as(&per_address.front, "127.0.0.3:1").await;
    assert_eq!((first, second, other), (true, false, true), "one connection for each address");

    let total = world.front("", "maxConnections = 2\nmaxConnectionsPerAddress = 2").await;
    let (first, _keep_first) = connect_as(&total.front, "127.0.0.2:1").await;
    let (second, _keep_second) = connect_as(&total.front, "127.0.0.3:1").await;
    let (third, _keep_third) = connect_as(&total.front, "127.0.0.4:1").await;
    assert_eq!((first, second, third), (true, true, false), "two connections in all");

    let proxy = world.front("", "trustedProxy = [\"198.51.100.0/24\"]\nmaxConnectionsPerAddress = 1").await;
    let (first, _keep_first) = connect_as(&proxy.front, "198.51.100.9:10").await;
    let (second, _keep_second) = connect_as(&proxy.front, "198.51.100.9:11").await;
    assert_eq!((first, second), (true, true), "the connections of a trusted proxy do not count for its address");
    assert_eq!(exchange_as(&proxy.front, "198.51.100.9:1", &get("a.example.test", "/", "")).await.status, 200);
    let fake = &world.shard(0).await.fake;
    let gate = Arc::new(Semaphore::new(0));
    fake.state().http_gate = Some(Arc::clone(&gate));
    let before = fake.state().http_requests.len();
    let held = |client: &'static str, port: u16| {
        let front = proxy.front.clone();
        ferrobase_spawn::spawn(async move {
            let more = format!("X-Forwarded-For: {client}\r\n");
            exchange_as(&front, &format!("198.51.100.9:{port}"), &get("a.example.test", "/", &more)).await
        })
    };
    let one = held("203.0.113.1", 2);
    guarded(fake.http_requests_came(before + 1)).await;
    let two = held("203.0.113.2", 3);
    guarded(fake.http_requests_came(before + 2)).await;
    let refused = exchange_as(&proxy.front, "198.51.100.9:4", &get("a.example.test", "/", "X-Forwarded-For: 203.0.113.1\r\n")).await;
    assert_eq!((refused.status, refused.code()), (429, "too_many_connections".to_string()));
    assert_eq!(fake.state().http_requests.len(), before + 2, "the refused request did not reach the shard");
    gate.add_permits(2);
    assert_eq!(guarded(one).await.unwrap().echo().values("x-forwarded-for"), ["203.0.113.1"]);
    assert_eq!(guarded(two).await.unwrap().echo().values("x-forwarded-for"), ["203.0.113.2"]);
    fake.state().http_gate = None;
    let again = exchange_as(&proxy.front, "198.51.100.9:5", &get("a.example.test", "/", "X-Forwarded-For: 203.0.113.1\r\n")).await;
    assert_eq!(again.status, 200, "the count of an address goes down at the end of its request");

    let refused = world.settings_with("", "maxConnections = 2\nmaxConnectionsPerAddress = 3");
    assert!(refused.is_err(), "the cap of one address is at most the total cap");
    assert!(world.settings_with("", "maxConnections = 2\nmaxConnectionsPerAddress = 2").is_ok(), "the twin: equal");
}

/// F15 for IPv6: the cap of one address counts each /64 as one address, for a direct peer and for a client of a trusted
/// proxy (twin: another /64 has its own count).
#[test]
fn f15_an_ipv6_address_counts_by_its_64() {
    let caps = Caps::new(10, 1);
    let ip = |text: &str| text.parse::<std::net::IpAddr>().unwrap();
    let first = caps.connection(ip("2001:db8::1"), true);
    assert!(first.is_some());
    assert!(caps.connection(ip("2001:db8::ffff:2"), true).is_none(), "the same /64");
    let other = caps.connection(ip("2001:db8:0:1::1"), true);
    assert!(other.is_some(), "the twin: another /64");
    let client = caps.client(ip("2001:db8:0:2::1"));
    assert!(client.is_some());
    assert!(caps.client(ip("2001:db8:0:2::9")).is_none(), "a client of a proxy: the same /64");
    drop(first);
    assert!(caps.connection(ip("2001:db8::7"), true).is_some(), "the count goes down at the drop");
    let v4 = caps.connection(ip("192.0.2.1"), true);
    assert!(v4.is_some() && caps.connection(ip("192.0.2.2"), true).is_some(), "an IPv4 address counts alone");
    drop((other, client, v4));
}

/// Sends `n` requests of org `a` at once to the front at `address`, while the shard holds each at its HTTP gate, and
/// then lets them all end.
async fn wave(address: SocketAddr, fake: &FakeShard, gate: &Semaphore, n: usize) {
    let before = fake.state().http_requests.len();
    let tasks: Vec<_> = (0..n).map(|_| spawn_exchange(address, get("a.example.test", "/", ""))).collect();
    guarded(fake.http_requests_came(before + n)).await;
    gate.add_permits(n);
    for task in tasks {
        assert_eq!(guarded(task).await.unwrap().status, 200);
    }
}

/// F16: the pool of one shard holds at most `shards.poolPerShard` (32) idle connections: after a wave of 33 requests at
/// once, the next wave of 33 needs one new connection (twin: 32 are used again); an idle connection closes after 20 s
/// of the test clock (twin: at 19 s it is used again).
#[tokio::test]
async fn f16_the_pool_holds_at_most_its_cap_and_closes_idle_connections() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200);
    let fake = &world.shard(0).await.fake;
    let gate = Arc::new(Semaphore::new(0));
    fake.state().http_gate = Some(Arc::clone(&gate));
    wave(served.address, fake, &gate, 33).await;
    let (accepts, _) = fake.http_connections();
    assert_eq!(accepts, 33, "one idle connection and 32 new ones");
    wave(served.address, fake, &gate, 33).await;
    assert_eq!(fake.http_connections().0, 34, "32 idle connections are used again, and one is new");

    fake.state().http_gate = None;
    world.clock.advance(Duration::from_secs(19));
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200);
    assert_eq!(fake.http_connections().0, 34, "at 19 s an idle connection is used again");
    world.clock.advance(Duration::from_secs(20));
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200);
    assert_eq!(fake.http_connections().0, 35, "after 20 s idle, a new connection");
    // The two connections over the cap of the two waves, and each of the 32 idle ones.
    guarded(fake.http_closed_came(34)).await;
}

/// Reads `stream` to its end, and gives the time on tokio's clock from `start` to the end. The clock is paused: while
/// the test waits, tokio moves it to the next timer, so the end comes at the time of the front's limit, not before.
async fn ended_after(stream: &mut (impl AsyncRead + Unpin), start: tokio::time::Instant) -> Duration {
    let mut rest = Vec::new();
    let _ = stream.read_to_end(&mut rest).await;
    start.elapsed()
}

/// F17 (checklist 26): a connection with a part of a head is still open at 29 s and closed at 30 s; an idle keep-alive
/// connection after one whole exchange is still open at 29 s and closed at 30 s. The limits run on tokio's clock,
/// which the test pauses.
#[tokio::test(start_paused = true)]
async fn f17_a_partial_head_and_an_idle_connection_close_at_30_s() {
    let world = World::start().await;
    let served = world.front("", "").await;
    let window = Duration::from_secs(29)..=Duration::from_secs(30);

    let (mut partial, server) = tokio::io::duplex(1 << 16);
    let start = tokio::time::Instant::now();
    ferrobase_spawn::spawn(served.front.clone().connection(server, "127.0.0.1:40000".parse().unwrap()));
    partial.write_all(b"GET / HTTP/1.1\r\nHost: www.exa").await.unwrap();
    let ended = ended_after(&mut partial, start).await;
    assert!(ended > *window.start() && ended <= *window.end(), "a part of a head is cut at 30 s, not before: {ended:?}");

    let (mut idle, server) = tokio::io::duplex(1 << 16);
    ferrobase_spawn::spawn(served.front.clone().connection(server, "127.0.0.1:40001".parse().unwrap()));
    idle.write_all(b"GET / HTTP/1.1\r\nHost: www.example.test\r\n\r\n").await.unwrap();
    let head = read_head(&mut idle).await;
    assert!(head.starts_with("HTTP/1.1 308") && head.to_ascii_lowercase().contains("content-length: 0"), "{head}");
    let start = tokio::time::Instant::now();
    let ended = ended_after(&mut idle, start).await;
    assert!(ended > *window.start() && ended <= *window.end(), "an idle connection is closed at 30 s, not before: {ended:?}");
}

/// F18: `CONNECT` gets 405 before any lookup (no shard starts); the twin, a `GET` of the same org, is served.
#[tokio::test]
async fn f18_connect_is_405_before_any_lookup() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    let request = b"CONNECT a.example.test:443 HTTP/1.1\r\nHost: a.example.test:443\r\nConnection: close\r\n\r\n";
    let answer = exchange(served.address, request).await;
    assert_eq!((answer.status, answer.code()), (405, "method_not_allowed".to_string()));
    assert_eq!(world.started(), 0, "no lookup and no open");
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200, "the twin");
}

/// F19: the trailers of an answer of a shard never reach the client (a trailer could carry `Ferrobase-Org` or a
/// hop-by-hop name); the data passes. The shard here is raw bytes on an in-memory stream, as a shard on hyper sends no
/// trailers to a client that did not ask for them.
#[tokio::test]
async fn f19_answer_trailers_never_reach_the_client() {
    let (client_side, mut shard_side) = tokio::io::duplex(1 << 16);
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake::<_, http_body_util::Empty<bytes::Bytes>>(hyper_util::rt::TokioIo::new(client_side))
            .await
            .unwrap();
    let driver = ferrobase_spawn::spawn(connection);
    let request = hyper::Request::builder().uri("/").header("host", "a.example.test").body(http_body_util::Empty::new()).unwrap();
    let answer = ferrobase_spawn::spawn(async move { sender.send_request(request).await });
    read_head(&mut shard_side).await;
    let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: Ferrobase-Org, X-T\r\n\r\n\
5\r\nhello\r\n0\r\nFerrobase-Org: x\r\nX-T: 1\r\n\r\n";
    shard_side.write_all(raw).await.unwrap();
    let response = guarded(answer).await.unwrap().unwrap();
    let sent = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let body = Inbound::new(None, response.into_body(), false, None, Vec::new(), sent);
    let collected = guarded(http_body_util::BodyExt::collect(body)).await.unwrap();
    assert!(collected.trailers().is_none(), "no trailer passes: {:?}", collected.trailers());
    assert_eq!(collected.to_bytes(), "hello", "the twin: the data passes");
    driver.abort();
}

/// The drain of `front` with the grace of ruling 19, on its own task.
fn spawn_drain(front: &Front) -> tokio::task::JoinHandle<ferrobase_router::front::Drained> {
    let front = front.clone();
    ferrobase_spawn::spawn(async move { front.drain(Duration::from_secs(10)).await })
}

/// C5 (ruling 19): the stop of the front drains. After `stop`, a request in flight ends whole and the drain waits for
/// it; a new request gets 503 with `Retry-After`. The twin: a request that outlives the 10 s grace on the test clock
/// is cut.
#[tokio::test]
async fn c5_the_stop_drains_the_requests_in_flight() {
    let world = World::start().await;
    world.ready("a", 1).await;
    let served = world.front("", "").await;
    assert_eq!(exchange(served.address, &get("a.example.test", "/", "")).await.status, 200, "the org is open");
    let fake = &world.shard(0).await.fake;
    let gate = Arc::new(Semaphore::new(0));
    fake.state().http_gate = Some(Arc::clone(&gate));
    let held = spawn_exchange(served.address, get("a.example.test", "/held", ""));
    guarded(fake.http_requests_came(2)).await;
    served.front.stop();
    let drain = spawn_drain(&served.front);
    gate.add_permits(1);
    let answer = guarded(held).await.unwrap();
    assert_eq!((answer.status, answer.echo().line), (200, "GET /held HTTP/1.1".to_string()), "the request in flight ends whole");
    assert_eq!(guarded(drain).await.unwrap(), ferrobase_router::front::Drained { waited: 1, cut: 0 });
    // A permit, so that a wrong pass of the late request ends too.
    gate.add_permits(1);
    let late = exchange_as(&served.front, "127.0.0.1:40000", &get("a.example.test", "/late", "")).await;
    assert_eq!((late.status, late.header("retry-after")), (503, vec!["2"]), "a request after the stop");
    assert_eq!(fake.state().http_requests.len(), 2, "the late request did not reach the shard");

    let gate = Arc::new(Semaphore::new(0));
    fake.state().http_gate = Some(Arc::clone(&gate));
    let twin = world.front("", "").await;
    let held = spawn_exchange(twin.address, get("a.example.test", "/held", ""));
    guarded(fake.http_requests_came(3)).await;
    twin.front.stop();
    let waits = world.clock.waits();
    let drain = spawn_drain(&twin.front);
    guarded(world.clock.sleeping(waits + 1)).await;
    world.clock.advance(Duration::from_secs(10));
    assert_eq!(guarded(drain).await.unwrap(), ferrobase_router::front::Drained { waited: 1, cut: 1 }, "the twin: cut after the grace");
    gate.add_permits(1);
    assert_eq!(guarded(held).await.unwrap().status, 200);
}
