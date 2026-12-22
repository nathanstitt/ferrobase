//! The test seams of the router (feature `test-support`; plan 9-2, rulings 33 and 54): [`FakeShard`], an in-process
//! server on the three sockets of a shard, for the tests of the router's logic. Only test files make a `TestClock`.
use std::{
    collections::BTreeMap,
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
    /// The events that the next `GET /org/events` gives, by org.
    pub events: BTreeMap<String, Vec<OrgEvent>>,
    /// When set, each answer of the config socket has a body of this many bytes of JSON text.
    pub answer_bytes: Option<usize>,
}

/// The counts of the opens and the closes that came, for a test that waits for one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Came {
    opens: usize,
    closes: usize,
}

/// What the server of a [`FakeShard`] shares.
struct Shared {
    state: Mutex<FakeState>,
    came: watch::Sender<Came>,
}

/// An in-process server on the three socket paths of a shard. The config socket serves the routes of the shard from
/// [`FakeState`]; the HTTP and listener sockets are bound and take no connection. The drop stops it.
pub struct FakeShard {
    config: PathBuf,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
    _http: UnixListener,
    _listen: UnixListener,
}

impl std::fmt::Debug for FakeShard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeShard").field("config", &self.config).finish_non_exhaustive()
    }
}

impl Drop for FakeShard {
    fn drop(&mut self) {
        self.task.abort();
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
        let shared = Arc::new(Shared { state: Mutex::new(state), came: watch::channel(Came::default()).0 });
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
        Ok(FakeShard { config: config.to_path_buf(), shared, task, _http: UnixListener::bind(http)?, _listen: UnixListener::bind(listen)? })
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

/// `POST /shard/open`: it is recorded, waits at the open gate, and then opens the org or gives the refusal of its org.
async fn open(body: &[u8], shared: &Shared, now: u64) -> Result<Response<Full<Bytes>>, Infallible> {
    let bytes = lock(shared).answer_bytes;
    let Ok(open) = serde_json::from_slice::<OpenBody>(body) else { return refused(400, "invalid_request", bytes) };
    let gate = {
        let mut state = lock(shared);
        state.opens.push(open.clone());
        state.open_gate.clone()
    };
    shared.came.send_modify(|came| came.opens += 1);
    pass(gate).await;
    let mut state = lock(shared);
    if let Some((status, code)) = state.refuse_open.get(&open.org).cloned() {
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
        memory_mb: 144,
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
        state.closes.push(close.clone());
        state.close_gate.clone()
    };
    shared.came.send_modify(|came| came.closes += 1);
    pass(gate).await;
    let known = lock(shared).orgs.remove(&close.org).is_some();
    if known { Ok(json(StatusCode::OK, &CloseAnswer { closed: true }, bytes)) } else { refused(404, "not_open", bytes) }
}

/// The answer of one request to the config socket.
async fn answer(request: Request<Incoming>, shared: Arc<Shared>, timer: Arc<dyn Timer>) -> Result<Response<Full<Bytes>>, Infallible> {
    let (method, path) = (request.method().clone(), request.uri().path().to_string());
    let org = request.headers().get(ORG_HEADER).and_then(|value| value.to_str().ok()).map(str::to_string);
    let body = request.into_body().collect().await.map(http_body_util::Collected::to_bytes).unwrap_or_default();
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
                memory_mb: 144 * u64::try_from(orgs).unwrap_or(0),
                stopping: false,
                ceilings,
            };
            Ok(json(StatusCode::OK, &report, bytes))
        }
        (Method::POST, READ_ONLY_PATH) => {
            let (Some(_), Ok(set)) = (org, serde_json::from_slice::<ReadOnlyBody>(&body)) else {
                return refused(400, "invalid_request", bytes);
            };
            Ok(json(StatusCode::OK, &ReadOnlyAnswer { read_only: set.on, seq: set.on.then_some(42) }, bytes))
        }
        (Method::POST, SNAPSHOT_PATH) => {
            let (Some(_), Ok(_)) = (org, serde_json::from_slice::<SnapshotBody>(&body)) else {
                return refused(400, "invalid_request", bytes);
            };
            Ok(json(StatusCode::OK, &SnapshotAnswer { seq: 42, files: vec!["data.sqlite".to_string()] }, bytes))
        }
        (Method::GET, EVENTS_PATH) => {
            let Some(org) = org else { return refused(400, "invalid_request", bytes) };
            let events = state.events.remove(&org).unwrap_or_default();
            Ok(json(StatusCode::OK, &EventsAnswer { events, dropped: false }, bytes))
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
