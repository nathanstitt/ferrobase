//! The test seams of the router (feature `test-support`; plan 9-2, rulings 33 and 54): [`FakeShard`], an in-process
//! server on the three sockets of a shard, for the tests of the router's logic. Only test files make a `TestClock`.
use std::{
    collections::{BTreeMap, VecDeque},
    convert::Infallible,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use ferrobase_shard_protocol::{
    CLOSE_PATH, CONTROL_OPS, CONTROL_PATH, Ceilings, CloseAnswer, CloseBody, ControlBody, EVENTS_PATH, ErrorAnswer, ErrorBody,
    EventsAnswer, OPEN_PATH, ORG_HEADER, ORGS_PATH, OpenAnswer, OpenBody, OrgEvent, OrgReport, OrgState, OrgsAnswer, READ_ONLY_PATH,
    ReadOnlyAnswer, ReadOnlyBody, SNAPSHOT_PATH, STATS_PATH, ShardReport, SnapshotAnswer, SnapshotBody,
};
use ferrobase_sync::time::Timer;
use http_body_util::{BodyExt as _, Full};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::CONTENT_TYPE,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tokio::{
    net::UnixListener,
    sync::{Semaphore, watch},
};

/// What a [`FakeShard`] holds and records; a test reads and changes it with [`FakeShard::state`].
#[derive(Debug, Default)]
pub struct FakeState {
    /// The open orgs, by name.
    pub orgs: BTreeMap<String, OrgReport>,
    /// Reports that `GET /shard/orgs` gives after the open orgs (a test gives an org that the router does not know).
    pub extra_reports: Vec<OrgReport>,
    /// A refusal for each path: the status and the code.
    pub refuse: BTreeMap<String, (u16, String)>,
    /// The count of the requests that a refusal of `refuse` answered, by path.
    pub refused: BTreeMap<String, usize>,
    /// When true, each open runs as it would (it can open the org), and then its connection closes with no answer (an
    /// open with no answer, checklist 4).
    pub drop_open: bool,
    /// A refusal of the open of one org, by org name: the status and the code.
    pub refuse_open: BTreeMap<String, (u16, String)>,
    /// A refusal of each open whose `set` has this key with this value (an open of one plan): the key, the value, and
    /// the status and the code.
    pub refuse_set: Option<(String, String, (u16, String))>,
    /// When set, each open waits for one permit of this gate after it was recorded in `opens`, before its answer.
    pub open_gate: Option<Arc<Semaphore>>,
    /// When set, each close waits for one permit of this gate after it was recorded in `closes`, before its answer.
    pub close_gate: Option<Arc<Semaphore>>,
    /// The answer of each control op that runs.
    pub control_answer: serde_json::Value,
    /// Each control body that came, in order.
    pub controls: Vec<ControlBody>,
    /// Each open body that came, in order.
    pub opens: Vec<OpenBody>,
    /// Each close that came: the org and the drain.
    pub closes: Vec<CloseBody>,
    /// The events that the next `GET /org/events` gives, by org. A poll of an org with no event and no `dropped` mark
    /// waits until [`FakeShard::push_events`] or [`FakeShard::push_dropped`] (the long poll of a shard).
    pub events: BTreeMap<String, Vec<OrgEvent>>,
    /// The orgs whose next answer of `GET /org/events` has `dropped: true`.
    pub events_dropped: std::collections::BTreeSet<String>,
    /// The number of the last poll of the events of each org: an older poll that still waits (its client went away)
    /// answers with no event, so the events go to the newest poll only.
    pub event_poll_numbers: BTreeMap<String, u64>,
    /// When set, `GET /org/events` answers at once, also with no event (a shard that does not wait).
    pub events_at_once: bool,
    /// When set, each answer of `GET /org/events` has `dropped: true`.
    pub events_always_dropped: bool,
    /// When set, each answer of the config socket has a body of this many bytes of JSON text.
    pub answer_bytes: Option<usize>,
    /// The HTTP socket: the request line (`GET /x HTTP/1.1`) of each request that came, in order.
    pub http_requests: Vec<String>,
    /// The answers of the next requests of the HTTP socket, in order, in place of the echo.
    pub http_next: VecDeque<HttpScript>,
    /// When set, each request of the HTTP socket waits for one permit of this gate after it was recorded.
    pub http_gate: Option<Arc<Semaphore>>,
    /// When set, `/download` sends its first chunk, and then waits for one permit of this gate.
    pub download_gate: Option<Arc<Semaphore>>,
    /// The listener socket: each connection, in the order of its accept (plan 9-3, Task 7).
    pub listen_conns: Vec<ListenConn>,
    /// The listeners (`<package>.<listener>`) that no org serves: a connection for one closes with no byte after its
    /// first line, as on a real shard.
    pub no_listeners: std::collections::BTreeSet<String>,
    /// The answers of the small SMTP server of a listener whose name ends with `.smtp` (plan 9-3, Task 8).
    pub smtp: SmtpScript,
    /// Each `POST /org/read-only` that came: the org and the mode (plan 9-3, Task 9).
    pub read_only: Vec<(String, bool)>,
    /// When set, each `POST /org/read-only` that turns the mode on waits for one permit of this gate after it was
    /// recorded in `read_only`, before its answer.
    pub read_only_gate: Option<Arc<Semaphore>>,
    /// When set, each `POST /org/read-only` that turns the mode off gets this refusal (status, code) after it was
    /// recorded in `read_only`.
    pub refuse_read_only_off: Option<(u16, String)>,
    /// Each `POST /org/snapshot` that came: the org and the directory.
    pub snapshots: Vec<(String, PathBuf)>,
    /// A refusal of the snapshot of one org, by org name: the status and the code (after it was recorded).
    pub refuse_snapshot: BTreeMap<String, (u16, String)>,
    /// The files that each snapshot writes into its directory, by name, after the checks of the directory (plan 9-3,
    /// Task 9b). `None`: one file `data.sqlite` with the bytes [`FAKE_SNAPSHOT`].
    pub snapshot_files: Option<BTreeMap<String, Vec<u8>>>,
    /// The symbolic links that each snapshot makes in its directory: the name and the target.
    pub snapshot_links: BTreeMap<String, PathBuf>,
    /// The file names of the answer of each snapshot. `None`: the names of the files of `snapshot_files`.
    pub snapshot_answer: Option<Vec<String>>,
    /// The name of this fake in the shared journal.
    pub label: String,
    /// A journal that more fakes share: each fake writes `<label> <step> <org>` for each read-only (`read_only_on`,
    /// `read_only_off`), snapshot, close (`close` when it came, `closed` after its answer) and open, in the order of the
    /// steps of all the fakes.
    pub journal: Option<Arc<Mutex<Vec<String>>>>,
    /// When set, each open that comes calls it with its body, before the open is recorded (a test checks there that no
    /// other shard holds the org).
    pub open_check: Option<OpenCheck>,
}

/// A check of each open that comes to a [`FakeShard`] (see [`FakeState::open_check`]).
#[derive(Clone)]
pub struct OpenCheck(pub Arc<dyn Fn(&OpenBody) + Send + Sync>);

impl std::fmt::Debug for OpenCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenCheck")
    }
}

impl FakeState {
    /// Writes `<label> <step> <org>` into the journal, when one is set.
    fn note(&self, step: &str, org: &str) {
        if let Some(journal) = &self.journal {
            journal.lock().unwrap_or_else(PoisonError::into_inner).push(format!("{} {step} {org}", self.label));
        }
    }
}

/// The answers of the small SMTP server of the listener socket of a [`FakeShard`] (plan 9-3, Task 8). A connection
/// whose preamble names a listener that ends with `.smtp` gets this server in place of the greeting and the echo. It
/// greets `220`, answers `EHLO` and `MAIL` with `250`, each `RCPT` with the line of `rcpts` for its address (else
/// `250`), `DATA` with `354`, the end of the data with the line of `finals` for the org of the preamble (else `250`),
/// and `QUIT` with `221` and the close. Each byte after the preamble is recorded in [`ListenConn::bytes`].
#[derive(Debug, Clone, Default)]
pub struct SmtpScript {
    /// The answer after the end of the data, by org (the line with no CRLF).
    pub finals: BTreeMap<String, String>,
    /// The answer of `RCPT`, by the address in its brackets (the line with no CRLF).
    pub rcpts: BTreeMap<String, String>,
    /// When set, the server waits for one permit of this gate after the end of the data, before its answer.
    pub hold: Option<Arc<Semaphore>>,
    /// The orgs whose server writes no byte (it reads until the end).
    pub mute: std::collections::BTreeSet<String>,
    /// The orgs whose server gives no answer to `QUIT` (it reads until the end).
    pub stall_quit: std::collections::BTreeSet<String>,
}

/// One connection of the listener socket of a [`FakeShard`] (plan 9-3, Task 7).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListenConn {
    /// The first line, with its CRLF (the preamble of the router).
    pub preamble: String,
    /// The bytes after the first line, in order.
    pub bytes: Vec<u8>,
    /// True when the connection ended (the router closed its side, or the fake closed it after `bye`).
    pub ended: bool,
}

/// The line that the fake listener writes after it read the preamble. It is longer than each refusal line of the mail
/// front, so a test that reads the length of a refusal reads this line when the router splices in place of a refusal.
pub const LISTEN_GREETING: &[u8] = b"* OK the fake listener of a shard; this line is longer than each refusal line\r\n";

/// The most bytes of the first line on the listener socket.
const LISTEN_LINE: usize = ferrobase_shard_protocol::MAX_PREAMBLE_BYTES;

/// A scripted answer of the HTTP socket of a [`FakeShard`].
#[derive(Debug, Clone)]
pub struct HttpScript {
    /// The status.
    pub status: u16,
    /// The body.
    pub body: String,
    /// When true, the fake reads the whole request body before it answers. When false, it answers first and reads the
    /// body after the answer on its own task, as the linger of a shard does, so the connection stays open.
    pub read_body: bool,
    /// When true, the answer has the header that marks an answer of the shard itself (ruling R-7-1); when false, it is
    /// an answer of the app.
    pub shard_answer: bool,
}

/// The counts of what came, for a test that waits for one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Came {
    opens: usize,
    closes: usize,
    /// Connections that the HTTP socket accepted.
    http_accepts: usize,
    /// Connections of the HTTP socket that ended.
    http_closed: usize,
    /// Requests of the HTTP socket.
    http_requests: usize,
    /// Uploads whose first body byte came.
    uploads_started: usize,
    /// Upgraded sockets whose client side ended.
    sockets_ended: usize,
    /// Requests of `GET /org/events` that came (counted before the wait of the long poll).
    event_polls: usize,
    /// Requests of `POST /org/read-only` that came (counted before the read-only gate).
    read_onlys: usize,
    /// Requests of `POST /org/snapshot` that came.
    snapshots: usize,
}

/// The size of each chunk of `/download`.
const CHUNK: usize = 64 * 1024;

/// The body of an answer of the HTTP socket: the chunks of a channel, with a known size or none.
pub struct ChannelBody {
    chunks: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
    size: Option<u64>,
}

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, std::io::Error>>> {
        self.chunks.poll_recv(context).map(|chunk| chunk.map(|chunk| chunk.map(hyper::body::Frame::data)))
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.size.map_or_else(hyper::body::SizeHint::default, hyper::body::SizeHint::with_exact)
    }
}

/// A body of `chunks`, which a task sends; `size`: the length that the head gives.
fn channel_body(size: Option<u64>) -> (tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>, ChannelBody) {
    let (sender, chunks) = tokio::sync::mpsc::channel(4);
    (sender, ChannelBody { chunks, size })
}

/// A body of `bytes` at once.
fn full_body(bytes: impl Into<Bytes>) -> ChannelBody {
    let bytes: Bytes = bytes.into();
    let (sender, body) = channel_body(Some(u64::try_from(bytes.len()).unwrap_or(u64::MAX)));
    if !bytes.is_empty() {
        // The channel has room for one chunk.
        let _ = sender.try_send(Ok(bytes));
    }
    body
}

/// What the server of a [`FakeShard`] shares.
struct Shared {
    state: Mutex<FakeState>,
    came: watch::Sender<Came>,
    /// A new value after each push of events: a long poll that waits reads the state again.
    pushed: watch::Sender<u64>,
    /// A new value after each change of `listen_conns`.
    listened: watch::Sender<u64>,
}

/// An in-process server on the three socket paths of a shard. The config socket serves the routes of the shard from
/// [`FakeState`]. The HTTP socket echoes each request (its line, its headers in order, its body and its trailers as
/// JSON), with the answer headers `Ferrobase-Org: shard`, `Connection: x-hop`, `X-Hop: 1`, `Keep-Alive: timeout=5`
/// and `X-App: kept`; it also serves `/upload` (it counts the body), `/download?bytes=<n>` (a body of `n` bytes in
/// chunks), `/cut` (a `Content-Length` of 100 and 10 bytes, then the end of the connection) and an upgrade (it echoes
/// the bytes of the socket, and ends the socket after bytes that hold `bye`). The listener socket reads the first line
/// of each connection and records it ([`ListenConn`]), writes [`LISTEN_GREETING`], and then echoes each byte and
/// records it; it ends the connection after bytes that hold `bye`. The drop stops it.
pub struct FakeShard {
    config: PathBuf,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
    http_task: tokio::task::JoinHandle<()>,
    listen_task: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for FakeShard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeShard").field("config", &self.config).finish_non_exhaustive()
    }
}

impl Drop for FakeShard {
    fn drop(&mut self) {
        self.task.abort();
        self.http_task.abort();
        self.listen_task.abort();
    }
}

impl FakeShard {
    /// Binds `config.sock`, `http.sock` and `listen.sock` in the directory `dir`.
    ///
    /// # Errors
    ///
    /// The error of a bind.
    pub fn start(dir: &Path, timer: Arc<dyn Timer>) -> std::io::Result<FakeShard> {
        FakeShard::bind(&dir.join("config.sock"), &dir.join("http.sock"), &dir.join("listen.sock"), timer)
    }

    /// Binds the three socket paths.
    ///
    /// # Errors
    ///
    /// The error of a bind.
    pub fn bind(config: &Path, http: &Path, listen: &Path, timer: Arc<dyn Timer>) -> std::io::Result<FakeShard> {
        let listener = UnixListener::bind(config)?;
        let state = FakeState { control_answer: serde_json::json!({"ok": true}), ..FakeState::default() };
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            came: watch::channel(Came::default()).0,
            pushed: watch::channel(0).0,
            listened: watch::channel(0).0,
        });
        let served = Arc::clone(&shared);
        let task = ferrobase_spawn::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (shared, timer) = (Arc::clone(&served), Arc::clone(&timer));
                let service = service_fn(move |request: Request<Incoming>| {
                    let (shared, timer) = (Arc::clone(&shared), Arc::clone(&timer));
                    async move {
                        let path = request.uri().path().to_string();
                        let dropped = *request.method() == Method::POST && path == OPEN_PATH && {
                            let state = lock(&shared);
                            state.drop_open && !state.refuse.contains_key(&path)
                        };
                        let answered = answer(request, Arc::clone(&shared), timer).await;
                        if dropped {
                            return Err(std::io::Error::other("the fake shard closes the connection of the open with no answer"));
                        }
                        answered.map_err(|never| match never {})
                    }
                });
                ferrobase_spawn::spawn(async move {
                    let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
                });
            }
        });
        let http_task = serve_http(UnixListener::bind(http)?, Arc::clone(&shared));
        let listen_task = serve_listen(UnixListener::bind(listen)?, Arc::clone(&shared));
        Ok(FakeShard { config: config.to_path_buf(), shared, task, http_task, listen_task })
    }

    /// Ends when the count that `pick` reads reaches at least `n`.
    async fn came(&self, n: usize, pick: fn(&Came) -> usize) {
        let mut came = self.shared.came.subscribe();
        // The sender lives as long as `self`.
        let _ = came.wait_for(|came| pick(came) >= n).await;
    }

    /// The counts of the HTTP socket now: the connections that it accepted and the connections that ended.
    #[must_use]
    pub fn http_connections(&self) -> (usize, usize) {
        let came = *self.shared.came.borrow();
        (came.http_accepts, came.http_closed)
    }

    /// Ends when at least `n` connections of the HTTP socket ended.
    pub async fn http_closed_came(&self, n: usize) {
        self.came(n, |came| came.http_closed).await;
    }

    /// Ends when at least `n` requests of the HTTP socket came (each is in `http_requests` then).
    pub async fn http_requests_came(&self, n: usize) {
        self.came(n, |came| came.http_requests).await;
    }

    /// Ends when the first body byte of at least `n` uploads came.
    pub async fn uploads_started(&self, n: usize) {
        self.came(n, |came| came.uploads_started).await;
    }

    /// Ends when the client side of at least `n` upgraded sockets ended.
    pub async fn sockets_ended(&self, n: usize) {
        self.came(n, |came| came.sockets_ended).await;
    }

    /// The path of the config socket.
    #[must_use]
    pub fn config(&self) -> &Path {
        &self.config
    }

    /// The state, to read or change.
    pub fn state(&self) -> MutexGuard<'_, FakeState> {
        self.shared.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends when at least `n` opens came (each is in `opens` then, also one that waits at the open gate).
    pub async fn opens_came(&self, n: usize) {
        let mut came = self.shared.came.subscribe();
        // The sender lives as long as `self`.
        let _ = came.wait_for(|came| came.opens >= n).await;
    }

    /// Ends when at least `n` closes came (each is in `closes` then, also one that waits at the close gate).
    pub async fn closes_came(&self, n: usize) {
        let mut came = self.shared.came.subscribe();
        // The sender lives as long as `self`.
        let _ = came.wait_for(|came| came.closes >= n).await;
    }

    /// Ends when at least `n` requests of `POST /org/read-only` came (each is in `read_only` then).
    pub async fn read_only_came(&self, n: usize) {
        self.came(n, |came| came.read_onlys).await;
    }

    /// Ends when at least `n` requests of `POST /org/snapshot` came (each is in `snapshots` then).
    pub async fn snapshots_came(&self, n: usize) {
        self.came(n, |came| came.snapshots).await;
    }

    /// Adds `events` to the queue of the org `org`: a long poll of the org that waits answers now.
    pub fn push_events(&self, org: &str, events: Vec<OrgEvent>) {
        self.state().events.entry(org.to_string()).or_default().extend(events);
        self.shared.pushed.send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Marks the next answer of the events of `org` with `dropped: true` (the queue of the shard was full).
    pub fn push_dropped(&self, org: &str) {
        self.state().events_dropped.insert(org.to_string());
        self.shared.pushed.send_modify(|count| *count = count.wrapping_add(1));
    }

    /// The count of the requests of `GET /org/events` that came.
    #[must_use]
    pub fn event_polls(&self) -> usize {
        self.shared.came.borrow().event_polls
    }

    /// Ends when at least `n` requests of `GET /org/events` came.
    pub async fn event_polls_came(&self, n: usize) {
        self.came(n, |came| came.event_polls).await;
    }

    /// Each connection of the listener socket so far, in the order of its accept.
    #[must_use]
    pub fn listen_connections(&self) -> Vec<ListenConn> {
        self.state().listen_conns.clone()
    }

    /// Ends when `ready` is true for the connections of the listener socket.
    async fn listen_until(&self, ready: impl Fn(&[ListenConn]) -> bool) {
        let mut listened = self.shared.listened.subscribe();
        loop {
            listened.borrow_and_update();
            if ready(&self.state().listen_conns) {
                return;
            }
            // The sender lives as long as `self`.
            if listened.changed().await.is_err() {
                return;
            }
        }
    }

    /// Ends when the first lines of at least `n` connections of the listener socket came.
    pub async fn listen_came(&self, n: usize) {
        self.listen_until(|conns| conns.len() >= n).await;
    }

    /// Ends when the bytes of at least `n` connections of the listener socket hold the end of the data of SMTP
    /// (`CRLF . CRLF`).
    pub async fn listen_data_came(&self, n: usize) {
        self.listen_until(|conns| conns.iter().filter(|conn| conn.bytes.windows(5).any(|window| window == b"\r\n.\r\n")).count() >= n)
            .await;
    }

    /// Ends when at least `n` connections of the listener socket have the bytes of a `QUIT` line.
    pub async fn listen_quit_came(&self, n: usize) {
        self.listen_until(|conns| conns.iter().filter(|conn| conn.bytes.windows(6).any(|window| window == b"QUIT\r\n")).count() >= n).await;
    }

    /// Ends when at least `n` connections of the listener socket ended.
    pub async fn listen_ended_came(&self, n: usize) {
        self.listen_until(|conns| conns.iter().filter(|conn| conn.ended).count() >= n).await;
    }
}

/// Accepts on the listener socket until the task is aborted; each connection is served on its own task.
fn serve_listen(listener: UnixListener, shared: Arc<Shared>) -> tokio::task::JoinHandle<()> {
    ferrobase_spawn::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            ferrobase_spawn::spawn(listen_connection(stream, Arc::clone(&shared)));
        }
    })
}

/// One connection of the listener socket: the first line, the greeting, then the echo until the end or `bye`.
async fn listen_connection(mut stream: tokio::net::UnixStream, shared: Arc<Shared>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    while !line.ends_with(b"\r\n") {
        if line.len() >= LISTEN_LINE || !matches!(stream.read(&mut byte).await, Ok(1)) {
            return;
        }
        line.push(byte[0]);
    }
    let index = {
        let mut state = lock(&shared);
        state.listen_conns.push(ListenConn { preamble: String::from_utf8_lossy(&line).into_owned(), ..ListenConn::default() });
        state.listen_conns.len() - 1
    };
    shared.listened.send_modify(|count| *count = count.wrapping_add(1));
    let unserved = {
        let state = lock(&shared);
        state.listen_conns[index].preamble.split(' ').nth(2).is_some_and(|listener| state.no_listeners.contains(listener))
    };
    if unserved {
        drop(stream);
        lock(&shared).listen_conns[index].ended = true;
        shared.listened.send_modify(|count| *count = count.wrapping_add(1));
        return;
    }
    // The server name with the rule of the real shard: a name that it refuses closes with no byte here too.
    let text = String::from_utf8_lossy(&line).into_owned();
    let words: Vec<&str> = text.trim_end_matches("\r\n").split(' ').collect();
    let name = words.last().copied().unwrap_or("");
    let named_well = name == "-" || ferrobase_shard_protocol::is_dns_name(name);
    if named_well && words.get(2).is_some_and(|listener| listener.ends_with(".smtp")) {
        let org = words.get(1).copied().unwrap_or("").to_owned();
        smtp_connection(stream, &shared, index, &org).await;
        lock(&shared).listen_conns[index].ended = true;
        shared.listened.send_modify(|count| *count = count.wrapping_add(1));
        return;
    }
    let mut buffer = vec![0_u8; 16 * 1024];
    if named_well && stream.write_all(LISTEN_GREETING).await.is_ok() {
        loop {
            let count = match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            let chunk = &buffer[..count];
            lock(&shared).listen_conns[index].bytes.extend_from_slice(chunk);
            shared.listened.send_modify(|count| *count = count.wrapping_add(1));
            if stream.write_all(chunk).await.is_err() || chunk.windows(3).any(|window| window == b"bye") {
                break;
            }
        }
    }
    drop(stream);
    lock(&shared).listen_conns[index].ended = true;
    shared.listened.send_modify(|count| *count = count.wrapping_add(1));
}

/// The reads of the small SMTP server of a [`FakeShard`]: each byte that it reads is recorded in the connection `index`.
struct SmtpReads<'a> {
    stream: tokio::net::UnixStream,
    shared: &'a Shared,
    index: usize,
    buffer: Vec<u8>,
}

impl SmtpReads<'_> {
    /// The next byte; `None` at the end of the connection.
    async fn byte(&mut self) -> Option<u8> {
        use tokio::io::AsyncReadExt as _;
        if self.buffer.is_empty() {
            let mut chunk = vec![0_u8; 64 * 1024];
            let count = match self.stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return None,
                Ok(count) => count,
            };
            chunk.truncate(count);
            lock(self.shared).listen_conns[self.index].bytes.extend_from_slice(&chunk);
            self.shared.listened.send_modify(|count| *count = count.wrapping_add(1));
            chunk.reverse();
            self.buffer = chunk;
        }
        self.buffer.pop()
    }

    /// The next line, with its CRLF; `None` at the end of the connection.
    async fn line(&mut self) -> Option<Vec<u8>> {
        let mut line = Vec::new();
        while !line.ends_with(b"\r\n") {
            line.push(self.byte().await?);
        }
        Some(line)
    }

    /// Writes `line` and its CRLF; false when the write failed.
    async fn say(&mut self, line: &str) -> bool {
        use tokio::io::AsyncWriteExt as _;
        self.stream.write_all(format!("{line}\r\n").as_bytes()).await.is_ok()
    }
}

/// The small SMTP server of [`SmtpScript`] for the org `org` on the connection `index`.
async fn smtp_connection(stream: tokio::net::UnixStream, shared: &Shared, index: usize, org: &str) {
    let script = lock(shared).smtp.clone();
    let mut reads = SmtpReads { stream, shared, index, buffer: Vec::new() };
    if script.mute.contains(org) {
        while reads.byte().await.is_some() {}
        return;
    }
    if !reads.say("220 fake.shard ESMTP").await {
        return;
    }
    while let Some(line) = reads.line().await {
        let text = String::from_utf8_lossy(&line).trim_end().to_owned();
        let verb = text.split([' ', ':']).next().unwrap_or("").to_ascii_uppercase();
        let answer = match verb.as_str() {
            "EHLO" => "250-fake.shard\r\n250 8BITMIME".to_owned(),
            "MAIL" => "250 2.1.0 OK".to_owned(),
            "RCPT" => {
                let address = text.split_once('<').and_then(|(_, rest)| rest.split_once('>')).map_or("", |(address, _)| address);
                script.rcpts.get(address).cloned().unwrap_or_else(|| "250 2.1.5 OK".to_owned())
            }
            "DATA" => {
                if !reads.say("354 go on").await {
                    return;
                }
                let mut data: Vec<u8> = b"\r\n".to_vec();
                while !data.ends_with(b"\r\n.\r\n") {
                    let Some(byte) = reads.byte().await else { return };
                    data.push(byte);
                }
                if let Some(hold) = &script.hold {
                    let Ok(permit) = hold.acquire().await else { return };
                    permit.forget();
                }
                script.finals.get(org).cloned().unwrap_or_else(|| "250 2.0.0 queued".to_owned())
            }
            "QUIT" if script.stall_quit.contains(org) => {
                while reads.byte().await.is_some() {}
                return;
            }
            "QUIT" => {
                let _ = reads.say("221 2.0.0 bye").await;
                return;
            }
            _ => "250 2.0.0 OK".to_owned(),
        };
        if !reads.say(&answer).await {
            return;
        }
    }
}

/// `GET /org/events` of the org `org`: the long poll. It waits until the queue of the org has an event or a `dropped`
/// mark, and then gives them (each one time). A newer poll of the org ends this one with no event.
async fn events(org: Option<String>, shared: &Shared) -> Result<Response<Full<Bytes>>, Infallible> {
    let Some(org) = org else { return refused(400, "invalid_request", lock(shared).answer_bytes) };
    let mut pushed = shared.pushed.subscribe();
    let number = {
        let mut state = lock(shared);
        let number = state.event_poll_numbers.get(&org).copied().unwrap_or(0).wrapping_add(1);
        state.event_poll_numbers.insert(org.clone(), number);
        number
    };
    shared.came.send_modify(|came| came.event_polls += 1);
    // A newer poll wakes this one.
    shared.pushed.send_modify(|count| *count = count.wrapping_add(1));
    loop {
        pushed.borrow_and_update();
        {
            let mut state = lock(shared);
            if state.event_poll_numbers.get(&org) != Some(&number) {
                return Ok(json(StatusCode::OK, &EventsAnswer { events: Vec::new(), dropped: false }, state.answer_bytes));
            }
            let dropped = state.events_dropped.remove(&org) || state.events_always_dropped;
            let events = state.events.remove(&org).unwrap_or_default();
            if dropped || !events.is_empty() || state.events_at_once {
                return Ok(json(StatusCode::OK, &EventsAnswer { events, dropped }, state.answer_bytes));
            }
        }
        // The sender lives as long as `shared`.
        if pushed.changed().await.is_err() {
            return refused(503, "stopped", None);
        }
    }
}

/// An answer with the JSON of `value`, or with `bytes` bytes of JSON text when the state asks for it.
fn json(status: StatusCode, value: &impl Serialize, bytes: Option<usize>) -> Response<Full<Bytes>> {
    let body = match bytes {
        Some(bytes) => serde_json::to_vec(&"x".repeat(bytes.saturating_sub(2))).unwrap_or_default(),
        None => serde_json::to_vec(value).unwrap_or_default(),
    };
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response.headers_mut().insert(CONTENT_TYPE, hyper::header::HeaderValue::from_static("application/json"));
    response
}

/// A refusal with `status` and `code`.
fn refusal(status: u16, code: &str) -> (StatusCode, ErrorAnswer) {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, ErrorAnswer { error: ErrorBody { code: code.to_string(), message: format!("a refusal of the fake shard: {code}") } })
}

/// The answer of a refusal with `status` and `code`.
fn refused(status: u16, code: &str, bytes: Option<usize>) -> Result<Response<Full<Bytes>>, Infallible> {
    let (status, refused) = refusal(status, code);
    Ok(json(status, &refused, bytes))
}

/// The lock of the state of `shared`.
fn lock(shared: &Shared) -> MutexGuard<'_, FakeState> {
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for one permit of `gate` (none: no wait). The permit is used up.
async fn pass(gate: Option<Arc<Semaphore>>) {
    if let Some(gate) = gate
        && let Ok(permit) = gate.acquire().await
    {
        permit.forget();
    }
}

/// The bytes of the file `data.sqlite` that a snapshot of a [`FakeShard`] writes by default.
pub const FAKE_SNAPSHOT: &[u8] = b"the main database of the fake snapshot";

/// The snapshot of a [`FakeShard`] into `dir`, after the checks of the real shard (`check_snapshot_dir`): an absolute
/// directory that is not a link, of this user, of mode 0700, and empty. It writes the files and the links of `state`,
/// and gives the names of its answer.
///
/// # Errors
///
/// A check that fails, or an error of a write.
fn write_snapshot(state: &FakeState, dir: &Path) -> std::io::Result<Vec<String>> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let refuse = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, what.to_string());
    if !dir.is_absolute() {
        return Err(refuse("not absolute"));
    }
    let opened = std::fs::OpenOptions::new().read(true).custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW).open(dir)?;
    let meta = opened.metadata()?;
    if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o777 != 0o700 {
        return Err(refuse("another user or mode"));
    }
    if std::fs::read_dir(dir)?.next().is_some() {
        return Err(refuse("not empty"));
    }
    let default = BTreeMap::from([("data.sqlite".to_string(), FAKE_SNAPSHOT.to_vec())]);
    let files = state.snapshot_files.as_ref().unwrap_or(&default);
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes)?;
    }
    for (name, target) in &state.snapshot_links {
        std::os::unix::fs::symlink(target, dir.join(name))?;
    }
    Ok(state.snapshot_answer.clone().unwrap_or_else(|| files.keys().cloned().collect()))
}

/// `POST /shard/open`: it is recorded, waits at the open gate, and then opens the org or gives the refusal of its org.
async fn open(body: &[u8], shared: &Shared, now: u64) -> Result<Response<Full<Bytes>>, Infallible> {
    let bytes = lock(shared).answer_bytes;
    let Ok(open) = serde_json::from_slice::<OpenBody>(body) else { return refused(400, "invalid_request", bytes) };
    let check = lock(shared).open_check.clone();
    if let Some(check) = check {
        (check.0)(&open);
    }
    let gate = {
        let mut state = lock(shared);
        state.note("open", &open.org);
        state.opens.push(open.clone());
        state.open_gate.clone()
    };
    shared.came.send_modify(|came| came.opens += 1);
    pass(gate).await;
    let mut state = lock(shared);
    if let Some((status, code)) = state.refuse_open.get(&open.org).cloned() {
        return refused(status, &code, bytes);
    }
    if let Some((key, value, (status, code))) = state.refuse_set.clone()
        && open.set.get(&key) == Some(&value)
    {
        return refused(status, &code, bytes);
    }
    let report = OrgReport {
        org: open.org.clone(),
        state: OrgState::Open,
        requests: 0,
        request_nanos: 0,
        sockets: 0,
        listener_conns: 0,
        last_activity_ms: now,
        kept_runtimes: 0,
        // An org of the default sizes with its 2 idle runtimes, as the core counts it.
        memory_mb: 200,
    };
    state.orgs.insert(open.org, report);
    Ok(json(StatusCode::OK, &OpenAnswer { opened: true }, bytes))
}

/// `POST /shard/close`: it is recorded, waits at the close gate, and then closes the org.
async fn close(body: &[u8], shared: &Shared) -> Result<Response<Full<Bytes>>, Infallible> {
    let bytes = lock(shared).answer_bytes;
    let Ok(close) = serde_json::from_slice::<CloseBody>(body) else { return refused(400, "invalid_request", bytes) };
    let gate = {
        let mut state = lock(shared);
        state.note("close", &close.org);
        state.closes.push(close.clone());
        state.close_gate.clone()
    };
    shared.came.send_modify(|came| came.closes += 1);
    pass(gate).await;
    let known = {
        let mut state = lock(shared);
        state.note("closed", &close.org);
        state.orgs.remove(&close.org).is_some()
    };
    if known { Ok(json(StatusCode::OK, &CloseAnswer { closed: true }, bytes)) } else { refused(404, "not_open", bytes) }
}

/// `POST /org/read-only`: it is recorded, a mode that goes on waits at the read-only gate, and then the answer.
async fn read_only(org: Option<String>, body: &[u8], shared: &Shared) -> Result<Response<Full<Bytes>>, Infallible> {
    let bytes = lock(shared).answer_bytes;
    let (Some(org), Ok(set)) = (org, serde_json::from_slice::<ReadOnlyBody>(body)) else {
        return refused(400, "invalid_request", bytes);
    };
    let (gate, refusal) = {
        let mut state = lock(shared);
        state.note(if set.on { "read_only_on" } else { "read_only_off" }, &org);
        state.read_only.push((org, set.on));
        (state.read_only_gate.clone().filter(|_| set.on), state.refuse_read_only_off.clone().filter(|_| !set.on))
    };
    shared.came.send_modify(|came| came.read_onlys += 1);
    if let Some((status, code)) = refusal {
        return refused(status, &code, bytes);
    }
    pass(gate).await;
    Ok(json(StatusCode::OK, &ReadOnlyAnswer { read_only: set.on, seq: set.on.then_some(42) }, bytes))
}

/// The answer of one request to the config socket.
async fn answer(request: Request<Incoming>, shared: Arc<Shared>, timer: Arc<dyn Timer>) -> Result<Response<Full<Bytes>>, Infallible> {
    let (method, path) = (request.method().clone(), request.uri().path().to_string());
    let org = request.headers().get(ORG_HEADER).and_then(|value| value.to_str().ok()).map(str::to_string);
    let body = request.into_body().collect().await.map_or_default(http_body_util::Collected::to_bytes);
    let now = u64::try_from(timer.now_ms()).unwrap_or(0);
    {
        let mut state = lock(&shared);
        if let Some((status, code)) = state.refuse.get(&path).cloned() {
            *state.refused.entry(path).or_default() += 1;
            return refused(status, &code, state.answer_bytes);
        }
    }
    match (&method, path.as_str()) {
        (&Method::POST, OPEN_PATH) => return open(&body, &shared, now).await,
        (&Method::POST, CLOSE_PATH) => return close(&body, &shared).await,
        (&Method::GET, EVENTS_PATH) => return events(org, &shared).await,
        (&Method::POST, READ_ONLY_PATH) => return read_only(org, &body, &shared).await,
        _ => {}
    }
    let mut state = lock(&shared);
    let bytes = state.answer_bytes;
    match (method, path.as_str()) {
        (Method::GET, ORGS_PATH) => {
            let orgs = state.orgs.values().chain(state.extra_reports.iter()).cloned().collect();
            Ok(json(StatusCode::OK, &OrgsAnswer { orgs }, bytes))
        }
        (Method::GET, STATS_PATH) => {
            let orgs = state.orgs.len();
            let ceilings = Ceilings { max_orgs: 50, max_kept_runtimes: 0, memory_mb: 8192 };
            let report = ShardReport {
                orgs,
                opening: 0,
                requests: 0,
                request_nanos: 0,
                sockets: 0,
                listener_conns: 0,
                kept_runtimes: 0,
                memory_mb: 200 * u64::try_from(orgs).unwrap_or(0),
                stopping: false,
                ceilings,
            };
            Ok(json(StatusCode::OK, &report, bytes))
        }
        (Method::POST, SNAPSHOT_PATH) => {
            let (Some(org), Ok(snapshot)) = (org, serde_json::from_slice::<SnapshotBody>(&body)) else {
                return refused(400, "invalid_request", bytes);
            };
            state.note("snapshot", &org);
            let refusal = state.refuse_snapshot.get(&org).cloned();
            state.snapshots.push((org, snapshot.dir));
            shared.came.send_modify(|came| came.snapshots += 1);
            if let Some((status, code)) = refusal {
                return refused(status, &code, bytes);
            }
            let dir = state.snapshots.last().map_or_default(|(_, dir)| dir.clone());
            match write_snapshot(&state, &dir) {
                Ok(files) => Ok(json(StatusCode::OK, &SnapshotAnswer { seq: 42, files }, bytes)),
                Err(_) => refused(400, "invalid_request", bytes),
            }
        }
        (Method::POST, CONTROL_PATH) => {
            let Ok(control) = serde_json::from_slice::<ControlBody>(&body) else { return refused(400, "invalid_request", bytes) };
            let allowed = CONTROL_OPS.contains(&control.op.as_str());
            let open = state.orgs.contains_key(&control.org);
            state.controls.push(control);
            match (allowed, open) {
                (false, _) => refused(403, "op_not_allowed", bytes),
                (true, false) => refused(404, "unknown_org", bytes),
                (true, true) => Ok(json(StatusCode::OK, &state.control_answer, bytes)),
            }
        }
        _ => refused(404, "not_found", bytes),
    }
}

/// Accepts on the HTTP socket until the task is aborted; each connection is served on its own task and counted.
fn serve_http(listener: UnixListener, shared: Arc<Shared>) -> tokio::task::JoinHandle<()> {
    ferrobase_spawn::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            shared.came.send_modify(|came| came.http_accepts += 1);
            let served = Arc::clone(&shared);
            let service = service_fn(move |request: Request<Incoming>| http_answer(request, Arc::clone(&served)));
            let shared = Arc::clone(&shared);
            ferrobase_spawn::spawn(async move {
                let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).with_upgrades().await;
                shared.came.send_modify(|came| came.http_closed += 1);
            });
        }
    })
}

/// An answer of the HTTP socket with `status` and `body`.
fn http_response(status: u16, body: ChannelBody) -> Response<ChannelBody> {
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    response
}

/// The pairs of a header map, in order, as text.
fn header_pairs(headers: &hyper::HeaderMap) -> Vec<(String, String)> {
    headers.iter().map(|(name, value)| (name.as_str().to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned())).collect()
}

/// The answer of one request of the HTTP socket.
async fn http_answer(mut request: Request<Incoming>, shared: Arc<Shared>) -> Result<Response<ChannelBody>, std::io::Error> {
    let line = format!("{} {} {:?}", request.method(), request.uri(), request.version());
    let (script, gate, download_gate) = {
        let mut state = lock(&shared);
        state.http_requests.push(line.clone());
        (state.http_next.pop_front(), state.http_gate.clone(), state.download_gate.clone())
    };
    shared.came.send_modify(|came| came.http_requests += 1);
    pass(gate).await;
    if let Some(script) = script {
        let body = request.into_body();
        if script.read_body {
            let _ = body.collect().await;
        } else {
            ferrobase_spawn::spawn(async move {
                let _ = body.collect().await;
            });
        }
        let mut response = http_response(script.status, full_body(script.body));
        if script.shard_answer {
            response.headers_mut().insert(
                ferrobase_shard_protocol::SHARD_ANSWER_HEADER,
                hyper::header::HeaderValue::from_static(ferrobase_shard_protocol::SHARD_ANSWER_VALUE),
            );
        }
        return Ok(response);
    }
    if request.headers().contains_key(hyper::header::UPGRADE) {
        let upgrade = hyper::upgrade::on(&mut request);
        ferrobase_spawn::spawn(echo_socket(upgrade, shared));
        let mut response = http_response(101, full_body(Bytes::new()));
        response.headers_mut().insert(hyper::header::UPGRADE, hyper::header::HeaderValue::from_static("websocket"));
        response.headers_mut().insert(hyper::header::CONNECTION, hyper::header::HeaderValue::from_static("upgrade"));
        return Ok(response);
    }
    let path = request.uri().path().to_string();
    match path.as_str() {
        "/upload" => Ok(http_response(200, full_body(upload(request.into_body(), &shared).await?.to_string()))),
        "/download" => {
            let bytes = request.uri().query().and_then(|query| query.strip_prefix("bytes=")).and_then(|n| n.parse::<usize>().ok());
            Ok(http_response(200, download(bytes.unwrap_or(0), download_gate)))
        }
        "/cut" => {
            let (sender, body) = channel_body(Some(100));
            ferrobase_spawn::spawn(async move {
                let _ = sender.send(Ok(Bytes::from_static(b"0123456789"))).await;
                let _ = sender.send(Err(std::io::Error::other("the fake shard cuts the answer"))).await;
            });
            Ok(http_response(200, body))
        }
        // An app that sends its own `Strict-Transport-Security` (9-3 ruling 7: the front keeps it).
        "/hsts" => {
            let mut response = http_response(200, full_body(Bytes::new()));
            response.headers_mut().insert(hyper::header::STRICT_TRANSPORT_SECURITY, hyper::header::HeaderValue::from_static("max-age=0"));
            Ok(response)
        }
        _ => {
            let headers = header_pairs(request.headers());
            let collected = request.into_body().collect().await.map_err(std::io::Error::other)?;
            let trailers = collected.trailers().map_or_default(header_pairs);
            let body = String::from_utf8_lossy(&collected.to_bytes()).into_owned();
            let echo = serde_json::json!({ "line": line, "headers": headers, "body": body, "trailers": trailers });
            let mut response = http_response(200, full_body(serde_json::to_vec(&echo).unwrap_or_default()));
            for (name, value) in
                [("ferrobase-org", "shard"), ("connection", "x-hop"), ("x-hop", "1"), ("keep-alive", "timeout=5"), ("x-app", "kept")]
            {
                response.headers_mut().append(name, hyper::header::HeaderValue::from_static(value));
            }
            Ok(response)
        }
    }
}

/// Reads an upload to its end, and gives its length; the first body byte is counted in `uploads_started`.
async fn upload(mut body: Incoming, shared: &Shared) -> Result<usize, std::io::Error> {
    let mut length = 0;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(std::io::Error::other)?;
        if let Some(data) = frame.data_ref() {
            if length == 0 && !data.is_empty() {
                shared.came.send_modify(|came| came.uploads_started += 1);
            }
            length += data.len();
        }
    }
    Ok(length)
}

/// A body of `bytes` bytes in chunks of [`CHUNK`]; after the first chunk it waits for one permit of `gate`.
fn download(bytes: usize, gate: Option<Arc<Semaphore>>) -> ChannelBody {
    let (sender, body) = channel_body(Some(u64::try_from(bytes).unwrap_or(u64::MAX)));
    ferrobase_spawn::spawn(async move {
        let mut left = bytes;
        let mut first = true;
        while left > 0 {
            let size = left.min(CHUNK);
            if sender.send(Ok(Bytes::from(vec![b'd'; size]))).await.is_err() {
                return;
            }
            left -= size;
            if std::mem::take(&mut first) {
                pass(gate.clone()).await;
            }
        }
    });
    body
}

/// Echoes the bytes of an upgraded socket; bytes that hold `bye` end it from this side. The end of the client side is
/// counted in `sockets_ended`.
async fn echo_socket(upgrade: hyper::upgrade::OnUpgrade, shared: Arc<Shared>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let Ok(upgraded) = upgrade.await else { return };
    let mut io = TokioIo::new(upgraded);
    let mut buffer = vec![0_u8; 4096];
    loop {
        match io.read(&mut buffer).await {
            Ok(0) | Err(_) => {
                shared.came.send_modify(|came| came.sockets_ended += 1);
                return;
            }
            Ok(count) => {
                let bytes = &buffer[..count];
                if io.write_all(bytes).await.is_err() {
                    return;
                }
                if bytes.windows(3).any(|window| window == b"bye") {
                    let _ = io.shutdown().await;
                    return;
                }
            }
        }
    }
}

/// The reap's own test of the end of a process (`reap::is_gone`): true when the process `pid` (with the start time
/// `start`, when it is known) counts as gone, so that the reap stops its wait for it. The test of the g13 lock race
/// reads it for a process whose leader thread is a zombie while another of its threads still holds the data lock.
#[must_use]
pub fn reap_counts_as_gone(pid: u32, start: Option<u64>) -> bool {
    crate::reap::is_gone(&crate::reap::Killed { pid, start })
}
