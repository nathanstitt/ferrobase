//! The config socket of a shard (plan 9-1, Tasks 5 and 6): HTTP/1.1 over a Unix socket with JSON bodies.
//! `POST /shard/open` opens an org, `POST /shard/close` closes one, `GET /shard/orgs` lists the orgs with their counters,
//! `GET /shard/stats` gives the totals and the ceilings. `POST /org/read-only` and `POST /org/snapshot` act on the org
//! of their one `Ferrobase-Org` header, and `GET /org/events` (Task 8) is the long poll of its events.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::de::DeserializeOwned;

use super::{
    OpenRequest, OrgName, Shard, ShardError,
    protocol::{
        CLOSE_PATH, CloseAnswer, CloseBody, DEFAULT_DRAIN_MS, EVENTS_PATH, ErrorAnswer, ErrorBody, EventsAnswer, MAX_DRAIN_MS, OPEN_PATH,
        ORG_HEADER, ORGS_PATH, OpenAnswer, OpenBody, OrgsAnswer, READ_ONLY_PATH, ReadOnlyAnswer, ReadOnlyBody, SNAPSHOT_PATH, STATS_PATH,
        SnapshotBody,
    },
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
        .with_state(shard)
}

/// `GET /org/events`: the org is in the header. The answer comes when an event comes, or after the wait of the long
/// poll with no event (ruling 22).
async fn events(State(shard): State<Arc<Shard>>, headers: HeaderMap) -> Response {
    let polled = async {
        let org = org_of(&headers)?;
        shard.next_events(&org).await
    };
    match polled.await {
        Ok(events) => Json(EventsAnswer { events }).into_response(),
        Err(error) => refusal(&error),
    }
}

/// The JSON body `body` as a `T`; `invalid_request` with `what` when it is not one.
fn body_of<T: DeserializeOwned>(body: &[u8], what: &str) -> Result<T, ShardError> {
    serde_json::from_slice(body).map_err(|error| ShardError::invalid_request(format!("the body is not {what}: {error}")))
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
