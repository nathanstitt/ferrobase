//! The dev socket (`docs/specs/2026-12-07-build-5d-web-dev-design.md`, section 13): `hello`, the frames of a page, the
//! limits, and the checks of an upgrade. Each test serves `Clients::upgrade` on a port of its own and waits on frames
//! and events, never on time (`HANG_GUARD` is a failure, not a wait).
use crate::dev::held_first;
use crate::log_lines::test_log;

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Router,
    extract::{ConnectInfo, WebSocketUpgrade},
    http::HeaderMap,
    routing::get,
};
use ferrobase::dev::clients::{CLOSE_BEHIND, ClientEvent, Clients, MAX_HELD_LAZY, MAX_HELD_LAZY_PER_PAGE, PAGE_QUEUE, PageState, PageWait};
use ferrobase::dev::frames::{
    ClientPlatform, ErrorBody, ErrorKind, MAX_CLIENT_FRAME, MAX_DEV_SOCKETS, MAX_LOG_MESSAGE, PageError, ServerFrame,
};
use ferrobase::dev::guard::Lists;
use ferrobase::dev::native_log::LOG_LINES_PER_WINDOW;
use ferrobase::dev::rules::Action;
use ferrobase::dev::secret::SessionSecret;
use ferrobase_build::Diagnostic;
use ferrobase_sync::test_support::HANG_GUARD;
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{net::TcpStream, sync::mpsc::Receiver};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest, http::HeaderValue},
};

const SESSION: &str = "s-1";
const PAGE_A: &str = "0b7f3c4e-2d1a-4c55-9a7e-1f2b3c4d5e6f";
const PAGE_B: &str = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";

/// A server with one `Clients` on a port of its own.
struct Server {
    port: u16,
    clients: Arc<Clients>,
    events: Receiver<ClientEvent>,
}

impl Server {
    async fn start() -> Server {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let secret = Arc::new(SessionSecret::new().unwrap());
        let (clients, events) = Clients::new(SESSION.to_string(), secret);
        let handler = clients.clone();
        let lists = Arc::new(Lists::loopback(port, false));
        let router = Router::new().route(
            "/__ferrobase/dev/ws",
            get(move |ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, upgrade: WebSocketUpgrade| {
                let clients = handler.clone();
                let lists = lists.clone();
                async move { clients.upgrade(&lists, headers, peer.ip(), upgrade).await }
            }),
        );
        ferrobase_log::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await });
        Server { port, clients, events }
    }

    /// The next event of the sockets.
    async fn event(&mut self) -> ClientEvent {
        tokio::time::timeout(HANG_GUARD, self.events.recv()).await.expect("no event within the hang guard").expect("the events ended")
    }

    async fn socket(&self) -> DevSocket {
        self.socket_with_origin(None).await.unwrap()
    }

    async fn socket_with_origin(&self, origin: Option<&str>) -> Result<DevSocket, u16> {
        let mut request = format!("ws://127.0.0.1:{}/__ferrobase/dev/ws", self.port).into_client_request().unwrap();
        if let Some(origin) = origin {
            request.headers_mut().insert("origin", HeaderValue::from_str(origin).unwrap());
        }
        match connect_async(request).await {
            Ok((socket, _)) => Ok(DevSocket { socket }),
            Err(Error::Http(response)) => Err(response.status().as_u16()),
            Err(other) => panic!("the upgrade failed: {other}"),
        }
    }

    /// A socket after `hello` of the current build and its `ready`, and the `Joined` event.
    async fn joined(&mut self, client: &str) -> DevSocket {
        let mut socket = self.socket().await;
        socket.hello(client, SESSION, 1).await;
        assert_eq!(socket.next().await, json!({"t": "ready", "build": 1}));
        match self.event().await {
            ClientEvent::Joined { client: joined, .. } => assert_eq!(joined, client),
            other => panic!("not Joined: {other:?}"),
        }
        socket
    }
}

struct DevSocket {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl DevSocket {
    async fn send(&mut self, frame: Value) {
        self.send_text(frame.to_string()).await;
    }

    async fn send_text(&mut self, text: String) {
        self.socket.send(Message::text(text)).await.unwrap();
    }

    async fn hello(&mut self, client: &str, session: &str, build: u64) {
        self.send(json!({"t": "hello", "client": client, "session": session, "build": build})).await;
    }

    /// The next text frame; panics on a close.
    async fn next(&mut self) -> Value {
        loop {
            let frame = tokio::time::timeout(HANG_GUARD, self.socket.next())
                .await
                .expect("no frame within the hang guard")
                .expect("the socket closed")
                .expect("the socket failed");
            match frame {
                Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("not a text frame: {other:?}"),
            }
        }
    }

    /// True when the server closes the socket with no text frame first.
    async fn closed(&mut self) -> bool {
        loop {
            let frame = tokio::time::timeout(HANG_GUARD, self.socket.next()).await.expect("no close within the hang guard");
            match frame {
                None | Some(Err(_) | Ok(Message::Close(_))) => return true,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(other)) => panic!("a frame before the close: {other:?}"),
            }
        }
    }
}

fn build_error() -> ErrorBody {
    ErrorBody {
        kind: ErrorKind::Build,
        errors: vec![PageError { diagnostic: Diagnostic::new("syntax_error", "Unexpected token"), source: Vec::new(), frame: None }],
    }
}

#[tokio::test]
async fn a_hello_of_the_current_build_is_registered_and_gets_ready() {
    let mut server = Server::start().await;
    let socket = server.joined(PAGE_A).await;
    assert_eq!(server.clients.ids(), [PAGE_A]);
    assert_eq!(server.clients.session(), SESSION);
    // A closed socket is a page that is gone: the loop removes it from the engine (`remove_client`).
    drop(socket);
    match server.event().await {
        ClientEvent::Gone { client, left, .. } => assert_eq!((client.as_str(), left), (PAGE_A, false)),
        other => panic!("not Gone: {other:?}"),
    }
    assert!(server.clients.ids().is_empty());
}

/// Final review, item 1: a page that closes its socket with 1001 ("going away"), as a browser does when it unloads the
/// page, has left; a socket that ends in any other way is a page that can come back with its id (D34).
#[tokio::test]
async fn a_close_with_going_away_is_a_page_that_left() {
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
    let mut server = Server::start().await;
    for (page, code, left) in [(PAGE_A, CloseCode::Away, true), (PAGE_B, CloseCode::Normal, false)] {
        let mut socket = server.joined(page).await;
        socket.socket.close(Some(CloseFrame { code, reason: "".into() })).await.unwrap();
        match server.event().await {
            ClientEvent::Gone { client, left: gone_left, .. } => assert_eq!((client.as_str(), gone_left), (page, left), "{code}"),
            other => panic!("not Gone: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_ready_frame_has_the_current_error() {
    let server = Server::start().await;
    server.clients.set_state(ClientPlatform::Web, PageState { build: 1, error: Some(build_error()), route_errors: Default::default() });
    let mut socket = server.socket().await;
    socket.hello(PAGE_A, SESSION, 1).await;
    let ready = socket.next().await;
    assert_eq!((ready["t"].as_str(), ready["build"].as_u64()), (Some("ready"), Some(1)), "{ready}");
    assert_eq!(ready["error"]["kind"], "build", "{ready}");
    assert_eq!(ready["error"]["errors"][0]["code"], "syntax_error", "{ready}");
}

#[tokio::test]
async fn a_hello_with_an_old_build_gets_reload() {
    let mut server = Server::start().await;
    server.clients.set_state(ClientPlatform::Web, PageState { build: 5, error: None, route_errors: Default::default() });
    let mut old = server.socket().await;
    old.hello(PAGE_A, SESSION, 3).await;
    assert_eq!(old.next().await, json!({"t": "reload", "build": 5, "reason": "another build"}));
    // The page of the old build is not registered: the next event is the `Joined` of a good page.
    let mut good = server.socket().await;
    good.hello(PAGE_B, SESSION, 5).await;
    assert_eq!(good.next().await, json!({"t": "ready", "build": 5}));
    match server.event().await {
        ClientEvent::Joined { client, .. } => assert_eq!(client, PAGE_B),
        other => panic!("not the Joined of the good page: {other:?}"),
    }
    assert_eq!(server.clients.ids(), [PAGE_B]);
}

#[tokio::test]
async fn a_hello_of_another_session_gets_reload() {
    let mut server = Server::start().await;
    let mut other = server.socket().await;
    other.hello(PAGE_A, "s-0", 1).await;
    assert_eq!(other.next().await, json!({"t": "reload", "build": 1, "reason": "another session"}));
    let _good = server.joined(PAGE_B).await;
    assert_eq!(server.clients.ids(), [PAGE_B]);
}

#[tokio::test]
async fn delivered_and_applied_reach_the_loop() {
    let mut server = Server::start().await;
    let mut socket = server.joined(PAGE_A).await;
    socket.send(json!({"t": "delivered", "file": "hmr_patch_1.js"})).await;
    match server.event().await {
        ClientEvent::Delivered { client, file, .. } => assert_eq!((client.as_str(), file.as_str()), (PAGE_A, "hmr_patch_1.js")),
        other => panic!("not Delivered: {other:?}"),
    }
    socket.send(json!({"t": "applied", "build": 2, "result": "refresh"})).await;
    match server.event().await {
        ClientEvent::Applied { client, build, result, .. } => assert_eq!((client.as_str(), build, result), (PAGE_A, 2, Action::Refresh)),
        other => panic!("not Applied: {other:?}"),
    }
}

/// Review 13, item 2: a `log` frame is text of the app. One that does not parse (a lone surrogate, a level that is not
/// known, a message over the limit) is dropped with one warn line, and the socket stays open; a good one too stays open.
#[tokio::test]
async fn a_log_frame_that_does_not_parse_is_dropped_and_the_socket_stays_open() {
    let mut server = Server::start().await;
    let mut socket = server.joined(PAGE_A).await;
    let long = "a".repeat(MAX_LOG_MESSAGE + 1);
    for text in [
        r#"{"t":"log","level":"log","message":"\ud83d"}"#.to_string(),
        r#"{"t":"log","level":"trace","message":"m"}"#.to_string(),
        json!({"t": "log", "level": "log", "message": long}).to_string(),
        json!({"t": "log", "level": "warn", "message": "good"}).to_string(),
    ] {
        socket.send_text(text).await;
    }
    socket.send(json!({"t": "delivered", "file": "hmr_patch_1.js"})).await;
    match server.event().await {
        ClientEvent::Log { message, .. } => assert_eq!(message, "good"),
        other => panic!("not the Log of the good frame: {other:?}"),
    }
    match server.event().await {
        ClientEvent::Delivered { file, .. } => assert_eq!(file, "hmr_patch_1.js"),
        other => panic!("not Delivered: {other:?}"),
    }
    assert_eq!(server.clients.ids(), [PAGE_A]);
}

/// Review 14, item 1: the line of a `log` frame that does not parse is a fixed text, with no text of the frame or of the
/// parser: a frame cannot put a line end, an escape or a bidi control on stderr (the reviewer's frames).
#[tokio::test]
async fn the_line_of_a_log_frame_that_does_not_parse_has_no_text_of_the_frame() {
    let capture = test_log("dev_socket::the_line_of_a_log_frame_that_does_not_parse_has_no_text_of_the_frame");
    let mut server = Server::start().await;
    let mut socket = server.joined(PAGE_A).await;
    for text in [
        "{\"t\":\"log\",\"level\":\"x\\nFAKE: second line \\u001b[31mred\",\"message\":\"m\"}",
        "{\"t\":\"log\",\"level\":\"log\",\"message\":\"m\",\"x\\u001b]0;title\\u0007\\n\\u202eevil\":1}",
        "{\"t\":\"log\",\"level\":\"log\",\"message\":\"\\ud800\"}",
        "{\"t\":\"log\",\"level\":\"log\"}",
        "{\"t\":\"log\",\"level\":\"log\",\"message\":7}",
    ] {
        socket.send_text(text.to_string()).await;
    }
    socket.send(json!({"t": "delivered", "file": "hmr_patch_1.js"})).await;
    match server.event().await {
        ClientEvent::Delivered { file, .. } => assert_eq!(file, "hmr_patch_1.js"),
        other => panic!("not Delivered: {other:?}"),
    }
    let log = capture.text();
    let lines: Vec<&str> = log.lines().filter(|line| line.contains("does not parse")).collect();
    assert_eq!(lines.len(), 5, "{log}");
    for forbidden in ["FAKE", "\u{1b}", "\u{202e}", "evil", "title", "unknown", "expected"] {
        assert!(!log.contains(forbidden), "{forbidden:?} in {log}");
    }
}

/// The first bad-log-frame line of the server text: the reviewer's first frame.
const BAD_LOG_FRAME: &str = "{\"t\":\"log\",\"level\":\"x\",\"message\":\"m\"}";

/// A server and a page that sends `count` `log` frames that do not parse, then `delivered`; ends when the server took
/// the `delivered` frame, so each line of the bad frames is written.
async fn send_bad_log_frames(count: usize) {
    let mut server = Server::start().await;
    let mut socket = server.joined(PAGE_A).await;
    for _ in 0..count {
        socket.send_text(BAD_LOG_FRAME.to_string()).await;
    }
    socket.send(json!({"t": "delivered", "file": "hmr_patch_1.js"})).await;
    match server.event().await {
        ClientEvent::Delivered { file, .. } => assert_eq!(file, "hmr_patch_1.js"),
        other => panic!("not Delivered: {other:?}"),
    }
}

/// Review 15, item 2: the cause of the flaky test above. `tracing` caches the interest of a call site at its first hit.
/// While only one subscriber is registered (a scoped capture of one test thread), that cache asks the default of the
/// thread that hits the site first: a thread with no subscriber (another test) caches "never", and the capture then
/// misses its own line. The order here is that of the parallel runs that failed: the capture starts, another thread
/// hits the warn line, then the test's own thread. With a scoped subscriber (`set_default`) this test failed
/// (`left: 0 right: 1`); the log of the tests (`crate::log_lines`) is one global subscriber. The other thread is
/// detached: it is not in the span of this test, as the thread of another test.
#[tokio::test]
async fn a_warning_that_another_thread_hit_first_is_in_the_capture() {
    let capture = test_log("dev_socket::a_warning_that_another_thread_hit_first_is_in_the_capture");
    ferrobase_log::thread("another-test")
        .spawn_detached(|| {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(send_bad_log_frames(1));
        })
        .unwrap()
        .join()
        .unwrap();
    send_bad_log_frames(1).await;
    let log = capture.text();
    assert_eq!(log.lines().filter(|line| line.contains("does not parse")).count(), 1, "{log}");
}

/// Review 15, item 2: the line of a `log` frame that does not parse counts in the rate limit of the `log` lines (at most
/// 200 in one window of 1 s for a client). Twice the limit and more frames come within much less than 2 windows, so
/// some lines are dropped; with no limit, each frame has its line.
#[tokio::test]
async fn the_lines_of_log_frames_that_do_not_parse_are_rate_limited() {
    let capture = test_log("dev_socket::the_lines_of_log_frames_that_do_not_parse_are_rate_limited");
    let frames = 2 * LOG_LINES_PER_WINDOW as usize + 10;
    send_bad_log_frames(frames).await;
    let log = capture.text();
    let lines = log.lines().filter(|line| line.contains("does not parse")).count();
    assert!(lines > 0, "{log:.500}");
    assert!(lines < frames, "each of the {frames} frames that do not parse has its line: the rate limit does not count them");
}

/// A socket that `refused` closes, and the page that it had joined is gone.
async fn closes_after_join(text: String) {
    let mut server = Server::start().await;
    let mut socket = server.joined(PAGE_A).await;
    socket.send_text(text).await;
    assert!(socket.closed().await);
    match server.event().await {
        ClientEvent::Gone { client, .. } => assert_eq!(client, PAGE_A),
        other => panic!("not Gone: {other:?}"),
    }
}

#[tokio::test]
async fn a_frame_that_does_not_parse_closes_the_socket() {
    closes_after_join(json!({"t": "run"}).to_string()).await;
}

#[tokio::test]
async fn a_frame_over_64_kib_closes_the_socket() {
    let file = "x".repeat(MAX_CLIENT_FRAME);
    closes_after_join(json!({"t": "delivered", "file": file}).to_string()).await;
}

#[tokio::test]
async fn a_second_hello_closes_the_socket() {
    closes_after_join(json!({"t": "hello", "client": PAGE_A, "session": SESSION, "build": 1}).to_string()).await;
}

#[tokio::test]
async fn a_frame_before_hello_that_is_not_hello_closes_the_socket() {
    let mut server = Server::start().await;
    let mut socket = server.socket().await;
    socket.send(json!({"t": "delivered", "file": "hmr_patch_1.js"})).await;
    assert!(socket.closed().await);
    // No event came from that socket: the first event is the `Joined` of the next page.
    let _good = server.joined(PAGE_B).await;
}

/// Required by the review of Task 12: a client id is a UUID. Any other text (the observer's id too) closes the socket
/// and registers nothing.
#[tokio::test]
async fn a_hello_whose_client_is_no_uuid_closes_the_socket() {
    let mut server = Server::start().await;
    for client in [
        "ferrobase-observer",
        "c1",
        "",
        "0B7F3C4E-2D1A-4C55-9A7E-1F2B3C4D5E6F-",
        "0b7f3c4e2d1a4c559a7e1f2b3c4d5e6f",
        "0b7f3c4e-2d1a-4c55-9a7e-1f2b3c4d5e6g",
    ] {
        let mut socket = server.socket().await;
        socket.hello(client, SESSION, 1).await;
        assert!(socket.closed().await, "{client:?}");
    }
    let _good = server.joined(PAGE_B).await;
    assert_eq!(server.clients.ids(), [PAGE_B]);
}

#[tokio::test]
async fn the_33rd_socket_gets_503() {
    let server = Server::start().await;
    let mut open = Vec::new();
    for _ in 0..MAX_DEV_SOCKETS {
        open.push(server.socket().await);
    }
    assert_eq!(server.socket_with_origin(None).await.err(), Some(503));
    // A socket that closes gives its place back.
    let mut first = open.remove(0);
    first.socket.close(None).await.unwrap();
    assert!(first.closed().await);
    tokio::time::timeout(HANG_GUARD, server.clients.until_sockets(MAX_DEV_SOCKETS - 1)).await.expect("the closed socket kept its place");
    assert!(server.socket_with_origin(None).await.is_ok());
}

#[tokio::test]
async fn an_upgrade_with_another_origin_gets_403() {
    let server = Server::start().await;
    for origin in ["http://evil.com", "http://localhost:1", &format!("http://localhost.evil.com:{}", server.port)] {
        assert_eq!(server.socket_with_origin(Some(origin)).await.err(), Some(403), "{origin}");
    }
    assert!(server.socket_with_origin(Some(&format!("http://localhost:{}", server.port))).await.is_ok());
}

#[tokio::test]
async fn with_no_origin_it_is_let_in() {
    let mut server = Server::start().await;
    let _socket = server.joined(PAGE_A).await;
}

#[tokio::test]
async fn a_send_to_one_page_reaches_only_that_page() {
    let mut server = Server::start().await;
    let mut a = server.joined(PAGE_A).await;
    let mut b = server.joined(PAGE_B).await;
    assert_eq!(server.clients.ids(), [PAGE_A, PAGE_B]);
    assert!(server.clients.send(PAGE_B, ServerFrame::Reload { build: 2, reason: "for b".into() }));
    assert!(server.clients.send(PAGE_A, ServerFrame::Reload { build: 2, reason: "for a".into() }));
    assert_eq!(b.next().await["reason"], "for b");
    assert_eq!(a.next().await["reason"], "for a");
    assert!(!server.clients.send("1b7f3c4e-2d1a-4c55-9a7e-1f2b3c4d5e6f", ServerFrame::Reload { build: 2, reason: "x".into() }));
}

/// Review of Task 22 (item 2): a socket that sends no `hello` closes at the limit, and gives its place back. The test
/// fires the limit (`fire_hello_limit`); it does not wait for a time.
#[tokio::test]
async fn a_socket_with_no_hello_closes_at_the_hello_limit() {
    let mut server = Server::start().await;
    let mut silent = server.socket().await;
    server.clients.fire_hello_limit();
    assert!(silent.closed().await);
    tokio::time::timeout(HANG_GUARD, server.clients.until_sockets(0)).await.expect("the silent socket kept its place");
    // No event came from that socket.
    let _good = server.joined(PAGE_B).await;
}

/// Review of Task 22 (item 3): the queue of a page is bounded. A page that falls behind by more than `PAGE_QUEUE`
/// frames gets no more frames; its socket closes with `CLOSE_BEHIND`, which makes the shell reload.
#[tokio::test]
async fn a_page_that_falls_behind_closes_with_the_reload_code() {
    let mut server = Server::start().await;
    let mut socket = server.joined(PAGE_A).await;
    // The socket's task takes no frame from the queue while the test holds the frames: the queue fills.
    server.clients.hold_frames(true);
    let sent = (0..=PAGE_QUEUE).filter(|n| server.clients.send(PAGE_A, ServerFrame::Reload { build: 1, reason: n.to_string() })).count();
    assert_eq!(sent, PAGE_QUEUE);
    let code = loop {
        let frame = tokio::time::timeout(HANG_GUARD, socket.socket.next()).await.expect("no close within the hang guard");
        match frame {
            Some(Ok(Message::Close(Some(close)))) => break u16::from(close.code),
            Some(Ok(Message::Text(_) | Message::Ping(_) | Message::Pong(_))) => {}
            other => panic!("not a close with a code: {other:?}"),
        }
    };
    assert_eq!(code, CLOSE_BEHIND);
    match server.event().await {
        ClientEvent::Gone { client, .. } => assert_eq!(client, PAGE_A),
        other => panic!("not Gone: {other:?}"),
    }
}

/// Review of Task 22 (items 4 and 5): a page whose socket closed can connect again with its own id; the events come
/// in the order `Joined`, `Gone`, `Joined`, and the page is registered at the end.
#[tokio::test]
async fn a_page_connects_again_with_its_own_id() {
    let mut server = Server::start().await;
    let first = server.joined(PAGE_A).await;
    drop(first);
    match server.event().await {
        ClientEvent::Gone { client, .. } => assert_eq!(client, PAGE_A),
        other => panic!("not Gone: {other:?}"),
    }
    let _again = server.joined(PAGE_A).await;
    assert_eq!(server.clients.ids(), [PAGE_A]);
}

/// The result of a wait of `Clients::wait_for_page` that ended, within the hang guard.
async fn waited(wait: impl Future<Output = PageWait>) -> PageWait {
    tokio::time::timeout(HANG_GUARD, wait).await.expect("the wait did not end within the hang guard")
}

/// NB-3: a lazy request waits for the `hello` of its id; the `hello` ends the wait with `Joined`.
#[tokio::test]
async fn lazy_hold_a_hello_after_the_wait_joins() {
    let mut server = Server::start().await;
    let clients = server.clients.clone();
    let wait = clients.wait_for_page(PAGE_A);
    tokio::pin!(wait);
    held_first(&clients, 1, wait.as_mut()).await;
    let _page = server.joined(PAGE_A).await;
    assert_eq!(waited(wait).await, PageWait::Joined);
}

/// NB-3: ids are compared exactly. The `hello` of another id ends no wait; the limit ends it.
#[tokio::test]
async fn lazy_hold_a_hello_of_another_id_ends_no_hold() {
    let mut server = Server::start().await;
    let clients = server.clients.clone();
    let wait = clients.wait_for_page(PAGE_A);
    tokio::pin!(wait);
    held_first(&clients, 1, wait.as_mut()).await;
    let _other = server.joined(PAGE_B).await;
    clients.fire_lazy_hold_limit();
    assert_eq!(waited(wait).await, PageWait::Limit);
}

/// NB-3: a refused `hello` of the id (another session, another build) ends each wait of the id at once: the page
/// reloads with another id. No limit is fired.
#[tokio::test]
async fn lazy_hold_a_hello_of_another_session_or_build_ends_it_at_once() {
    for (session, build) in [("another", 1), (SESSION, 7)] {
        let server = Server::start().await;
        let clients = server.clients.clone();
        let first = clients.wait_for_page(PAGE_A);
        let second = clients.wait_for_page(PAGE_A);
        tokio::pin!(first, second);
        held_first(&clients, 1, first.as_mut()).await;
        held_first(&clients, 2, second.as_mut()).await;
        let mut socket = server.socket().await;
        socket.hello(PAGE_A, session, build).await;
        assert_eq!(socket.next().await["t"], "reload", "{session} {build}");
        assert_eq!((waited(first).await, waited(second).await), (PageWait::Refused, PageWait::Refused), "{session} {build}");
    }
}

/// NB-3: the end of the session ends each wait with `Closed` (503).
#[tokio::test]
async fn lazy_hold_close_all_ends_each_hold() {
    let server = Server::start().await;
    let clients = server.clients.clone();
    let wait = clients.wait_for_page(PAGE_A);
    tokio::pin!(wait);
    held_first(&clients, 1, wait.as_mut()).await;
    clients.close_all();
    assert_eq!(waited(wait).await, PageWait::Closed);
}

/// NB-3: at most `MAX_HELD_LAZY_PER_PAGE` waits of one id and `MAX_HELD_LAZY` in all; one more is `Full` at once.
#[tokio::test]
async fn lazy_hold_counts_are_capped() {
    let server = Server::start().await;
    let clients = server.clients.clone();
    let others: Vec<String> = (1..MAX_HELD_LAZY / MAX_HELD_LAZY_PER_PAGE).map(|n| format!("{n:08x}-0000-4000-8000-000000000000")).collect();
    let ids: Vec<&str> = std::iter::once(PAGE_A).chain(others.iter().map(String::as_str)).collect();
    let mut waits = Vec::new();
    for (at, id) in ids.iter().enumerate() {
        for _ in 0..MAX_HELD_LAZY_PER_PAGE {
            let mut wait = Box::pin(clients.wait_for_page(id));
            held_first(&clients, waits.len() + 1, wait.as_mut()).await;
            waits.push(wait);
        }
        if at == 0 {
            assert_eq!(clients.wait_for_page(PAGE_A).now_or_never(), Some(PageWait::Full), "one more of one id");
            assert!(clients.until_lazy_held(waits.len()).now_or_never().is_some(), "a wait with no place gave back a place");
        }
    }
    assert_eq!(waits.len(), MAX_HELD_LAZY);
    assert_eq!(clients.wait_for_page(PAGE_B).now_or_never(), Some(PageWait::Full), "one more in all");
    assert!(clients.until_lazy_held(MAX_HELD_LAZY).now_or_never().is_some(), "a wait with no place gave back a place");
    clients.fire_lazy_hold_limit();
    let ends = tokio::time::timeout(HANG_GUARD, futures_util::future::join_all(waits)).await.expect("the waits did not end");
    assert!(ends.iter().all(|end| *end == PageWait::Limit), "{ends:?}");
    tokio::time::timeout(HANG_GUARD, clients.until_lazy_held(0)).await.expect("a wait kept its place");
}

/// NB-3: a request whose connection closes drops its wait; the wait gives its place back.
#[tokio::test]
async fn lazy_hold_a_dropped_wait_gives_its_place_back() {
    let server = Server::start().await;
    let clients = server.clients.clone();
    let mut wait = Box::pin(clients.wait_for_page(PAGE_A));
    held_first(&clients, 1, wait.as_mut()).await;
    drop(wait);
    tokio::time::timeout(HANG_GUARD, clients.until_lazy_held(0)).await.expect("the dropped wait kept its place");
}

/// What the shell does (a reload once for each build, the close code `CLOSE_BEHIND`) is tested in `tests/dev_shell.rs`.
#[test]
fn the_shell_is_one_script_with_no_import() {
    let shell = ferrobase::dev::clients::DEV_SHELL;
    assert!(shell.starts_with("// @ts-check"), "{}", &shell[..40]);
    for word in ["import ", "export ", "innerHTML", "eval("] {
        let code: String =
            shell.lines().filter(|line| !line.trim_start().starts_with("//") && !line.trim_start().starts_with('*')).collect();
        assert!(!code.contains(word), "the shell has {word:?}");
    }
    for needed in ["crypto.randomUUID()", "/__ferrobase/dev/ws", "ferrobase-dev-overlay", "ferrobase:dev", "textContent"] {
        assert!(shell.contains(needed), "the shell has no {needed:?}");
    }
}
