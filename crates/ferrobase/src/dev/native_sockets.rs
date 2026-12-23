//! The `/message` and `/hot` sockets of the stock React Native binaries (spec 7 and 16 of part 5e), and the code frame
//! of an error for LogBox.
//!
//! The binary opens `/message` (its packager connection) and `/hot` (the stock HMR client) when its JavaScript starts,
//! and also when the bundle failed and the red screen shows (fact N1). Neither socket can carry the secret. The server
//! reads and drops each frame of both. It sends one frame only: [`RELOAD_FRAME`] on `/message`, when a platform must
//! reload and has no dev socket (ruling R13): the JavaScript of the bundle did not start, so no shell can reload. An app
//! whose bundle request came and whose dev socket did not say `hello` yet is in its start, and gets no reload frame
//! (G81).
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use axum::{
    extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use ferrobase_build::Platform;
use tokio::sync::{mpsc, watch};

use super::frames::SourceLine;

/// The most app ids that the server keeps for one platform (from the bundle requests).
const MAX_APPS: usize = 16;

/// The longest app id that the server keeps or compares, in bytes.
const MAX_APP_ID: usize = 255;

/// The close code of a socket whose frame is over [`MAX_STOCK_FRAME`] (RFC 6455: the message is too big).
const CLOSE_TOO_BIG: u16 = 1009;

/// The close code of a socket at the end of the session (RFC 6455: going away).
const CLOSE_GOING_AWAY: u16 = 1001;

/// The most `/message` sockets, and also the most `/hot` sockets, that are open at one time.
pub const MAX_STOCK_SOCKETS: usize = 32;

/// The longest frame that a binary can send on `/message` or `/hot`, in bytes. A longer frame closes the socket.
pub const MAX_STOCK_FRAME: usize = 64 * 1024;

/// The text of the reload frame of React Native's packager connection.
pub const RELOAD_FRAME: &str = r#"{"version":2,"method":"reload"}"#;

/// What the query of a `/message` socket says (fact N1): iOS `role=ios`; Android
/// `device=<name>&app=<package>&clientid=BridgelessDevSupportManager`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageQuery {
    /// The platform: `role=ios` or `role=android`; a query with `app` and no `role` is Android (spec 16).
    pub platform: Option<Platform>,
    /// The native id of the app (`app=`), as written.
    pub app: Option<String>,
}

impl MessageQuery {
    /// The values of the query `query`.
    #[must_use]
    pub fn parse(query: Option<&str>) -> MessageQuery {
        let mut role = None;
        let mut app = None;
        for pair in query.unwrap_or_default().split('&') {
            match pair.split_once('=').unwrap_or((pair, "")) {
                ("role", value) => role = Some(value),
                ("app", value) if !value.is_empty() => app = Some(value.to_string()),
                _ => {}
            }
        }
        let platform = match role {
            Some("ios") => Some(Platform::Ios),
            Some("android") => Some(Platform::Android),
            // The Android binary names its app and no role (fact N1).
            None if app.is_some() => Some(Platform::Android),
            _ => None,
        };
        MessageQuery { platform, app }
    }

    /// Whether a reload of `platform` goes to this socket: the socket has that platform or none, and, when it names an
    /// app, the app is one of `apps` (the app's native id that the session read at its start, and the apps of the bundle
    /// requests of `platform`). A socket of another app never gets a reload (Review 16, item 2). A socket that names no
    /// app (iOS sends only `role=ios`) gets each reload of its platform: an accepted limit (spec 16).
    fn takes(&self, platform: Platform, apps: &BTreeSet<String>) -> bool {
        self.platform.is_none_or(|own| own == platform) && self.app.as_ref().is_none_or(|app| apps.contains(app))
    }
}

/// The `/message` and `/hot` sockets of the binaries.
#[derive(Debug)]
pub struct StockSockets {
    /// The open `/message` sockets, by a number of the server.
    message: Mutex<BTreeMap<u64, MessageSocket>>,
    /// The number of the next `/message` socket.
    next: AtomicU64,
    /// The count of [`StockSockets::message`].
    message_open: watch::Sender<usize>,
    /// The count of the open `/hot` sockets, at most [`MAX_STOCK_SOCKETS`].
    hot_open: watch::Sender<usize>,
    /// The app ids of the bundle requests, by platform (at most [`MAX_APPS`] for each).
    apps: Mutex<BTreeMap<&'static str, BTreeSet<String>>>,
    /// The apps that are in their start, by platform (at most [`MAX_APPS`] for each), by the app id of the bundle
    /// request (empty when the request named no app). See [`StockSockets::bundle_requested`].
    starting: Mutex<BTreeMap<&'static str, BTreeMap<String, Start>>>,
    /// The number of the next [`Start`].
    next_start: AtomicU64,
    /// `true` when the session ended: each socket closes, and no new socket opens.
    closing: watch::Sender<bool>,
}

/// The start of one app: the bundle request that began it, and the client id of its good answer.
#[derive(Debug, Clone)]
struct Start {
    /// The number of the request. A later request of the same app replaces the start, so an earlier request does not
    /// end it.
    request: u64,
    /// The client id of the good answer; `None` while the request waits for its answer.
    client: Option<String>,
}

/// The start that one bundle request began ([`StockSockets::bundle_requested`]). The start ends when the answer is an
/// error ([`StartMark::failed`]), and when the request ends with no whole answer (the mark is dropped before
/// [`StartMark::sent`]: the binary dropped the connection, or the answer has no body). A start that a later request
/// of the same app replaced is not changed.
#[derive(Debug)]
pub struct StartMark {
    sockets: Arc<StockSockets>,
    platform: Platform,
    app: String,
    /// `None` when the start was not recorded (a long app id, or [`MAX_APPS`] starts of the platform).
    request: Option<u64>,
    /// `true` after the whole answer went out, or after an error answer.
    done: std::sync::atomic::AtomicBool,
}

impl StartMark {
    /// The good answer has the client id `client`: its `hello` ends the start ([`StockSockets::said_hello`]).
    pub fn served(&self, client: &str) {
        self.sockets.with_start(self, |start| start.client = Some(client.to_string()));
    }

    /// The answer is an error: the app shows a red screen, so it is not in its start, and it gets the reload by
    /// `/message` (ruling R13).
    pub fn failed(&self) {
        self.done.store(true, Ordering::Relaxed);
        self.sockets.end_start(self);
    }

    /// The whole answer went out.
    pub fn sent(&self) {
        self.done.store(true, Ordering::Relaxed);
    }
}

impl Drop for StartMark {
    fn drop(&mut self) {
        if !self.done.load(Ordering::Relaxed) {
            self.sockets.end_start(self);
        }
    }
}

/// One `/message` socket: its query, and the channel of its reload frames.
#[derive(Debug)]
struct MessageSocket {
    query: MessageQuery,
    /// One frame at most waits: a second reload before the first went out changes nothing.
    reload: mpsc::Sender<()>,
}

/// The place of one `/message` socket in [`StockSockets::message`], given back when the socket ends (also when the
/// upgrade did not complete, and its task never ran).
struct MessagePlace {
    sockets: Arc<StockSockets>,
    id: u64,
}

impl Drop for MessagePlace {
    fn drop(&mut self) {
        let mut sockets = lock(&self.sockets.message);
        sockets.remove(&self.id);
        self.sockets.message_open.send_replace(sockets.len());
    }
}

/// The place of one `/hot` socket, given back when the socket ends.
struct HotPlace(Arc<StockSockets>);

impl Drop for HotPlace {
    fn drop(&mut self) {
        self.0.hot_open.send_modify(|open| *open = open.saturating_sub(1));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // The maps have no invariant that a panic can break half way.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl StockSockets {
    /// No socket.
    #[must_use]
    pub fn new() -> Arc<StockSockets> {
        Arc::new(StockSockets {
            message: Mutex::default(),
            next: AtomicU64::new(0),
            message_open: watch::Sender::new(0),
            hot_open: watch::Sender::new(0),
            apps: Mutex::default(),
            starting: Mutex::default(),
            next_start: AtomicU64::new(0),
            closing: watch::Sender::new(false),
        })
    }

    /// Accepts the upgrade of `/message` with the values of its query; 503 when [`MAX_STOCK_SOCKETS`] are open or the
    /// session ended.
    pub async fn message(self: Arc<Self>, query: MessageQuery, upgrade: WebSocketUpgrade) -> Response {
        if *self.closing.borrow() {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let (reload, on_reload) = mpsc::channel(1);
        let place = {
            let mut sockets = lock(&self.message);
            if sockets.len() >= MAX_STOCK_SOCKETS {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let id = self.next.fetch_add(1, Ordering::Relaxed);
            sockets.insert(id, MessageSocket { query, reload });
            self.message_open.send_replace(sockets.len());
            MessagePlace { sockets: self.clone(), id }
        };
        let closing = self.closing.subscribe();
        upgrade.max_message_size(MAX_STOCK_FRAME).max_frame_size(MAX_STOCK_FRAME).on_upgrade(move |socket| async move {
            serve(socket, Some(on_reload), closing).await;
            drop(place);
        })
    }

    /// Accepts the upgrade of `/hot`, sends nothing, and reads and drops each frame; 503 when [`MAX_STOCK_SOCKETS`] are
    /// open or the session ended.
    pub async fn hot(self: Arc<Self>, upgrade: WebSocketUpgrade) -> Response {
        if *self.closing.borrow() {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let taken = self.hot_open.send_if_modified(|open| {
            let free = *open < MAX_STOCK_SOCKETS;
            if free {
                *open += 1;
            }
            free
        });
        if !taken {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let place = HotPlace(self.clone());
        let closing = self.closing.subscribe();
        upgrade.max_message_size(MAX_STOCK_FRAME).max_frame_size(MAX_STOCK_FRAME).on_upgrade(move |socket| async move {
            serve(socket, None, closing).await;
            drop(place);
        })
    }

    /// Records that the app `app` is an app of the session on `platform`: the app's native id that the session read at
    /// its start, or the query value `app=` of a bundle request. A reload of `platform` goes only to the `/message`
    /// sockets of these apps, and to sockets that name no app (spec 16: another app on the same device can open
    /// `/message` on the same port).
    pub fn bundle_asked(&self, platform: Platform, app: &str) {
        if app.is_empty() || app.len() > MAX_APP_ID {
            return;
        }
        let mut apps = lock(&self.apps);
        let known = apps.entry(platform.as_str()).or_default();
        if known.len() < MAX_APPS {
            known.insert(app.to_string());
        }
    }

    /// Records that a bundle request of the app `app` (`None`: the request named no app) of `platform` came: the app is
    /// in its start (G81) from now on, also while the request waits for a task. Its JavaScript loads or runs, and its
    /// dev socket is not open yet, so a reload by `/message` would make React Native tear down the context in the
    /// middle of the start. A starting app gets no reload by `/message`; its dev socket says `hello` with the old build
    /// and gets `reload` through itself.
    ///
    /// The start ends at that `hello` ([`StockSockets::said_hello`]), at an error answer ([`StartMark::failed`]), and
    /// when the request ends with no whole answer (the mark is dropped before [`StartMark::sent`]). A new `/message`
    /// socket does not end it: the iOS binary opens `/message` when its bundle is loaded, before the script runs.
    /// When [`MAX_APPS`] apps of the platform are in their start, a new app is not recorded: it gets the reload by
    /// `/message`, as before.
    pub fn bundle_requested(self: &Arc<Self>, platform: Platform, app: Option<&str>) -> StartMark {
        let app = app.unwrap_or_default().to_string();
        let mut request = None;
        if app.len() <= MAX_APP_ID {
            let mut starting = lock(&self.starting);
            let apps = starting.entry(platform.as_str()).or_default();
            if apps.len() < MAX_APPS || apps.contains_key(&app) {
                let number = self.next_start.fetch_add(1, Ordering::Relaxed);
                apps.insert(app.clone(), Start { request: number, client: None });
                request = Some(number);
            }
        }
        StartMark { sockets: self.clone(), platform, app, request, done: std::sync::atomic::AtomicBool::new(false) }
    }

    /// Records that the dev socket of the client `client` of `platform` said `hello`: the start of its app ended.
    pub fn said_hello(&self, platform: Platform, client: &str) {
        if let Some(apps) = lock(&self.starting).get_mut(platform.as_str()) {
            apps.retain(|_, start| start.client.as_deref() != Some(client));
        }
    }

    /// Runs `change` on the start of `mark`, when a later request did not replace it.
    fn with_start(&self, mark: &StartMark, change: impl FnOnce(&mut Start)) {
        let Some(request) = mark.request else { return };
        if let Some(start) = lock(&self.starting)
            .get_mut(mark.platform.as_str())
            .and_then(|apps| apps.get_mut(&mark.app))
            .filter(|start| start.request == request)
        {
            change(start);
        }
    }

    /// Ends the start of `mark`, when a later request did not replace it.
    fn end_start(&self, mark: &StartMark) {
        let Some(request) = mark.request else { return };
        let mut starting = lock(&self.starting);
        if let Some(apps) = starting.get_mut(mark.platform.as_str())
            && apps.get(&mark.app).is_some_and(|start| start.request == request)
        {
            apps.remove(&mark.app);
        }
    }

    /// Sends [`RELOAD_FRAME`] to each `/message` socket of `platform` (and to each socket with no platform), of the app
    /// when the socket names one. A socket of an app in its start ([`StockSockets::bundle_requested`]) gets none; a socket that
    /// names no app gets none while an app of the platform is in its start. The count.
    pub fn reload(&self, platform: Platform) -> usize {
        let apps = lock(&self.apps).get(platform.as_str()).cloned().unwrap_or_default();
        let starting = lock(&self.starting).get(platform.as_str()).cloned().unwrap_or_default();
        lock(&self.message)
            .values()
            .filter(|socket| socket.query.takes(platform, &apps))
            .filter(|socket| socket.query.app.as_ref().map_or(starting.is_empty(), |app| !starting.contains_key(app)))
            // A full channel already has a reload that waits.
            .filter(|socket| !matches!(socket.reload.try_send(()), Err(mpsc::error::TrySendError::Closed(()))))
            .count()
    }

    /// Closes each socket, and refuses each later upgrade with 503: the session ended.
    pub fn close_all(&self) {
        self.closing.send_replace(true);
    }

    /// Resolves when `count` `/message` sockets are open. A test hook.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn until_message_sockets(&self, count: usize) {
        // The sender lives as long as `self`, so the wait ends only by its condition.
        let _ = self.message_open.subscribe().wait_for(|open| *open == count).await;
    }

    /// Resolves when `count` `/hot` sockets are open. A test hook.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn until_hot_sockets(&self, count: usize) {
        // The sender lives as long as `self`, so the wait ends only by its condition.
        let _ = self.hot_open.subscribe().wait_for(|open| *open == count).await;
    }
}

/// The next reload of a `/message` socket; never for a `/hot` socket.
async fn next_reload(reload: &mut Option<mpsc::Receiver<()>>) -> Option<()> {
    match reload {
        Some(reload) => reload.recv().await,
        None => std::future::pending().await,
    }
}

/// Ends when the session ended ([`StockSockets::close_all`]), or when [`StockSockets`] is gone.
async fn ended(closing: &mut watch::Receiver<bool>) {
    let _ = closing.wait_for(|closing| *closing).await;
}

/// The task of one socket: each frame of the binary is read and dropped; each reload goes out. A reload that waits
/// goes out before the next frame of the binary is read, so a close of the binary never drops a reload that came first.
async fn serve(mut socket: WebSocket, mut reload: Option<mpsc::Receiver<()>>, mut closing: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            biased;
            Some(()) = next_reload(&mut reload) => {
                if socket.send(Message::Text(RELOAD_FRAME.into())).await.is_err() {
                    return;
                }
            }
            // The end of the session (or of its sockets' owner).
            () = ended(&mut closing) => {
                close(socket, CLOSE_GOING_AWAY).await;
                return;
            }
            frame = socket.recv() => match frame {
                Some(Ok(Message::Close(_))) | None => return,
                // A frame over the limit, or a broken connection.
                Some(Err(_)) => {
                    close(socket, CLOSE_TOO_BIG).await;
                    return;
                }
                Some(Ok(_)) => {}
            }
        }
    }
}

/// Sends a close frame with `code`; a socket that is already broken gets nothing.
async fn close(mut socket: WebSocket, code: u16) {
    let _ = socket.send(Message::Close(Some(CloseFrame { code, reason: "".into() }))).await;
}

/// The code frame of an error: at most five lines, `> ` before the line of the error, a caret line under the column.
/// An empty text when `lines` does not have the line `line`.
#[must_use]
pub fn code_frame(lines: &[SourceLine], line: u32, column: Option<u32>) -> String {
    let Ok(line) = usize::try_from(line) else { return String::new() };
    let shown: Vec<&SourceLine> = lines.iter().filter(|source| source.line + 2 >= line && source.line <= line + 2).collect();
    if !shown.iter().any(|source| source.line == line) {
        return String::new();
    }
    let width = shown.iter().map(|source| source.line.to_string().len()).max().unwrap_or(1);
    let mut frame = String::new();
    for source in shown {
        if !frame.is_empty() {
            frame.push('\n');
        }
        let mark = if source.line == line { "> " } else { "  " };
        let _ = write!(frame, "{mark}{:>width$} |", source.line);
        if !source.text.is_empty() {
            frame.push(' ');
            frame.push_str(&source.text);
        }
        let caret = column.and_then(|column| usize::try_from(column).ok()).filter(|column| *column > 0);
        if source.line == line
            && let Some(column) = caret
        {
            // A tab stays a tab, so the caret is under its character in each editor.
            let before: String = source.text.chars().take(column - 1).map(|c| if c == '\t' { '\t' } else { ' ' }).collect();
            let _ = write!(frame, "\n  {:width$} | {before}^", "");
        }
    }
    frame
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        Router,
        extract::{RawQuery, ws::WebSocketUpgrade},
        routing::get,
    };
    use ferrobase_build::Platform;
    use ferrobase_sync::test_support::HANG_GUARD;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        MaybeTlsStream, WebSocketStream, connect_async,
        tungstenite::{Error, Message},
    };

    use super::{MAX_APPS, MAX_STOCK_FRAME, MAX_STOCK_SOCKETS, MessageQuery, RELOAD_FRAME, StockSockets, code_frame};
    use crate::dev::frames::SourceLine;

    type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

    /// A server of `/message` and `/hot` on a free port of the loopback address: the port.
    async fn serve(sockets: Arc<StockSockets>) -> u16 {
        let message = sockets.clone();
        let router = Router::new()
            .route(
                "/message",
                get(move |RawQuery(query): RawQuery, upgrade: WebSocketUpgrade| {
                    let sockets = message.clone();
                    async move { sockets.message(MessageQuery::parse(query.as_deref()), upgrade).await }
                }),
            )
            .route(
                "/hot",
                get(move |upgrade: WebSocketUpgrade| {
                    let sockets = sockets.clone();
                    async move { sockets.hot(upgrade).await }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        ferrobase_log::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        port
    }

    /// A socket to `path`, or the status of the refused upgrade.
    async fn open(port: u16, path: &str) -> Result<Socket, u16> {
        match tokio::time::timeout(HANG_GUARD, connect_async(format!("ws://127.0.0.1:{port}{path}"))).await.expect("no answer") {
            Ok((socket, _)) => Ok(socket),
            Err(Error::Http(response)) => Err(response.status().as_u16()),
            Err(other) => panic!("{path}: {other}"),
        }
    }

    /// The text frames that came before the end of the socket.
    async fn until_end(socket: &mut Socket) -> Vec<String> {
        let mut texts = Vec::new();
        loop {
            match tokio::time::timeout(HANG_GUARD, socket.next()).await.expect("the socket did not end") {
                Some(Ok(Message::Text(text))) => texts.push(text.to_string()),
                Some(Ok(Message::Close(_)) | Err(_)) | None => return texts,
                Some(Ok(_)) => {}
            }
        }
    }

    fn lines(texts: &[&str]) -> Vec<SourceLine> {
        texts.iter().enumerate().map(|(index, text)| SourceLine { line: index + 3, text: (*text).to_string() }).collect()
    }

    #[test]
    fn the_code_frame_marks_the_line_and_the_column() {
        let source = lines(&["import x from 'x'", "", "const a = <View", "\tb(", "}"]);
        assert_eq!(
            code_frame(&source, 5, Some(11)),
            "  3 | import x from 'x'\n  4 |\n> 5 | const a = <View\n    |           ^\n  6 | \tb(\n  7 | }"
        );
        // A tab before the column stays a tab in the caret line, so the caret is under its character.
        assert_eq!(code_frame(&source, 6, Some(2)), "  4 |\n  5 | const a = <View\n> 6 | \tb(\n    | \t^\n  7 | }");
        // No column: no caret line. The width of the numbers is the width of the largest one.
        let long: Vec<SourceLine> = (8..=12).map(|line| SourceLine { line, text: format!("line {line}") }).collect();
        assert_eq!(code_frame(&long, 10, None), "   8 | line 8\n   9 | line 9\n> 10 | line 10\n  11 | line 11\n  12 | line 12");
        // At most five lines: two before and two after the line of the error.
        let many: Vec<SourceLine> = (1..=9).map(|line| SourceLine { line, text: format!("l{line}") }).collect();
        assert_eq!(code_frame(&many, 5, None).lines().count(), 5);
        // A line that the source does not have gives no frame.
        assert_eq!(code_frame(&source, 40, Some(1)), "");
    }

    #[test]
    fn the_query_names_the_platform_and_the_app() {
        assert_eq!(MessageQuery::parse(Some("role=ios")), MessageQuery { platform: Some(Platform::Ios), app: None });
        assert_eq!(
            MessageQuery::parse(Some(
                "device=sdk_gphone16k_arm64%20-%2017&app=org.ferrobase.e2e.fixture&clientid=BridgelessDevSupportManager"
            )),
            MessageQuery { platform: Some(Platform::Android), app: Some("org.ferrobase.e2e.fixture".into()) }
        );
        assert_eq!(MessageQuery::parse(Some("role=android")), MessageQuery { platform: Some(Platform::Android), app: None });
        assert_eq!(MessageQuery::parse(None), MessageQuery::default());
        assert_eq!(MessageQuery::parse(Some("role=web")), MessageQuery::default());
        assert_eq!(MessageQuery::parse(Some("role=ios&app=a.b")), MessageQuery { platform: Some(Platform::Ios), app: Some("a.b".into()) });
    }

    #[tokio::test]
    async fn the_33rd_message_socket_is_refused_with_503() {
        let sockets = StockSockets::new();
        let port = serve(sockets.clone()).await;
        let mut open_ones = Vec::new();
        for _ in 0..MAX_STOCK_SOCKETS {
            open_ones.push(open(port, "/message?role=ios").await.expect("refused before the limit"));
        }
        sockets.until_message_sockets(MAX_STOCK_SOCKETS).await;
        assert_eq!(open(port, "/message?role=ios").await.err(), Some(503));
        // A place comes free when a socket ends.
        let mut first = open_ones.remove(0);
        first.close(None).await.unwrap();
        until_end(&mut first).await;
        sockets.until_message_sockets(MAX_STOCK_SOCKETS - 1).await;
        assert!(open(port, "/message?role=ios").await.is_ok());
    }

    #[tokio::test]
    async fn the_33rd_hot_socket_is_refused_with_503() {
        let sockets = StockSockets::new();
        let port = serve(sockets.clone()).await;
        let mut kept = Vec::new();
        // 32 `/message` sockets do not use a place of `/hot`.
        for _ in 0..MAX_STOCK_SOCKETS {
            kept.push(open(port, "/message").await.expect("refused before the limit"));
        }
        for _ in 0..MAX_STOCK_SOCKETS {
            kept.push(open(port, "/hot").await.expect("a /hot socket refused before its own limit"));
        }
        assert_eq!(open(port, "/hot").await.err(), Some(503));
    }

    #[tokio::test]
    async fn a_message_frame_over_64_kib_closes_the_socket() {
        let sockets = StockSockets::new();
        let port = serve(sockets.clone()).await;
        let mut socket = open(port, "/message?role=ios").await.unwrap();
        sockets.until_message_sockets(1).await;
        // A frame at the limit is read and dropped; the socket stays and still gets the reload.
        socket.send(Message::text("x".repeat(MAX_STOCK_FRAME))).await.unwrap();
        assert_eq!(sockets.reload(Platform::Ios), 1);
        let reload = tokio::time::timeout(HANG_GUARD, socket.next()).await.unwrap().unwrap().unwrap();
        assert_eq!(reload, Message::text(RELOAD_FRAME));
        socket.send(Message::text("x".repeat(MAX_STOCK_FRAME + 1))).await.unwrap();
        assert_eq!(until_end(&mut socket).await, Vec::<String>::new());
        sockets.until_message_sockets(0).await;
    }

    #[tokio::test]
    async fn a_hot_frame_over_64_kib_closes_the_socket() {
        let sockets = StockSockets::new();
        let port = serve(sockets.clone()).await;
        let mut kept = Vec::new();
        for _ in 0..MAX_STOCK_SOCKETS {
            kept.push(open(port, "/hot").await.unwrap());
        }
        let mut socket = kept.pop().unwrap();
        socket.send(Message::text(r#"{"type":"log-opt-in"}"#)).await.unwrap();
        socket.send(Message::text("x".repeat(MAX_STOCK_FRAME + 1))).await.unwrap();
        assert_eq!(until_end(&mut socket).await, Vec::<String>::new());
        // Its place is free again: the closed socket ended on the server.
        sockets.until_hot_sockets(MAX_STOCK_SOCKETS - 1).await;
        assert!(open(port, "/hot").await.is_ok());
    }

    #[tokio::test]
    async fn reload_goes_to_the_sockets_of_the_platform_and_of_the_app() {
        let sockets = StockSockets::new();
        let port = serve(sockets.clone()).await;
        let mut ios = open(port, "/message?role=ios").await.unwrap();
        let mut android = open(port, "/message?device=d&app=org.ferrobase.e2e.fixture&clientid=BridgelessDevSupportManager").await.unwrap();
        let mut other_app = open(port, "/message?device=d&app=org.other.app&clientid=BridgelessDevSupportManager").await.unwrap();
        let mut unknown = open(port, "/message").await.unwrap();
        sockets.until_message_sockets(4).await;
        // Review 16, item 2: while no app id is known, a socket that names an app gets no reload; one with no app does.
        assert_eq!(sockets.reload(Platform::Android), 1);
        sockets.bundle_asked(Platform::Android, "org.ferrobase.e2e.fixture");
        // The Android socket of the app, and the socket with no platform; not the other app, not iOS.
        assert_eq!(sockets.reload(Platform::Android), 2);
        for socket in [&mut ios, &mut android, &mut other_app, &mut unknown] {
            socket.close(None).await.unwrap();
        }
        assert_eq!(until_end(&mut ios).await, Vec::<String>::new());
        assert_eq!(until_end(&mut android).await, [RELOAD_FRAME]);
        assert_eq!(until_end(&mut other_app).await, Vec::<String>::new());
        // Both reloads went to it: one frame or two (a second reload before the first went out changes nothing).
        let frames = until_end(&mut unknown).await;
        assert!(!frames.is_empty() && frames.len() <= 2 && frames.iter().all(|frame| frame == RELOAD_FRAME), "{frames:?}");
    }

    /// G81: an app in its start gets no reload by `/message`, from its bundle request on; the start ends at the `hello`
    /// of the client of its good answer, at an error answer, or when the request ends with no whole answer. A new
    /// `/message` socket does not end it.
    #[tokio::test]
    async fn an_app_in_its_start_gets_no_reload_by_message() {
        const APP: &str = "org.ferrobase.e2e.fixture";
        let sockets = StockSockets::new();
        let port = serve(sockets.clone()).await;
        sockets.bundle_asked(Platform::Android, APP);
        let android = open(port, &format!("/message?app={APP}")).await.unwrap();
        let ios = open(port, "/message?role=ios").await.unwrap();
        sockets.until_message_sockets(2).await;
        // A request of each platform that waits for its answer: no reload goes to either app.
        let android_start = sockets.bundle_requested(Platform::Android, Some(APP));
        let ios_start = sockets.bundle_requested(Platform::Ios, Some(APP));
        assert_eq!(sockets.reload(Platform::Android), 0);
        assert_eq!(sockets.reload(Platform::Ios), 0);
        // The good answer, and the whole answer went out: the start stays.
        android_start.served("client-a");
        android_start.sent();
        drop(android_start);
        assert_eq!(sockets.reload(Platform::Android), 0);
        // A new `/message` socket of the app does not end the start (the iOS binary opens it before the script runs).
        let again = open(port, &format!("/message?app={APP}")).await.unwrap();
        sockets.until_message_sockets(3).await;
        assert_eq!(sockets.reload(Platform::Android), 0);
        // A `hello` of another client, or of the client on another platform, ends no start.
        sockets.said_hello(Platform::Android, "client-other");
        sockets.said_hello(Platform::Ios, "client-a");
        assert_eq!(sockets.reload(Platform::Android), 0);
        // The `hello` of the client ends the start.
        sockets.said_hello(Platform::Android, "client-a");
        assert_eq!(sockets.reload(Platform::Android), 2);
        // An error answer ends the start.
        ios_start.failed();
        drop(ios_start);
        assert_eq!(sockets.reload(Platform::Ios), 1);
        // A request that ends with no whole answer (the connection dropped) ends the start.
        let dropped = sockets.bundle_requested(Platform::Android, Some(APP));
        assert_eq!(sockets.reload(Platform::Android), 0);
        dropped.served("client-b");
        drop(dropped);
        assert_eq!(sockets.reload(Platform::Android), 2);
        // A later request of the same app replaces the start: the end of the earlier request does not change it.
        let earlier = sockets.bundle_requested(Platform::Android, Some(APP));
        let later = sockets.bundle_requested(Platform::Android, Some(APP));
        earlier.failed();
        drop(earlier);
        assert_eq!(sockets.reload(Platform::Android), 0);
        drop(later);
        assert_eq!(sockets.reload(Platform::Android), 2);
        // A request with no `app=` holds the sockets that name no app, and not the sockets of an app.
        let no_app = (sockets.bundle_requested(Platform::Ios, None), sockets.bundle_requested(Platform::Android, None));
        assert_eq!(sockets.reload(Platform::Ios), 0);
        assert_eq!(sockets.reload(Platform::Android), 2);
        drop(no_app);
        for mut socket in [android, ios, again] {
            socket.close(None).await.unwrap();
            let frames = until_end(&mut socket).await;
            assert!(frames.iter().all(|frame| frame == RELOAD_FRAME), "{frames:?}");
        }
    }

    #[test]
    fn the_apps_in_their_start_are_at_most_16_for_each_platform() {
        let sockets = StockSockets::new();
        let marks: Vec<_> =
            (0..MAX_APPS + 4).map(|index| sockets.bundle_requested(Platform::Android, Some(&format!("app.{index}")))).collect();
        // The same app again takes no new place: its newest request replaces the old one.
        let newest = sockets.bundle_requested(Platform::Android, Some("app.0"));
        newest.served("client-new");
        let long = sockets.bundle_requested(Platform::Android, Some(&"x".repeat(super::MAX_APP_ID + 1)));
        {
            let starting = super::lock(&sockets.starting);
            let apps = &starting[Platform::Android.as_str()];
            assert_eq!(apps.len(), MAX_APPS);
            assert_eq!(apps.get("app.0").and_then(|start| start.client.as_deref()), Some("client-new"));
        }
        // The replaced mark and the marks that were not recorded change nothing when they end.
        drop((marks, long));
        let starting = super::lock(&sockets.starting);
        assert_eq!(starting[Platform::Android.as_str()].keys().collect::<Vec<_>>(), ["app.0"]);
        drop(starting);
        newest.sent();
    }

    #[tokio::test]
    async fn close_all_ends_each_socket_and_refuses_new_ones() {
        let sockets = StockSockets::new();
        let port = serve(sockets.clone()).await;
        let mut message = open(port, "/message?role=ios").await.unwrap();
        let mut hot = open(port, "/hot").await.unwrap();
        sockets.until_message_sockets(1).await;
        sockets.close_all();
        assert_eq!(until_end(&mut message).await, Vec::<String>::new());
        assert_eq!(until_end(&mut hot).await, Vec::<String>::new());
        assert_eq!(open(port, "/message").await.err(), Some(503));
        assert_eq!(open(port, "/hot").await.err(), Some(503));
    }
}
