//! The router's client of the config socket of a shard (plan 9-2, rulings 16, 22 and 42; checklist 18). An answer of a
//! shard is input from a less trusted process: each answer is at most [`MAX_ANSWER`] bytes, an org name that the router
//! does not know is logged and ignored, and each call has a time limit on the router's timer except the open (the
//! shard bounds the boot of an org itself, and an open that the router gave up on can still succeed in the shard).
//! Each call has its own connection, so the long poll of `GET /org/events` never holds up another call.
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ferrobase_shard_protocol::{
    CLOSE_PATH, CONTROL_PATH, CloseBody, ControlBody, EVENTS_PATH, EVENTS_WAIT_MS, ErrorAnswer, EventsAnswer, OPEN_PATH, ORG_HEADER,
    ORGS_PATH, OpenBody, OrgsAnswer, READ_ONLY_PATH, ReadOnlyAnswer, ReadOnlyBody, SNAPSHOT_PATH, STATS_PATH, ShardReport, SnapshotAnswer,
    SnapshotBody, is_org_name,
};
use ferrobase_sync::time::Timer;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{
    Method, Request,
    body::Bytes,
    header::{CONTENT_LENGTH, CONTENT_TYPE, HOST},
};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;

/// The most bytes of one answer of a shard (checklist 18).
pub const MAX_ANSWER: usize = 1 << 20;

/// The time limit of a call that does no long work in the shard: `orgs`, `stats` and `read_only`. The limit of a close
/// is its drain and this time.
pub const CALL_LIMIT: Duration = Duration::from_secs(30);

/// The time limit of `GET /org/events`: the long poll of the shard ([`EVENTS_WAIT_MS`]) and [`CALL_LIMIT`].
pub const EVENTS_LIMIT: Duration = Duration::from_millis(EVENTS_WAIT_MS + 30_000);

/// The time limit of a snapshot and of a control op: `backup.now` and the copy of a large database are long, and the
/// park waits at most 10 minutes for a backup (ruling 22).
pub const LONG_LIMIT: Duration = Duration::from_secs(600);

/// A call to a shard that did not give the answer of success.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ShardRefusal {
    /// The shard refused the request with a code (`protocol::ErrorAnswer`).
    #[error("the shard refused the request: {code}: {message}")]
    Refused {
        /// The HTTP status.
        status: u16,
        /// The code.
        code: String,
        /// The text of the shard.
        message: String,
    },
    /// The answer is larger than [`MAX_ANSWER`] bytes.
    #[error("the answer of the shard is larger than {MAX_ANSWER} bytes")]
    TooLarge,
    /// The shard did not answer within the time limit of the call.
    #[error("the shard did not answer in {0:?}")]
    TimedOut(Duration),
    /// The config socket cannot be reached, or the connection ended.
    #[error("cannot reach the config socket of the shard: {0}")]
    Unreachable(String),
    /// The answer is not the JSON that the call needs.
    #[error("the answer of the shard is not valid: {0}")]
    BadAnswer(String),
}

impl ShardRefusal {
    /// The code of a refusal of the shard, for example `shard_full` or `op_not_allowed`.
    #[must_use]
    pub fn code(&self) -> Option<&str> {
        match self {
            ShardRefusal::Refused { code, .. } => Some(code),
            _ => None,
        }
    }
}

/// The answer of a control op (ruling 42). It can hold a sign-in link or a token, so `Debug` does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct ControlAnswer(pub serde_json::Value);

impl std::fmt::Debug for ControlAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ControlAnswer(<hidden>)")
    }
}

impl ControlAnswer {
    /// The `result` of the answer of the control dispatch of the core (`{"ok": true, "result": …}`), or the `code` of
    /// its `{"ok": false, "error": {code, message}}`. The shard answers both with a status of success. The error gives
    /// the code only: its message is not read.
    ///
    /// # Errors
    ///
    /// The code of the error of the op; `bad_answer` for an answer that is neither form.
    pub fn result(self) -> Result<serde_json::Value, String> {
        let serde_json::Value::Object(mut answer) = self.0 else { return Err("bad_answer".to_string()) };
        match answer.get("ok").and_then(serde_json::Value::as_bool) {
            Some(true) => answer.remove("result").ok_or_else(|| "bad_answer".to_string()),
            Some(false) => Err(answer
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("bad_answer")
                .to_string()),
            None => Err("bad_answer".to_string()),
        }
    }
}

/// The client of the config socket of one shard. Do not use it after the shard ended ([`super::ShardHandle::ended`]):
/// a later shard can get the same socket path.
#[derive(Clone)]
pub struct ShardClient {
    config: PathBuf,
    timer: Arc<dyn Timer>,
}

impl std::fmt::Debug for ShardClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShardClient").field("config", &self.config).finish_non_exhaustive()
    }
}

/// One call: its method, path, org header, body and time limit.
struct Call<'a> {
    method: Method,
    path: &'a str,
    org: Option<&'a str>,
    body: Option<Vec<u8>>,
    limit: Option<Duration>,
}

impl ShardClient {
    /// The client of the config socket `config`, with the time limits on `timer`.
    #[must_use]
    pub fn new(config: PathBuf, timer: Arc<dyn Timer>) -> ShardClient {
        ShardClient { config, timer }
    }

    /// The path of the config socket.
    #[must_use]
    pub fn config(&self) -> &Path {
        &self.config
    }

    /// `POST /shard/open`. It has no time limit: the caller ends its wait at the exit of the shard
    /// ([`super::ShardHandle::ended`]), and the open goes on in the shard when the caller goes away (ruling 11).
    ///
    /// # Errors
    ///
    /// A [`ShardRefusal`].
    pub async fn open(&self, body: &OpenBody) -> Result<(), ShardRefusal> {
        let body = to_json(body)?;
        let _: serde_json::Value =
            self.call(Call { method: Method::POST, path: OPEN_PATH, org: None, body: Some(body), limit: None }).await?;
        Ok(())
    }

    /// `POST /shard/close` with the drain `drain`; the time limit is the drain and [`CALL_LIMIT`].
    ///
    /// # Errors
    ///
    /// A [`ShardRefusal`].
    pub async fn close(&self, org: &str, drain: Duration) -> Result<(), ShardRefusal> {
        let drain_ms = u64::try_from(drain.as_millis()).unwrap_or(u64::MAX);
        let body = to_json(&CloseBody { org: org.to_string(), drain_ms: Some(drain_ms) })?;
        let limit = Some(drain.saturating_add(CALL_LIMIT));
        let _: serde_json::Value = self.call(Call { method: Method::POST, path: CLOSE_PATH, org: None, body: Some(body), limit }).await?;
        Ok(())
    }

    /// `GET /shard/orgs`, with only the reports of the orgs that `known` takes: the orgs that the router has this shard
    /// hold (checklist 18). Each other report is logged and ignored ([`keep_known`]): a shard can name any text, also
    /// an org of another shard.
    ///
    /// # Errors
    ///
    /// A [`ShardRefusal`].
    pub async fn orgs(&self, known: impl Fn(&str) -> bool) -> Result<OrgsAnswer, ShardRefusal> {
        let answer = self.call(Call { method: Method::GET, path: ORGS_PATH, org: None, body: None, limit: Some(CALL_LIMIT) }).await?;
        Ok(keep_known(answer, known))
    }

    /// `GET /shard/stats`.
    ///
    /// # Errors
    ///
    /// A [`ShardRefusal`].
    pub async fn stats(&self) -> Result<ShardReport, ShardRefusal> {
        self.call(Call { method: Method::GET, path: STATS_PATH, org: None, body: None, limit: Some(CALL_LIMIT) }).await
    }

    /// `POST /org/read-only` of `org`: the sequence number of the last commit while the mode is on.
    ///
    /// # Errors
    ///
    /// A [`ShardRefusal`].
    pub async fn read_only(&self, org: &str, on: bool) -> Result<Option<u64>, ShardRefusal> {
        let body = to_json(&ReadOnlyBody { on })?;
        let call = Call { method: Method::POST, path: READ_ONLY_PATH, org: Some(org), body: Some(body), limit: Some(CALL_LIMIT) };
        let answer: ReadOnlyAnswer = self.call(call).await?;
        Ok(answer.seq)
    }

    /// `POST /org/snapshot` of `org` into the empty directory `dir`.
    ///
    /// # Errors
    ///
    /// A [`ShardRefusal`].
    pub async fn snapshot(&self, org: &str, dir: &Path) -> Result<SnapshotAnswer, ShardRefusal> {
        let body = to_json(&SnapshotBody { dir: dir.to_path_buf() })?;
        self.call(Call { method: Method::POST, path: SNAPSHOT_PATH, org: Some(org), body: Some(body), limit: Some(LONG_LIMIT) }).await
    }

    /// `GET /org/events` of `org`: the long poll, on its own connection.
    ///
    /// # Errors
    ///
    /// A [`ShardRefusal`].
    pub async fn events(&self, org: &str) -> Result<EventsAnswer, ShardRefusal> {
        self.call(Call { method: Method::GET, path: EVENTS_PATH, org: Some(org), body: None, limit: Some(EVENTS_LIMIT) }).await
    }

    /// `POST /org/control` (ruling 42): the op `op` of the open org `org` with `args`, and its answer.
    ///
    /// # Errors
    ///
    /// A [`ShardRefusal`]: `op_not_allowed` and `unknown_org` are codes of [`ShardRefusal::Refused`].
    pub async fn control(&self, org: &str, op: &str, args: serde_json::Value) -> Result<ControlAnswer, ShardRefusal> {
        let body = to_json(&ControlBody { org: org.to_string(), op: op.to_string(), args })?;
        let call = Call { method: Method::POST, path: CONTROL_PATH, org: None, body: Some(body), limit: Some(LONG_LIMIT) };
        self.call(call).await.map(ControlAnswer)
    }

    /// One call with its time limit.
    async fn call<T: DeserializeOwned>(&self, call: Call<'_>) -> Result<T, ShardRefusal> {
        let Some(limit) = call.limit else { return self.exchange(call).await };
        let wait = self.timer.sleep(limit);
        tokio::select! {
            biased;
            answer = self.exchange(call) => answer,
            () = wait => Err(ShardRefusal::TimedOut(limit)),
        }
    }

    /// One request on a new connection, and its answer: the JSON of `T` for a status of success, else the
    /// [`ErrorAnswer`] of the shard.
    async fn exchange<T: DeserializeOwned>(&self, call: Call<'_>) -> Result<T, ShardRefusal> {
        let unreachable = |error: &dyn std::fmt::Display| ShardRefusal::Unreachable(error.to_string());
        let stream = UnixStream::connect(&self.config).await.map_err(|error| unreachable(&error))?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(|error| unreachable(&error))?;
        let driver = ferrobase_spawn::spawn(connection);
        let mut request = Request::builder().method(call.method).uri(call.path).header(HOST, "shard");
        if let Some(org) = call.org {
            request = request.header(ORG_HEADER, org);
        }
        if call.body.is_some() {
            request = request.header(CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(Full::new(Bytes::from(call.body.unwrap_or_default())))
            .map_err(|error| ShardRefusal::BadAnswer(error.to_string()))?;
        let answer = async {
            let response = sender.send_request(request).await.map_err(|error| unreachable(&error))?;
            let status = response.status();
            let length =
                response.headers().get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<u64>().ok());
            if length.is_some_and(|length| length > u64::try_from(MAX_ANSWER).unwrap_or(u64::MAX)) {
                return Err(ShardRefusal::TooLarge);
            }
            let body = match Limited::new(response.into_body(), MAX_ANSWER).collect().await {
                Ok(body) => body.to_bytes(),
                Err(error) if error.is::<http_body_util::LengthLimitError>() => return Err(ShardRefusal::TooLarge),
                Err(error) => return Err(unreachable(&error)),
            };
            if status.is_success() {
                return ferrobase_json::from_slice(&body).map_err(|error| ShardRefusal::BadAnswer(error.to_string()));
            }
            match ferrobase_json::from_slice::<ErrorAnswer>(&body) {
                Ok(refused) => {
                    Err(ShardRefusal::Refused { status: status.as_u16(), code: refused.error.code, message: refused.error.message })
                }
                Err(_) => Err(ShardRefusal::BadAnswer(format!("the status {status} with no error body"))),
            }
        }
        .await;
        driver.abort();
        answer
    }
}

/// The JSON of a request body.
fn to_json(value: &impl serde::Serialize) -> Result<Vec<u8>, ShardRefusal> {
    serde_json::to_vec(value).map_err(|error| ShardRefusal::BadAnswer(error.to_string()))
}

/// `answer` with only the reports of the orgs that `known` takes. Each other report is ignored with one `warn` line;
/// the line names the org only when the text is the name of an org (a shard can send any text).
#[must_use]
pub fn keep_known(answer: OrgsAnswer, known: impl Fn(&str) -> bool) -> OrgsAnswer {
    let orgs = answer
        .orgs
        .into_iter()
        .filter(|report| {
            let keep = known(&report.org);
            if !keep {
                let name = if is_org_name(&report.org) { report.org.as_str() } else { "<not an org name>" };
                tracing::warn!(org = %name, "a shard reports an org that the router does not know; the report is ignored");
            }
            keep
        })
        .collect();
    OrgsAnswer { orgs }
}
