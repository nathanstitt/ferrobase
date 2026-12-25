//! The listener socket of a shard and the long poll of the events of an org (plan 9-1, Task 8; rulings 19, 20, 21 and
//! 22). [Security]: a connection never reaches the listener of another org.
//!
//! Each test drives a `Shard` in this process through its lib API, with a `TestClock` as its timer (ruling P1 of the
//! lane): the 5 s limit of the first line and the 30 s wait of the long poll run on that clock. The listener socket is a
//! Unix socket in a 0700 directory that `ferrobase::shard::serve_listen` serves; a test connects to it as the supervisor
//! does. Each org opens a copy of the example app with no JS listener, with the test package `fbtest` and one build that
//! all tests share (an org never builds, ruling 2b); its token in the env file of the supervisor makes `fbtest` active.
//!
//! Test rules: no sleep, no poll, no fixed port. A test waits on an answer, the end of a stream, a count of the clock,
//! or a counter of the org. `HANG_GUARD` is a failure path only. Each refusal has a twin that passes.
use crate::common;

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, OnceLock, atomic::Ordering},
    time::Duration,
};

use axum::{body::Body, extract::ConnectInfo, http::Request};
use common::{
    PUBLIC_URL,
    in_process::{convert_worker, prebuilt_of},
    shard::{example_copy_with_no_js_listener, guarded, read_all, supervisor_dir, text_of},
};
use ferrobase::shard::{
    EVENTS_WAIT, HOLD_PATH_FOR_TESTS, OpenRequest, OrgApp, OrgName, PREAMBLE_LIMIT, Shard, ShardCode, ShardSeams, Supervisor,
    config_router, protocol::preamble,
};
use ferrobase_sync::test_support::TestClock;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixStream;
use tower::ServiceExt as _;

/// The peer of each HTTP request of a test: a loopback address, as the HTTP socket of a shard gives it.
const HTTP_PEER: ([u8; 4], u16) = ([127, 0, 0, 1], 40_000);

/// The client address that the supervisor names in a first line.
const CLIENT: &str = "203.0.113.7:50123";

/// The app with the test packages `fbtest` (the plain listener `greet`, the STARTTLS listener `secure`) and
/// `fbfrontprobe` (the implicit TLS listener `imaps`, always active), and its build, made once for this binary.
struct Shared {
    app: tempfile::TempDir,
    prebuilt: tempfile::TempDir,
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| {
        let app = example_copy_with_no_js_listener();
        let file = app.path().join("package.json");
        let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        package["ferrobase"]["packages"] = json!(["fbtest", "fbfrontprobe"]);
        std::fs::write(file, package.to_string()).unwrap();
        let prebuilt = prebuilt_of(app.path());
        Shared { app, prebuilt }
    })
}

/// An org: its name, its greeting (the text of the listener `fbtest.greet`), its data directory and the private
/// directory of its supervisor, which holds the env file. With `active`, the env file has the token of `fbtest`.
struct Org {
    name: String,
    greeting: String,
    data: tempfile::TempDir,
    supervisor: tempfile::TempDir,
}

impl Org {
    fn new(name: &str, active: bool) -> Org {
        let supervisor = supervisor_dir(if active { "FERROBASE_PKG_FBTEST_TOKEN=t1\n" } else { "" });
        Org { name: name.to_string(), greeting: format!("from-{name}"), data: ferrobase_testlog::private_tempdir(), supervisor }
    }

    fn org(&self) -> OrgName {
        OrgName::parse(&self.name).unwrap()
    }

    fn request(&self) -> OpenRequest {
        OpenRequest::from_body(serde_json::from_value(self.request_body()).unwrap()).unwrap()
    }

    /// The JSON body of the open of the org.
    fn request_body(&self) -> Value {
        json!({
            "org": self.name,
            "appDir": shared().app.path(),
            "data": self.data.path(),
            "prebuilt": shared().prebuilt.path(),
            "set": {"http.publicUrl": PUBLIC_URL, "pkg.fbtest.greeting": self.greeting},
            "envFile": self.supervisor.path().join("supervisor.env"),
        })
    }
}

/// A shard in this process whose timer is a test clock, and its listener socket.
struct Harness {
    shard: Arc<Shard>,
    clock: TestClock,
    socket: PathBuf,
    dir: tempfile::TempDir,
    serving: tokio::task::JoinHandle<()>,
}

impl Harness {
    fn new() -> Harness {
        let clock = TestClock::at(1_000_000);
        let shard = Arc::new(Shard::with_timer(
            Default::default(),
            ferrobase_log::LogRoutes::new(false),
            convert_worker(),
            ShardSeams::default(),
            Arc::new(clock.clone()),
        ));
        let dir = ferrobase_testlog::private_tempdir();
        let socket = dir.path().join("listen.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let serving = ferrobase_log::spawn(ferrobase::shard::serve_listen(listener, Arc::clone(&shard), own_uid(), None));
        Harness { shard, clock, socket, dir, serving }
    }

    /// One more listener socket of the same shard, served as a shard that runs as the uid `own` with `supervisor`.
    fn socket_as(&self, own: u32, supervisor: Option<Supervisor>) -> (PathBuf, tokio::task::JoinHandle<()>) {
        let socket = self.dir.path().join(format!("listen-{own}-{}.sock", supervisor.map_or(0, |supervisor| supervisor.uid)));
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let serving = ferrobase_log::spawn(ferrobase::shard::serve_listen(listener, Arc::clone(&self.shard), own, supervisor));
        (socket, serving)
    }

    /// Opens `org`, and gives its app.
    async fn open(&self, org: &Org) -> Arc<OrgApp> {
        guarded("the open", self.shard.open(org.request())).await.unwrap_or_else(|error| panic!("the open of {}: {error}", org.name));
        self.shard.app(&org.org()).unwrap()
    }

    /// A connection of the listener socket that has sent `bytes`.
    async fn connect(&self, bytes: &[u8]) -> UnixStream {
        let mut stream = guarded("the connect", UnixStream::connect(&self.socket)).await.unwrap();
        stream.write_all(bytes).await.unwrap();
        stream
    }

    /// Stops the shard in order: each org of a test closes before the test ends.
    async fn stop(self) {
        guarded("the stop", self.shard.stop()).await.unwrap();
        self.serving.abort();
    }
}

/// The effective uid of the test process: the uid of each connection that a test makes.
fn own_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

/// The first line of the listener `listener` of `org`, from [`CLIENT`], with the server name `name`.
fn line(org: &str, listener: &str, name: Option<&str>) -> String {
    preamble(org, listener, CLIENT.parse().unwrap(), name)
}

/// A JSON request to `path` with the headers `headers`, from [`HTTP_PEER`].
fn json_request(method: &str, path: &str, headers: &[(&str, &str)], body: Option<&Value>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path).header("host", "localhost");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut request = match body {
        Some(body) => builder.header("content-type", "application/json").body(Body::from(body.to_string())).unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(HTTP_PEER)));
    request
}

/// The status and the JSON body of an answer.
async fn json_of(response: axum::response::Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "text": String::from_utf8_lossy(&bytes) })))
}

/// M1 (ruling 19): a good first line reaches the listener of its org. On the implicit TLS listener `fbfrontprobe.imaps`,
/// the listener sees the address of the line as the peer and TLS that its front ended, with the server name of the line
/// (`WHO`, `PEER`); STARTTLS is refused, as the connection is TLS already. On the STARTTLS listener `fbtest.secure`, a
/// line with `-` gives a plain connection: `Conn::tls()` is `None` (the Task 8 ruling of concern 4), and STARTTLS is
/// refused (a listener of a shard has no TLS of its own). The listener `fbtest.greet` writes the greeting of the org.
/// The open connection counts in `listenerConns`, and the bytes of the client move `lastActivityMs` (ruling 21).
/// Mutation: a `FrontTls` for `-` makes the plain connection answer `started -`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preamble_reaches_the_listener_of_its_org() {
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    let app = harness.open(&acme).await;
    app.counters().last_activity_ms.store(0, Ordering::SeqCst);

    let mut front = harness.connect(line("acme", "fbfrontprobe.imaps", Some("Mail.Example.org")).as_bytes()).await;
    front.write_all(b"WHO\r\n").await.unwrap();
    let mut answer = [0_u8; 24];
    let read = guarded("the answer of WHO", front.read_exact(&mut answer)).await;
    assert!(read.is_ok(), "the listener gives an answer to WHO: {read:?}");
    assert_eq!(&answer, b"front mail.example.org\r\n");
    assert_eq!(app.counters().listener_conns.load(Ordering::SeqCst), 1, "the open connection counts");
    assert!(app.counters().last_activity_ms.load(Ordering::SeqCst) > 0, "the bytes of the client move the activity");
    front.write_all(b"PEER\r\nSTARTTLS\r\nQUIT\r\n").await.unwrap();
    assert_eq!(text_of(&mut front).await, format!("{CLIENT}\r\n502 no tls\r\n221 bye\r\n"));

    let mut plain = harness.connect(format!("{}WHO\r\nPEER\r\nSTARTTLS\r\nQUIT\r\n", line("acme", "fbtest.secure", None)).as_bytes()).await;
    assert_eq!(text_of(&mut plain).await, format!("plain\r\n{CLIENT}\r\n502 no tls\r\n221 bye\r\n"));

    let mut greet = harness.connect(line("acme", "fbtest.greet", None).as_bytes()).await;
    assert_eq!(text_of(&mut greet).await, "from-acme\r\n");
    harness.stop().await;
}

/// The Task 8 ruling I1, with plan 9-3 ruling 33: the line must fit the TLS kind that the package declares. A server
/// name (TLS ended in front) on the plain listener `fbtest.greet`, and `-` (plain) on the implicit TLS listener
/// `fbfrontprobe.imaps`, close with no byte. The twins: `-` on `greet` and a name on `imaps` are served (also M1). The
/// STARTTLS listener `fbtest.secure` takes both: a name (STARTTLS ran in front) and `-` (plain). Mutation: no check of
/// the kind serves each of the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_that_does_not_fit_the_tls_kind_closes_with_no_byte() {
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    harness.open(&acme).await;
    for (listener, name, expected) in [
        ("fbtest.greet", Some("mail.example.org"), ""),
        ("fbtest.greet", None, "from-acme\r\n"),
        ("fbtest.secure", Some("mail.example.org"), "started mail.example.org\r\n221 bye\r\n"),
        ("fbtest.secure", None, "plain\r\n221 bye\r\n"),
        ("fbfrontprobe.imaps", None, ""),
        ("fbfrontprobe.imaps", Some("mail.example.org"), "front mail.example.org\r\n221 bye\r\n"),
    ] {
        // `greet` reads nothing: it gets no command, so that no byte waits unread when it closes.
        let commands = if listener == "fbtest.greet" { "" } else { "WHO\r\nQUIT\r\n" };
        let mut stream = harness.connect(format!("{}{commands}", line("acme", listener, name)).as_bytes()).await;
        assert_eq!(text_of(&mut stream).await, expected, "{listener} {name:?}");
    }
    harness.stop().await;
}

/// The answer of one connection of `harness` to the listener `listener` of `acme`, with the server name `name`, that
/// sends `commands` after its first line.
async fn answer_of(harness: &Harness, listener: &str, name: Option<&str>, commands: &str) -> String {
    let mut stream = harness.connect(format!("{}{commands}", line("acme", listener, name)).as_bytes()).await;
    text_of(&mut stream).await
}

/// P20 (plan 9-3, ruling 33) [Security]: a name on the STARTTLS listener `fbtest.secure` means that STARTTLS ran in
/// front. The package gets a `Conn` whose `tls()` has the name and `started_in_front` (`WHO` answers `started <name>`),
/// and `can_start_tls()` is false (`STARTTLS` answers `502 no tls`). The listener writes no byte before the first command
/// of the client. Mutation: `started: false` in `deliver` makes `WHO` answer `front mail.example.test`; the 9-1 `fits()`
/// closes the connection with no byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p20_starttls_listener_takes_a_name() {
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    harness.open(&acme).await;
    let answer = answer_of(&harness, "fbtest.secure", Some("mail.example.test"), "WHO\r\nSTARTTLS\r\nQUIT\r\n").await;
    assert_eq!(answer, "started mail.example.test\r\n502 no tls\r\n221 bye\r\n");
    harness.stop().await;
}

/// P21 (plan 9-3, ruling 23): `-` on the STARTTLS listener `fbtest.secure` stays plain, as in 9-1 (the MX relay of the
/// router uses it): `tls()` is `None` (`WHO` answers `plain`), and STARTTLS is refused (the shard has no TLS of its own).
/// Mutation: a `FrontTls` for `-` makes `WHO` answer `started -`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p21_starttls_listener_with_dash_stays_plain() {
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    harness.open(&acme).await;
    let answer = answer_of(&harness, "fbtest.secure", None, "WHO\r\nSTARTTLS\r\nQUIT\r\n").await;
    assert_eq!(answer, "plain\r\n502 no tls\r\n221 bye\r\n");
    harness.stop().await;
}

/// P22 (plan 9-3, ruling 33): a name on the implicit TLS listener `fbfrontprobe.imaps` is TLS that the front ended with
/// no STARTTLS: `started_in_front` is false (`WHO` answers `front <name>`, not `started <name>`). Mutation: `started:
/// true` for each kind makes `WHO` answer `started mail.example.test`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p22_implicit_listener_is_not_started() {
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    harness.open(&acme).await;
    let answer = answer_of(&harness, "fbfrontprobe.imaps", Some("mail.example.test"), "WHO\r\nQUIT\r\n").await;
    assert_eq!(answer, "front mail.example.test\r\n221 bye\r\n");
    harness.stop().await;
}

/// P23 (plan 9-3, ruling 33) [Security]: a name on the plain listener `fbtest.greet` closes the connection with no
/// byte, as in 9-1. The twin: `-` on `greet` is served with the greeting. Mutation: a `fits()` that takes a name for
/// each kind but `Implicit` gives the greeting to the named line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p23_none_listener_refuses_a_name() {
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    harness.open(&acme).await;
    // `greet` reads nothing: it gets no command, so that no byte waits unread when it closes.
    assert_eq!(answer_of(&harness, "fbtest.greet", Some("mail.example.test"), "").await, "");
    assert_eq!(answer_of(&harness, "fbtest.greet", None, "").await, "from-acme\r\n");
    harness.stop().await;
}

/// P24 (plan 9-3, Task 3 fix I1) [Security]: the listener socket takes a connection only from the uid of the shard or
/// the uid of the supervisor, as the config socket does (`supervisor_peer_ok`, plan 9-2 ruling 42). The non-root form:
/// the test connects as its own uid to sockets of the same shard served as other uids. A shard of another uid with no
/// supervisor, and one whose supervisor is a third uid, close a good line with no byte. The twins: a shard of another
/// uid whose supervisor is the uid of the test serves the line, and so does a shard of the uid of the test (also each
/// other test). Mutation: no check of the peer serves the two refused lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p24_listen_socket_takes_only_the_shard_or_the_supervisor_uid() {
    ferrobase_testlog::keep_call_sites_open();
    let capture = ferrobase_testlog::Capturing::start();
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    harness.open(&acme).await;
    let (me, other, third) = (own_uid(), own_uid() + 1, own_uid() + 2);
    let gid = nix::unistd::getegid().as_raw();
    for (own, supervisor, expected) in [
        (other, None, ""),
        (other, Some(Supervisor { gid, uid: third }), ""),
        (other, Some(Supervisor { gid, uid: me }), "from-acme\r\n"),
        (me, None, "from-acme\r\n"),
    ] {
        let (socket, serving) = harness.socket_as(own, supervisor);
        let mut stream = guarded("the connect", UnixStream::connect(&socket)).await.unwrap();
        // A refused peer can be closed before the write: the write can fail with a broken pipe, and that is no fault.
        let written = stream.write_all(line("acme", "fbtest.greet", None).as_bytes()).await;
        assert!(expected.is_empty() || written.is_ok(), "own {own}: {written:?}");
        assert_eq!(text_of(&mut stream).await, expected, "own {own}, supervisor {supervisor:?}");
        serving.abort();
    }
    harness.stop().await;
    let lines = capture.named("a connection of a socket of the shard from another uid is closed");
    let events: Vec<_> = lines.iter().map(|line| line.field("event")).collect();
    assert_eq!(events, [Some("listen_peer_refused"); 2], "one line for each refusal, none for a twin: {lines:?}");
    assert!(lines.iter().all(|line| line.level == tracing::Level::WARN), "{lines:?}");
}

/// M2 (ruling 19) [Security]: a connection reaches the listener of the org of its line only. The org `beta` serves its
/// own greeting, not the one of `acme`; the org `gamma`, whose `fbtest` is inactive, has no listener, and its line closes
/// with no byte although `acme` serves `fbtest.greet`; a listener that no package declares, and an org that is not open,
/// close with no byte too. Mutation: a lookup of the listener in each org of the shard gives `gamma` a greeting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_orgs_listener_or_an_unknown_listener_closes_with_no_byte() {
    let harness = Harness::new();
    let (acme, beta, gamma) = (Org::new("acme", true), Org::new("beta", true), Org::new("gamma", false));
    for org in [&acme, &beta, &gamma] {
        harness.open(org).await;
    }
    for (org, listener, expected) in [
        ("acme", "fbtest.greet", "from-acme\r\n"),
        ("beta", "fbtest.greet", "from-beta\r\n"),
        ("gamma", "fbtest.greet", ""),
        ("acme", "fbtest.nope", ""),
        ("delta", "fbtest.greet", ""),
    ] {
        let mut stream = harness.connect(line(org, listener, None).as_bytes()).await;
        assert_eq!(text_of(&mut stream).await, expected, "{org} {listener}");
    }
    harness.stop().await;
}

/// M3 (ruling 19): a first line that is too long, that ends with no CRLF, or that has a bad address closes the
/// connection with no byte, with no move of the clock; a line that does not end in 5 s on the clock of the shard
/// closes too. The twins: a line that ends 1 ms before the limit is served, and a good line is served (M1). Mutation: no
/// limit on the clock keeps the late line open (the read of its end hangs to the guard).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bad_line_closes_with_no_byte() {
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    harness.open(&acme).await;
    let long = format!("{}\r\n", "A".repeat(255));
    let bare = line("acme", "fbtest.greet", None).replace("\r\n", "\n");
    let address = "FERROBASE-ORG acme fbtest.greet 203.0.113.7 -\r\n".to_string();
    let control = "FERROBASE-ORG acme fbtest.greet 203.0.113.7:1 mail\r.example\r\n".to_string();
    for bad in [long, bare, address, control] {
        let mut stream = harness.connect(bad.as_bytes()).await;
        assert_eq!(read_all(&mut stream).await, b"", "{bad:?}");
    }
    // The longest line that passes: 256 bytes with its CRLF; the server name (three labels of 60 bytes and a last one)
    // fills the room, on the implicit TLS listener (a name means TLS ended in front). One byte more is refused.
    let room = 256 - line("acme", "fbfrontprobe.imaps", Some("")).len();
    let name = |last: usize| format!("{0}.{0}.{0}.{1}", "a".repeat(60), "a".repeat(last));
    let full = line("acme", "fbfrontprobe.imaps", Some(&name(room - 183)));
    assert_eq!(full.len(), 256);
    let mut longest = harness.connect(format!("{full}QUIT\r\n").as_bytes()).await;
    assert_eq!(text_of(&mut longest).await, "221 bye\r\n", "a line of 256 bytes");
    let over = line("acme", "fbfrontprobe.imaps", Some(&name(room - 182)));
    assert_eq!(over.len(), 257);
    let mut too_long = harness.connect(over.as_bytes()).await;
    assert_eq!(read_all(&mut too_long).await, b"", "a line of 257 bytes");

    // The twin of the limit: the line ends 1 ms before it.
    let good = line("acme", "fbtest.greet", None);
    let (start, rest) = good.split_at(20);
    let mut late_but_in = harness.connect(start.as_bytes()).await;
    guarded("the wait of the limit", harness.clock.sleeping(1)).await;
    harness.clock.advance(PREAMBLE_LIMIT - Duration::from_millis(1));
    late_but_in.write_all(rest.as_bytes()).await.unwrap();
    assert_eq!(text_of(&mut late_but_in).await, "from-acme\r\n");

    let mut late = harness.connect(start.as_bytes()).await;
    guarded("the wait of the limit", harness.clock.sleeping(1)).await;
    harness.clock.advance(PREAMBLE_LIMIT);
    assert_eq!(read_all(&mut late).await, b"", "a line past its limit");
    harness.stop().await;
}

/// M4 (ruling 13, step 1): after the mark of its close, an org closes each new listener connection with no byte. The
/// close is held in its drain by a request in flight. The twin: the same line before the close is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closing_org_closes_new_connections() {
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    let app = harness.open(&acme).await;
    let greet = line("acme", "fbtest.greet", None);
    let mut before = harness.connect(greet.as_bytes()).await;
    assert_eq!(text_of(&mut before).await, "from-acme\r\n");

    let held = {
        let app = Arc::clone(&app);
        ferrobase_log::spawn(async move { app.serve(json_request("GET", HOLD_PATH_FOR_TESTS, &[], None)).await })
    };
    guarded("the hold of the request", app.held_requests_for_tests(1)).await;
    let closing = {
        let (shard, org) = (Arc::clone(&harness.shard), acme.org());
        ferrobase_log::spawn(async move { shard.close(&org, Duration::from_secs(10)).await })
    };
    // The drain waits on the clock: the org is marked closing.
    guarded("the wait of the drain", harness.clock.sleeping(1)).await;
    assert!(app.is_closing());
    let mut after = harness.connect(greet.as_bytes()).await;
    assert_eq!(read_all(&mut after).await, b"", "a new connection of a closing org");

    app.release_request_for_tests();
    guarded("the held request", held).await.unwrap();
    guarded("the close", closing).await.unwrap().unwrap();
    harness.stop().await;
}

/// Ruling 13, step 5: the close of an org stops its listeners. An open listener connection of `acme` sees `stopping`
/// and ends (the protocol of `secure` ends at once; the listen layer cuts the rest after its grace), and the close ends;
/// an open connection of `beta` still answers after the close of `acme`. The twin: before the close, both answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_close_stops_the_listener_connections_of_its_org_only() {
    let harness = Harness::new();
    let (acme, beta) = (Org::new("acme", true), Org::new("beta", true));
    harness.open(&acme).await;
    harness.open(&beta).await;
    let mut of_acme = harness.connect(line("acme", "fbtest.secure", None).as_bytes()).await;
    let mut of_beta = harness.connect(line("beta", "fbtest.secure", None).as_bytes()).await;
    for stream in [&mut of_acme, &mut of_beta] {
        stream.write_all(b"WHO\r\n").await.unwrap();
        let mut answer = [0_u8; 7];
        let read = guarded("the answer of WHO", stream.read_exact(&mut answer)).await;
        assert!(read.is_ok() && &answer == b"plain\r\n", "the connection answers before the close: {read:?} {answer:?}");
    }
    guarded("the close", harness.shard.close(&acme.org(), Duration::from_secs(10))).await.unwrap();
    assert_eq!(read_all(&mut of_acme).await, b"", "the connection of acme ends at its close, with no more bytes");
    of_beta.write_all(b"WHO\r\nQUIT\r\n").await.unwrap();
    assert_eq!(text_of(&mut of_beta).await, "plain\r\n221 bye\r\n", "the connection of beta still answers");
    harness.stop().await;
}

/// Ruling 20 and the lane ruling F3: an org whose active Rust package takes its listener only as a socket of the
/// process (`take_listener`), not as a bound listener, cannot run in a shard: its open is refused with
/// `listener_in_shard`, and the shard holds no slot of it. The twin: `fbtest` takes each of its listeners as a bound
/// listener, and its org opens (M1). Mutation: no check of the listeners that a package did not take opens the org.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_package_with_a_socket_listener_refuses_the_open() {
    let app = example_copy_with_no_js_listener();
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    package["ferrobase"]["packages"] = json!(["fbrawprobe"]);
    std::fs::write(file, package.to_string()).unwrap();
    let prebuilt = prebuilt_of(app.path());
    let harness = Harness::new();
    let org = Org::new("acme", false);
    let body = json!({
        "org": "acme",
        "appDir": app.path(),
        "data": org.data.path(),
        "prebuilt": prebuilt.path(),
        "set": {"http.publicUrl": PUBLIC_URL},
        "envFile": org.supervisor.path().join("supervisor.env"),
    });
    let request = OpenRequest::from_body(serde_json::from_value(body).unwrap()).unwrap();
    let refused = guarded("the open", harness.shard.open(request)).await;
    let error = refused.expect_err("the open of an org whose package takes a socket");
    assert_eq!(error.code, ShardCode::ListenerInShard, "{error}");
    assert!(error.message.contains("fbrawprobe.raw"), "{error}");
    assert!(harness.shard.app(&org.org()).is_none(), "a refused org has no slot");
    harness.stop().await;
}

/// M5 (ruling 22): the events that a package of an org sends to its supervisor reach the long poll of that org, in
/// order, each one time. Two events that wait come in one answer of `GET /org/events`; a poll that waits ends at the
/// next event of its org with no move of the clock; the poll of another org gets nothing, and ends with no event after
/// 30 s on the clock; a second poll does not get an event again. The same in the other direction: an event of `beta`
/// reaches the poll of `beta`, and the next poll of `acme` gets nothing. Mutation: one queue for all orgs gives `beta`
/// the event of `acme`; a take that does not empty the queue gives the second poll the event again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_reach_the_long_poll_once() {
    let harness = Harness::new();
    let (acme, beta) = (Org::new("acme", true), Org::new("beta", true));
    let acme_app = harness.open(&acme).await;
    let beta_app = harness.open(&beta).await;
    let claim = |app: &Arc<OrgApp>, value: &str| {
        let app = Arc::clone(app);
        let body = json!({"kind": "mail-domain", "value": value});
        async move {
            let (status, answer) = json_of(app.serve(json_request("POST", "/api/fbtest/claim", &[], Some(&body))).await).await;
            assert_eq!(status, 200, "{answer}");
        }
    };
    let event = |value: &str| json!({"type": "claim", "kind": "mail-domain", "value": value});
    let none = json!({"events": [], "dropped": false});
    claim(&acme_app, "one.example").await;
    claim(&acme_app, "two.example").await;
    let poll = json_request("GET", "/org/events", &[("Ferrobase-Org", "acme")], None);
    let (status, answer) = json_of(guarded("the poll", config_router(Arc::clone(&harness.shard)).oneshot(poll)).await.unwrap()).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer, json!({"events": [event("one.example"), event("two.example")], "dropped": false}));

    let waiting = |org: OrgName| {
        let shard = Arc::clone(&harness.shard);
        ferrobase_log::spawn(async move { shard.next_events(&org).await })
    };
    let answer_of = |answer: Result<ferrobase::shard::protocol::EventsAnswer, ferrobase::shard::ShardError>| {
        serde_json::to_value(answer.unwrap()).unwrap()
    };
    let (of_acme, of_beta) = (waiting(acme.org()), waiting(beta.org()));
    guarded("the waits of the polls", harness.clock.sleeping(2)).await;
    claim(&acme_app, "three.example").await;
    let events = answer_of(guarded("the poll of acme", of_acme).await.unwrap());
    assert_eq!(events, json!({"events": [event("three.example")], "dropped": false}));
    assert!(!of_beta.is_finished(), "the poll of beta ended at an event of acme");
    harness.clock.advance(EVENTS_WAIT);
    assert_eq!(answer_of(guarded("the poll of beta", of_beta).await.unwrap()), none, "beta gets no event of acme");

    // The other direction: an event of beta waits for beta only; the poll of acme, first, gets nothing.
    claim(&beta_app, "beta.example").await;
    let again = waiting(acme.org());
    guarded("the wait of the poll", harness.clock.sleeping(1)).await;
    harness.clock.advance(EVENTS_WAIT);
    assert_eq!(answer_of(guarded("the second poll of acme", again).await.unwrap()), none, "acme gets no event of beta, none again");
    let of_beta = answer_of(guarded("the poll of beta", waiting(beta.org())).await.unwrap());
    assert_eq!(of_beta, json!({"events": [event("beta.example")], "dropped": false}));
    harness.stop().await;
}

/// Plan 9-3, Q9: the router sets the core key `supervisor.verifyName` in the `set` of an open, and a Rust package of the
/// org reads it with `PackageContext::verify_name` (the value that the DNS records of a custom name must hold). The twin:
/// an org whose open has no such key gives no value. Mutation: a context that does not take the value gives `null` for
/// `acme`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verify_name_reaches_the_package() {
    let harness = Harness::new();
    let acme = Org::new("acme", true);
    let mut body = acme.request_body();
    body["set"]["supervisor.verifyName"] = json!("acme.example.test");
    let request = OpenRequest::from_body(serde_json::from_value(body).unwrap()).unwrap();
    let opened = guarded("the open", harness.shard.open(request)).await;
    assert!(opened.is_ok(), "an open with supervisor.verifyName in its set: {opened:?}");
    let acme_app = harness.shard.app(&acme.org()).unwrap();
    let beta = Org::new("beta", true);
    let beta_app = harness.open(&beta).await;
    for (app, expected) in [(acme_app, json!("acme.example.test")), (beta_app, Value::Null)] {
        let (status, answer) = json_of(app.serve(json_request("GET", "/api/fbtest/verify-name", &[], None)).await).await;
        assert_eq!((status, answer), (200, json!({ "verifyName": expected })));
    }
    harness.stop().await;
}
