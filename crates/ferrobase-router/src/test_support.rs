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
use tokio::net::UnixListener;

/// What a [`FakeShard`] holds and records; a test reads and changes it with [`FakeShard::state`].
#[derive(Debug, Default)]
pub struct FakeState {
    /// The open orgs, by name.
    pub orgs: BTreeMap<String, OrgReport>,
    /// Reports that `GET /shard/orgs` gives after the open orgs (a test gives an org that the router does not know).
    pub extra_reports: Vec<OrgReport>,
    /// A refusal for each path: the status and the code.
    pub refuse: BTreeMap<String, (u16, String)>,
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

/// An in-process server on the three socket paths of a shard. The config socket serves the routes of the shard from
/// [`FakeState`]; the HTTP and listener sockets are bound and take no connection. The drop stops it.
pub struct FakeShard {
    config: PathBuf,
    state: Arc<Mutex<FakeState>>,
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
        let state = Arc::new(Mutex::new(FakeState { control_answer: serde_json::json!({"ok": true}), ..FakeState::default() }));
        let served = Arc::clone(&state);
        let task = ferrobase_spawn::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (state, timer) = (Arc::clone(&served), Arc::clone(&timer));
                let service = service_fn(move |request| answer(request, Arc::clone(&state), Arc::clone(&timer)));
                ferrobase_spawn::spawn(async move {
                    let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
                });
            }
        });
        Ok(FakeShard { config: config.to_path_buf(), state, task, _http: UnixListener::bind(http)?, _listen: UnixListener::bind(listen)? })
    }

    /// The path of the config socket.
    #[must_use]
    pub fn config(&self) -> &Path {
        &self.config
    }

    /// The state, to read or change.
    pub fn state(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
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

/// The answer of one request to the config socket.
async fn answer(
    request: Request<Incoming>,
    state: Arc<Mutex<FakeState>>,
    timer: Arc<dyn Timer>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let (method, path) = (request.method().clone(), request.uri().path().to_string());
    let org = request.headers().get(ORG_HEADER).and_then(|value| value.to_str().ok()).map(str::to_string);
    let body = request.into_body().collect().await.map(http_body_util::Collected::to_bytes).unwrap_or_default();
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    let bytes = state.answer_bytes;
    if let Some((status, code)) = state.refuse.get(&path).cloned() {
        let (status, refused) = refusal(status, &code);
        return Ok(json(status, &refused, bytes));
    }
    let now = u64::try_from(timer.now_ms()).unwrap_or(0);
    let refused = |status: u16, code: &str| -> Result<Response<Full<Bytes>>, Infallible> {
        let (status, refused) = refusal(status, code);
        Ok(json(status, &refused, bytes))
    };
    match (method, path.as_str()) {
        (Method::POST, OPEN_PATH) => {
            let Ok(open) = serde_json::from_slice::<OpenBody>(&body) else { return refused(400, "invalid_request") };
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
            state.orgs.insert(open.org.clone(), report);
            state.opens.push(open);
            Ok(json(StatusCode::OK, &OpenAnswer { opened: true }, bytes))
        }
        (Method::POST, CLOSE_PATH) => {
            let Ok(close) = serde_json::from_slice::<CloseBody>(&body) else { return refused(400, "invalid_request") };
            let known = state.orgs.remove(&close.org).is_some();
            state.closes.push(close);
            if known { Ok(json(StatusCode::OK, &CloseAnswer { closed: true }, bytes)) } else { refused(404, "not_open") }
        }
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
            let (Some(_), Ok(set)) = (org, serde_json::from_slice::<ReadOnlyBody>(&body)) else { return refused(400, "invalid_request") };
            Ok(json(StatusCode::OK, &ReadOnlyAnswer { read_only: set.on, seq: set.on.then_some(42) }, bytes))
        }
        (Method::POST, SNAPSHOT_PATH) => {
            let (Some(_), Ok(_)) = (org, serde_json::from_slice::<SnapshotBody>(&body)) else { return refused(400, "invalid_request") };
            Ok(json(StatusCode::OK, &SnapshotAnswer { seq: 42, files: vec!["data.sqlite".to_string()] }, bytes))
        }
        (Method::GET, EVENTS_PATH) => {
            let Some(org) = org else { return refused(400, "invalid_request") };
            let events = state.events.remove(&org).unwrap_or_default();
            Ok(json(StatusCode::OK, &EventsAnswer { events, dropped: false }, bytes))
        }
        (Method::POST, CONTROL_PATH) => {
            let Ok(control) = serde_json::from_slice::<ControlBody>(&body) else { return refused(400, "invalid_request") };
            let allowed = CONTROL_OPS.contains(&control.op.as_str());
            let open = state.orgs.contains_key(&control.org);
            state.controls.push(control);
            match (allowed, open) {
                (false, _) => refused(403, "op_not_allowed"),
                (true, false) => refused(404, "unknown_org"),
                (true, true) => Ok(json(StatusCode::OK, &state.control_answer, bytes)),
            }
        }
        _ => refused(404, "not_found"),
    }
}
