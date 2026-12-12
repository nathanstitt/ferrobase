//! The LAN listener of `ferrobase dev` (spec 13 of 5e, Task 29), in process: a second listener on a second loopback
//! port, with the lists of a LAN listener (the host `127.0.0.1`, the port of that listener, and the peers of the test),
//! beside the loopback listener of the harness. A real TCP client writes each request as text, so the test sets each
//! header. Each wait is on an HTTP answer, a frame, or an event of the session; `HANG_GUARD` is a failure, not a wait.
#[path = "common/dev.rs"]
#[expect(dead_code, reason = "the harness is shared with the other tests of the dev session")]
mod dev;

use std::net::IpAddr;

use dev::{Harness, body, repo};
use ferrobase::dev::change::FileChange;
use ferrobase::dev::events::{BackendState, Event};
use ferrobase::dev::lan::Lan;
use ferrobase::dev_users::DevUser;
use ferrobase::test_hooks::file_reads;
use ferrobase_build::Platform;
use ferrobase_data::test_id;
use ferrobase_sync::test_support::{Client, HANG_GUARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::{connect_async, tungstenite::Message};

const LOCALHOST: &str = "127.0.0.1";
/// The peer that no test connection has.
const OTHER_PEER: &str = "10.9.9.9";

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

/// A native session whose "LAN" listener answers only `peers`.
async fn start(peers: &[&str]) -> Harness {
    let devices: Vec<IpAddr> = peers.iter().map(|peer| ip(peer)).collect();
    Harness::start_native(&[Platform::Ios], &[], move |options| {
        options.lan = Some(Lan { address: ip(LOCALHOST), devices });
    })
    .await
}

/// The status and the head of one HTTP answer.
struct Answer {
    status: u16,
    head: String,
}

impl Answer {
    /// The values of the header `name` (in any case).
    fn header(&self, name: &str) -> Vec<String> {
        let prefix = format!("{}:", name.to_ascii_lowercase());
        self.head
            .lines()
            .skip(1)
            .filter(|line| line.to_ascii_lowercase().starts_with(&prefix))
            .map(|line| line[prefix.len()..].trim().to_string())
            .collect()
    }
}

/// What a request of a test says.
struct Req<'a> {
    method: &'a str,
    path: &'a str,
    /// `None`: no `Host` header (the request is HTTP/1.0, the only version that hyper accepts with no `Host`).
    host: Option<String>,
    headers: Vec<(&'a str, String)>,
    upgrade: bool,
}

impl<'a> Req<'a> {
    fn get(path: &'a str, port: u16) -> Req<'a> {
        Req { method: "GET", path, host: Some(format!("{LOCALHOST}:{port}")), headers: Vec::new(), upgrade: false }
    }

    fn with(mut self, name: &'a str, value: &str) -> Req<'a> {
        self.headers.push((name, value.to_string()));
        self
    }

    fn host(mut self, host: Option<&str>) -> Req<'a> {
        self.host = host.map(ToString::to_string);
        self
    }

    fn method(mut self, method: &'a str) -> Req<'a> {
        self.method = method;
        self
    }

    fn upgrade(mut self) -> Req<'a> {
        self.upgrade = true;
        self
    }

    fn text(&self) -> String {
        let version = if self.host.is_some() { "1.1" } else { "1.0" };
        let mut text = format!("{} {} HTTP/{version}\r\n", self.method, self.path);
        if let Some(host) = &self.host {
            text.push_str(&format!("Host: {host}\r\n"));
        }
        for (name, value) in &self.headers {
            text.push_str(&format!("{name}: {value}\r\n"));
        }
        if self.upgrade {
            text.push_str(
                "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
            );
        } else {
            text.push_str("Connection: close\r\n");
        }
        text.push_str("Content-Length: 0\r\n\r\n");
        text
    }

    /// Sends the request to `port` and reads the head of the answer.
    async fn send(&self, port: u16) -> Answer {
        let mut stream = tokio::net::TcpStream::connect((LOCALHOST, port)).await.unwrap();
        stream.write_all(self.text().as_bytes()).await.unwrap();
        let mut seen = Vec::new();
        let mut chunk = [0u8; 4096];
        let end = loop {
            if let Some(at) = seen.windows(4).position(|window| window == b"\r\n\r\n") {
                break at;
            }
            let read = tokio::time::timeout(HANG_GUARD, stream.read(&mut chunk)).await.expect("no answer within the hang guard").unwrap();
            assert!(read > 0, "the connection ended before the head: {:?}", String::from_utf8_lossy(&seen));
            seen.extend_from_slice(&chunk[..read]);
        };
        let head = String::from_utf8_lossy(&seen[..end]).to_string();
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        Answer { status, head }
    }
}

/// The status of a plain GET of `path` on `port`.
async fn status(port: u16, path: &str) -> u16 {
    Req::get(path, port).send(port).await.status
}

/// S1: a peer that is not in the list gets 403 on every path, before any file is read and any bundle is made. The
/// session has `--tls` (TLS review, item 8), so the path of the CA certificate is a path that exists.
#[tokio::test]
async fn a_peer_that_is_not_listed_gets_403_on_every_path() {
    let ca_dir = tempfile::tempdir().unwrap();
    let ca = ferrobase::dev::ca::DevCa::load_or_create(&ca_dir.path().join("dev-ca"), time::OffsetDateTime::now_utc()).unwrap();
    let ca_pem = ca.cert_pem().to_string();
    let h = Harness::start_native(&[Platform::Ios], &[], move |options| {
        options.lan = Some(Lan { address: ip(LOCALHOST), devices: vec![ip(OTHER_PEER)] });
        // No HTTPS listener in this test: the routes of `--tls` are what it needs.
        options.tls = Some(ferrobase::dev::session::SessionTls { port: 1, ca_pem });
    })
    .await;
    assert_eq!(status(h.port, ferrobase::dev::tls::CA_PATH).await, 200, "the CA path is not served on loopback");
    let lan = h.lan_port.unwrap();
    let reads = file_reads(&h.app);
    // Every form is sent, and the test lists each one that was not refused (an assert in the loop would stop at the
    // first).
    let absolute = format!("http://{LOCALHOST}:{lan}/status");
    let own_origin = format!("http://{LOCALHOST}:{lan}");
    let mut requests: Vec<(String, Req)> = Vec::new();
    for path in [
        "/",
        "/status",
        "//status",
        "/%2e%2e/status",
        "/index.bundle?platform=ios",
        "/index.map?platform=ios",
        "/assets/x?platform=ios",
        "/__ferrobase/dev/payload/2/x",
        "/__ferrobase/dev/payload/1/x",
        "/__ferrobase/dev/client.js",
        "/__ferrobase/dev/lazy?id=x&client=y",
        ferrobase::dev::tls::CA_PATH,
        "/api/notes",
        "/symbolicate",
        "/open-stack-frame",
        "/json/list",
        "/inspector/device",
        absolute.as_str(),
    ] {
        requests.push((format!("GET {path}"), Req::get(path, lan)));
    }
    for (method, path) in [
        ("POST", "/symbolicate"),
        ("POST", "/message"),
        ("POST", "/__ferrobase/dev/ws"),
        ("POST", "/open-url"),
        ("OPTIONS", "/"),
        ("HEAD", "/status"),
        ("CONNECT", "127.0.0.1:1"),
    ] {
        requests.push((format!("{method} {path}"), Req::get(path, lan).method(method)));
    }
    for path in ["/ws", "/__ferrobase/dev/ws", "/message", "/hot"] {
        requests.push((format!("upgrade {path}"), Req::get(path, lan).upgrade()));
        requests.push((format!("upgrade with its own origin {path}"), Req::get(path, lan).upgrade().with("Origin", &own_origin)));
    }
    let mut not_refused = Vec::new();
    for (name, request) in &requests {
        let got = request.send(lan).await.status;
        if got != 403 {
            not_refused.push(format!("{name} -> {got}"));
        }
    }
    assert!(requests.len() >= 30, "{} forms", requests.len());
    assert!(not_refused.is_empty(), "forms of an unlisted peer that got no 403: {not_refused:?}");
    assert_eq!(file_reads(&h.app), reads, "a refused request read a file");
    // The first `bundle` event is the one of a request that was served: a refused request made none.
    let response = h.get_with("/index.bundle?platform=ios&dev=true", Some("multipart/mixed")).await;
    assert_eq!(response.status(), 200);
    drop(body(response).await);
    let mut h = h;
    loop {
        if let Event::Bundle { multipart, .. } = h.event().await {
            assert!(multipart, "a plain bundle answer came before: a refused request was served");
            break;
        }
    }
}

/// A peer in the list passes with the LAN host.
#[tokio::test]
async fn a_listed_peer_passes_with_the_lan_host() {
    let h = start(&[LOCALHOST]).await;
    let lan = h.lan_port.unwrap();
    assert_eq!(status(lan, "/status").await, 200);
    assert_eq!(status(lan, "/index.bundle?platform=ios&dev=true").await, 200);
}

/// S2: the `Host` must be the LAN address with the port of the listener.
#[tokio::test]
async fn the_lan_host_must_be_the_lan_address() {
    let h = start(&[LOCALHOST]).await;
    let lan = h.lan_port.unwrap();
    for host in [
        format!("localhost:{lan}"),
        format!("10.0.2.2:{lan}"),
        format!("evil.example:{lan}"),
        format!("{LOCALHOST}:{}", h.port),
        LOCALHOST.to_string(),
    ] {
        let answer = Req::get("/status", lan).host(Some(&host)).send(lan).await;
        assert_eq!(answer.status, 403, "Host: {host}");
    }
    assert_eq!(Req::get("/status", lan).host(None).send(lan).await.status, 403, "no Host");
}

/// S4: the browser rules hold on each listener, and an origin of one listener is foreign on the other.
#[tokio::test]
async fn the_browser_rules_hold_on_each_listener() {
    let h = start(&[LOCALHOST]).await;
    let lan = h.lan_port.unwrap();
    for (port, other) in [(h.port, lan), (lan, h.port)] {
        let refused = [
            ("Origin", "http://evil.example".to_string()),
            ("Origin", format!("http://{LOCALHOST}:{other}")),
            ("Sec-Fetch-Site", "cross-site".to_string()),
            ("Sec-Fetch-Site", "same-site".to_string()),
        ];
        for (name, value) in refused {
            let answer = Req::get("/status", port).with(name, &value).send(port).await;
            assert_eq!(answer.status, 403, "port {port}, {name}: {value}");
            assert_eq!(answer.header("cross-origin-resource-policy"), ["same-origin"], "{name}: {value}");
            assert_eq!(answer.header("x-content-type-options"), ["nosniff"], "{name}: {value}");
            assert!(answer.header("access-control-allow-origin").is_empty(), "{name}: {value}");
        }
        let own = Req::get("/status", port).with("Origin", &format!("http://{LOCALHOST}:{port}")).send(port).await;
        assert_eq!(own.status, 200, "the own origin of port {port}");
        assert_eq!(own.header("cross-origin-resource-policy"), ["same-origin"]);
        assert!(own.header("access-control-allow-origin").is_empty());
    }
}

/// The secret rules of spec 9 hold on the LAN listener as on the loopback listener.
#[tokio::test]
async fn the_secret_rules_hold_on_the_lan_listener() {
    let h = start(&[LOCALHOST]).await;
    let lan = h.lan_port.unwrap();
    let (head, _) = h.bundle("ios").await;
    let (mut socket, _) = connect_async(format!("ws://{LOCALHOST}:{lan}/__ferrobase/dev/ws")).await.unwrap();
    let hello = json!({
        "t": "hello", "client": head["client"], "session": head["session"], "build": head["build"], "platform": "ios",
    });
    socket.send(Message::text(hello.to_string())).await.unwrap();
    let code = loop {
        match tokio::time::timeout(HANG_GUARD, socket.next()).await.expect("no close within the hang guard") {
            Some(Ok(Message::Close(close))) => break close.map(|close| u16::from(close.code)),
            Some(Ok(Message::Text(text))) => panic!("a frame for a hello with no secret: {text}"),
            Some(Ok(_)) => {}
            Some(Err(_)) | None => break None,
        }
    };
    assert_eq!(code, Some(4003));
    // The web engine is number 1; the iOS engine is number 2.
    assert_eq!(status(lan, "/__ferrobase/dev/payload/2/x").await, 403, "a native payload with no secret header");
    let with_secret = Req::get("/__ferrobase/dev/payload/2/x", lan).with("x-ferrobase-dev-secret", head["secret"].as_str().unwrap());
    assert_ne!(with_secret.send(lan).await.status, 403, "the secret of the head line is the key");
}

/// What a socket does after a `hello`: the first frame (`Some(text)`), the close code (`Err(Some(code))`), or the end.
async fn first_answer(
    socket: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
) -> Result<String, Option<u16>> {
    loop {
        match tokio::time::timeout(HANG_GUARD, socket.next()).await.expect("no answer within the hang guard") {
            Some(Ok(Message::Close(close))) => return Err(close.map(|close| u16::from(close.code))),
            Some(Ok(Message::Text(text))) => return Ok(text.to_string()),
            Some(Ok(_)) => {}
            Some(Err(_)) | None => return Err(None),
        }
    }
}

/// Review of Task 29: the LAN listener serves phones only. The device list guards it, and the secret only stops a
/// client that never had a bundle of this session: a `hello` of a web page (no `platform`) is refused there even
/// with the right session and build.
#[tokio::test]
async fn a_web_hello_is_refused_on_the_lan_listener() {
    let h = start(&[LOCALHOST]).await;
    let lan = h.lan_port.unwrap();
    let (head, _) = h.bundle("ios").await;
    let hello = json!({ "t": "hello", "client": head["client"], "session": head["session"], "build": 1 });
    let (mut socket, _) = connect_async(format!("ws://{LOCALHOST}:{lan}/__ferrobase/dev/ws")).await.unwrap();
    socket.send(Message::text(hello.to_string())).await.unwrap();
    let answer = first_answer(&mut socket).await;
    assert!(answer.is_err(), "a web hello got a frame on the LAN listener: {answer:?}");
    // The loopback listener still serves a web page.
    let (mut web, _) = connect_async(format!("ws://{LOCALHOST}:{}/__ferrobase/dev/ws", h.port)).await.unwrap();
    web.send(Message::text(hello.to_string())).await.unwrap();
    let answer = first_answer(&mut web).await;
    assert!(answer.is_ok(), "the web hello was refused on the loopback listener: {answer:?}");
}

/// A web payload is refused on the LAN listener, also with the secret of a phone.
#[tokio::test]
async fn a_web_payload_is_refused_on_the_lan_listener() {
    let h = start(&[LOCALHOST]).await;
    let (lan, loopback) = (h.lan_port.unwrap(), h.port);
    let (head, _) = h.bundle("ios").await;
    let secret = head["secret"].as_str().unwrap();
    let on_lan = Req::get("/__ferrobase/dev/payload/1/x", lan).with("x-ferrobase-dev-secret", secret).send(lan).await;
    assert_eq!(on_lan.status, 403, "the web payload on the LAN listener");
    // The same path on the loopback listener is a path of a kept web engine with no such file: 404, not 403.
    assert_eq!(status(loopback, "/__ferrobase/dev/payload/1/x").await, 404);
}

/// The tests of the sync socket use the example app, which has a backend.
fn example() -> std::path::PathBuf {
    repo().join("example")
}

async fn start_backend() -> Harness {
    Harness::start(&example(), &[], |options| {
        options.dev_users = ["alice"].map(|user| DevUser::parse(&test_id(user)).unwrap()).to_vec();
        options.lan = Some(Lan { address: ip(LOCALHOST), devices: vec![ip(LOCALHOST)] });
    })
    .await
}

/// The refusal of an upgrade of `/ws` on `port` with `origin`: `None` when it was let in.
async fn ws_refusal(port: u16, origin: &str) -> Option<u16> {
    let answer = tokio::time::timeout(HANG_GUARD, Client::try_connect_raw(port, Some(origin)));
    answer.await.expect("hang guard: the upgrade of /ws got no answer").err()
}

/// The `/ws` of each listener takes the origin of its own listener, and refuses the origin of the other.
async fn each_listener_takes_its_own_origin(h: &Harness) {
    let (loopback, lan) = (h.port, h.lan_port.unwrap());
    let (loopback_origin, lan_origin) = (format!("http://{LOCALHOST}:{loopback}"), format!("http://{LOCALHOST}:{lan}"));
    assert_eq!(ws_refusal(loopback, &loopback_origin).await, None, "the loopback origin on the loopback listener");
    assert_eq!(ws_refusal(lan, &lan_origin).await, None, "the LAN origin on the LAN listener");
    assert_eq!(ws_refusal(lan, &loopback_origin).await, Some(403), "the loopback origin on the LAN listener");
    assert_eq!(ws_refusal(loopback, &lan_origin).await, Some(403), "the LAN origin on the loopback listener");
}

#[tokio::test]
async fn a_sync_upgrade_on_the_lan_listener_takes_the_lan_origin_only() {
    let h = start_backend().await;
    let lan = h.lan_port.unwrap();
    assert_eq!(ws_refusal(lan, &format!("http://{LOCALHOST}:{lan}")).await, None);
    assert_eq!(ws_refusal(lan, &format!("http://{LOCALHOST}:{}", h.port)).await, Some(403));
}

#[tokio::test]
async fn the_origin_of_the_lan_listener_is_refused_on_the_loopback_listeners_ws() {
    let h = start_backend().await;
    let lan = h.lan_port.unwrap();
    assert_eq!(ws_refusal(h.port, &format!("http://{LOCALHOST}:{lan}")).await, Some(403));
    assert_eq!(ws_refusal(h.port, &format!("http://{LOCALHOST}:{}", h.port)).await, None);
}

#[tokio::test]
async fn the_hub_of_a_restarted_backend_has_the_union_again() {
    let mut h = start_backend().await;
    each_listener_takes_its_own_origin(&h).await;
    let server: FileChange = {
        let text = h.read("packages/notes/server.ts");
        assert!(text.contains("return { ...row, title }"));
        h.write("packages/notes/server.ts", &text.replace("return { ...row, title }", "return { ...row, title: 'NEW:' + title }"))
    };
    h.send_one(server);
    loop {
        if let Event::Backend { state, .. } = h.event().await {
            assert_eq!(state, BackendState::Restarted);
            break;
        }
    }
    each_listener_takes_its_own_origin(&h).await;
}

/// A forwarding header never changes the peer: the guard reads the address of the connection.
#[tokio::test]
async fn no_forwarded_header_changes_the_peer() {
    let h = start(&[OTHER_PEER]).await;
    let lan = h.lan_port.unwrap();
    for (name, value) in [("X-Forwarded-For", OTHER_PEER), ("Forwarded", "for=10.9.9.9"), ("X-Real-IP", OTHER_PEER)] {
        let answer = Req::get("/status", lan).with(name, value).send(lan).await;
        assert_eq!(answer.status, 403, "{name}");
    }
    // The other way: a listed peer is not refused for a forwarded address that is not listed.
    let h = start(&[LOCALHOST]).await;
    let lan = h.lan_port.unwrap();
    let answer = Req::get("/status", lan).with("X-Forwarded-For", "8.8.8.8").send(lan).await;
    assert_eq!(answer.status, 200);
}
