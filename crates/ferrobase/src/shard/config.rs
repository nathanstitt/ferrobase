//! The config socket of a shard (plan 9-1, Tasks 5 and 6): HTTP/1.1 over a Unix socket with JSON bodies.
//! `POST /shard/open` opens an org, `POST /shard/close` closes one, `GET /shard/orgs` lists the orgs with their counters,
//! `GET /shard/stats` gives the totals and the ceilings. `POST /org/read-only` and `POST /org/snapshot` act on the org
//! of their one `Ferrobase-Org` header, and `GET /org/events` (Task 8) is the long poll of its events. `POST
//! /org/control` (plan 9-2, ruling 42) runs one op of the closed list `CONTROL_OPS` on an open org, through the dispatch
//! of the control socket of the org. The listener [`PeerChecked`] closes each connection of a uid that is not the uid of
//! the shard or of its supervisor.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{ConnectInfo, Request, State, connect_info::Connected},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    serve::{IncomingStream, Listener},
};
use ferrobase_auth::{Actor, control::ControlRequest};
use serde::de::DeserializeOwned;

use super::{
    OpenRequest, OrgName, Shard, ShardCode, ShardError, Supervisor,
    protocol::{
        CLOSE_PATH, CONTROL_OPS, CONTROL_PATH, CloseAnswer, CloseBody, ControlBody, DEFAULT_DRAIN_MS, EVENTS_PATH, ErrorAnswer, ErrorBody,
        MAX_CONTROL_BODY, MAX_DRAIN_MS, OPEN_PATH, ORG_HEADER, ORGS_PATH, OpenAnswer, OpenBody, OrgsAnswer, READ_ONLY_PATH, ReadOnlyAnswer,
        ReadOnlyBody, SNAPSHOT_PATH, STATS_PATH, SnapshotBody,
    },
    supervisor_peer_ok,
};

/// The router of the config socket of `shard`.
pub fn router(shard: Arc<Shard>) -> Router {
    Router::new()
        .route(OPEN_PATH, post(open))
        .route(CLOSE_PATH, post(close))
        .route(ORGS_PATH, get(orgs))
        .route(STATS_PATH, get(stats))
        .route(READ_ONLY_PATH, post(read_only))
        .route(SNAPSHOT_PATH, post(snapshot))
        .route(EVENTS_PATH, get(events))
        .route(CONTROL_PATH, post(control))
        .with_state(shard)
}

/// The peer of a connection of the config socket: the uid that [`PeerChecked`] read and took at the accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigPeer {
    /// The uid of the peer.
    pub uid: u32,
}

impl Connected<IncomingStream<'_, PeerChecked>> for ConfigPeer {
    fn connect_info(stream: IncomingStream<'_, PeerChecked>) -> ConfigPeer {
        *stream.remote_addr()
    }
}

/// The listener of the config socket (plan 9-2, ruling 42): it reads the uid of the peer of each connection and closes
/// the connection at once, with no byte read, unless [`supervisor_peer_ok`] takes the uid.
pub(super) struct PeerChecked {
    inner: tokio::net::UnixListener,
    /// The effective uid of the shard.
    own: u32,
    supervisor: Option<Supervisor>,
}

impl PeerChecked {
    /// The listener `inner` of a shard that runs as `own`, with `supervisor`.
    pub(super) fn new(inner: tokio::net::UnixListener, own: u32, supervisor: Option<Supervisor>) -> PeerChecked {
        PeerChecked { inner, own, supervisor }
    }
}

impl Listener for PeerChecked {
    type Io = tokio::net::UnixStream;
    type Addr = ConfigPeer;

    async fn accept(&mut self) -> (tokio::net::UnixStream, ConfigPeer) {
        loop {
            let (stream, _) = Listener::accept(&mut self.inner).await;
            match stream.peer_cred() {
                Ok(peer) if supervisor_peer_ok(peer.uid(), self.own, self.supervisor) => return (stream, ConfigPeer { uid: peer.uid() }),
                Ok(peer) => {
                    tracing::warn!(
                        event = "config_peer_refused",
                        uid = peer.uid(),
                        "a connection of the config socket from another uid is closed"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        event = "config_peer_refused",
                        %error,
                        "the uid of a connection of the config socket cannot be read; the connection is closed"
                    );
                }
            }
        }
    }

    /// The uid of the shard: a Unix socket has no address that names a peer.
    fn local_addr(&self) -> std::io::Result<ConfigPeer> {
        Ok(ConfigPeer { uid: self.own })
    }
}

/// `POST /org/control` (plan 9-2, ruling 42): the body is a [`ControlBody`] of at most [`MAX_CONTROL_BODY`] bytes. The
/// answer is the answer of the control op, as the control socket of the org gives it.
async fn control(State(shard): State<Arc<Shard>>, request: Request) -> Response {
    let peer = request.extensions().get::<ConnectInfo<ConfigPeer>>().map(|ConnectInfo(peer)| peer.uid);
    let ran = async {
        // `serve_shard` always serves the config socket with the peer of each connection; a router with no peer (a test
        // in the process) runs no op as a guessed user.
        let Some(peer) = peer else { return Err(ShardError::invalid_request("the uid of the peer of the connection is not known")) };
        let body = axum::body::to_bytes(request.into_body(), MAX_CONTROL_BODY)
            .await
            .map_err(|_| ShardError::invalid_request(format!("the body cannot be read, or is larger than {MAX_CONTROL_BODY} bytes")))?;
        shard.control(body_of(&body, "a control request")?, peer).await
    };
    match ran.await {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => refusal(&error),
    }
}

impl Shard {
    /// Runs the control op of `body` on its open org as the CLI actor of the uid `peer` (plan 9-2, ruling 42), with the
    /// one dispatch of the control socket of the org. The shard logs the org and the op only: never the arguments or the
    /// answer, which can hold a password or a sign-in link.
    ///
    /// # Errors
    ///
    /// `op_not_allowed` for an op that is not in [`CONTROL_OPS`] (nothing runs); `invalid_org` for a name that is not the
    /// name of an org; `unknown_org` for an org that is not open in this shard, or whose close started.
    pub async fn control(&self, body: ControlBody, peer: u32) -> Result<serde_json::Value, ShardError> {
        if !CONTROL_OPS.contains(&body.op.as_str()) {
            tracing::info!(event = "org_control_refused", code = ShardCode::OpNotAllowed.as_str(), "a control op is refused");
            return Err(ShardError::new(ShardCode::OpNotAllowed, format!("the op is not one of {}", CONTROL_OPS.join(", "))));
        }
        let org = OrgName::parse(&body.org)?;
        let unknown = || ShardError::new(ShardCode::UnknownOrg, format!("the org {org} is not open in this shard"));
        let app = self.app(&org).ok_or_else(unknown)?;
        tracing::info!(event = "org_control", %org, op = %body.op, uid = peer, "a control op of the org runs");
        let request = ControlRequest { v: ferrobase_auth::control::VERSION, op: body.op, args: body.args };
        app.control(&Actor::Cli { uid: peer }, request).await.ok_or_else(unknown)
    }
}

/// `GET /org/events`: the org is in the header. The answer comes when an event comes, or after the wait of the long
/// poll with no event (ruling 22).
async fn events(State(shard): State<Arc<Shard>>, headers: HeaderMap) -> Response {
    let polled = async {
        let org = org_of(&headers)?;
        shard.next_events(&org).await
    };
    match polled.await {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => refusal(&error),
    }
}

/// The JSON body `body` as a `T`; `invalid_request` with `what` when it is not one.
fn body_of<T: DeserializeOwned>(body: &[u8], what: &str) -> Result<T, ShardError> {
    ferrobase_json::from_slice(body).map_err(|error| ShardError::invalid_request(format!("the body is not {what}: {error}")))
}

/// `POST /shard/open`: the body is an [`OpenBody`]. The answer comes when the boot of the org ended. A client that goes
/// away does not stop the boot (ruling 9).
async fn open(State(shard): State<Arc<Shard>>, body: axum::body::Bytes) -> Response {
    let opened = async {
        let request = OpenRequest::from_body(body_of::<OpenBody>(&body, "an open request")?)?;
        shard.open(request).await
    };
    match opened.await {
        Ok(()) => Json(OpenAnswer { opened: true }).into_response(),
        Err(error) => refusal(&error),
    }
}

/// `POST /shard/close`: the body is a [`CloseBody`]. The answer comes when the close ended. A client that goes away does
/// not stop the close (ruling 13).
async fn close(State(shard): State<Arc<Shard>>, body: axum::body::Bytes) -> Response {
    let closed = async {
        let body: CloseBody = body_of(&body, "a close request")?;
        let org = OrgName::parse(&body.org)?;
        let drain_ms = body.drain_ms.unwrap_or(DEFAULT_DRAIN_MS);
        if drain_ms > MAX_DRAIN_MS {
            return Err(ShardError::invalid_request(format!("drainMs is {drain_ms}; it is at most {MAX_DRAIN_MS}")));
        }
        shard.close(&org, std::time::Duration::from_millis(drain_ms)).await
    };
    match closed.await {
        Ok(()) => Json(CloseAnswer { closed: true }).into_response(),
        Err(error) => refusal(&error),
    }
}

/// `POST /org/read-only`: the body is a [`ReadOnlyBody`], the org is in the header.
async fn read_only(State(shard): State<Arc<Shard>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let set = async {
        let org = org_of(&headers)?;
        let body: ReadOnlyBody = body_of(&body, "a read-only request")?;
        let seq = shard.set_read_only(&org, body.on).await?;
        Ok::<_, ShardError>(ReadOnlyAnswer { read_only: body.on, seq })
    };
    match set.await {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => refusal(&error),
    }
}

/// `POST /org/snapshot`: the body is a [`SnapshotBody`], the org is in the header.
async fn snapshot(State(shard): State<Arc<Shard>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let copied = async {
        let org = org_of(&headers)?;
        let body: SnapshotBody = body_of(&body, "a snapshot request")?;
        shard.snapshot(&org, &body.dir).await
    };
    match copied.await {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => refusal(&error),
    }
}

/// The org of a request of `/org/*`, or of a request of the HTTP socket: its one [`ORG_HEADER`] (a header name has no
/// case).
///
/// # Errors
///
/// `invalid_request` for no header, more than one, or a value that is not text; `invalid_org` for a value that is not
/// the name of an org.
pub(super) fn org_of(headers: &HeaderMap) -> Result<OrgName, ShardError> {
    let mut values = headers.get_all(ORG_HEADER).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        let count = headers.get_all(ORG_HEADER).iter().count();
        return Err(ShardError::invalid_request(format!("the request has {count} {ORG_HEADER} headers; it must have exactly one")));
    };
    let text = value.to_str().map_err(|_| ShardError::invalid_request(format!("the {ORG_HEADER} header is not text")))?;
    OrgName::parse(text)
}

/// `GET /shard/orgs`.
async fn orgs(State(shard): State<Arc<Shard>>) -> Json<OrgsAnswer> {
    Json(OrgsAnswer { orgs: shard.orgs() })
}

/// `GET /shard/stats`.
async fn stats(State(shard): State<Arc<Shard>>) -> Json<super::protocol::ShardReport> {
    Json(shard.stats())
}

/// The answer of a refusal: the status of its code and an [`ErrorAnswer`].
fn refusal(error: &ShardError) -> Response {
    let status = StatusCode::from_u16(error.code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = ErrorAnswer { error: ErrorBody { code: error.code.as_str().to_string(), message: error.message.clone() } };
    (status, Json(body)).into_response()
}
