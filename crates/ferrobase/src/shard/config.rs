//! The config socket of a shard (plan 9-1, Task 5): HTTP/1.1 over a Unix socket with JSON bodies. `POST /shard/open`
//! opens an org, `GET /shard/orgs` lists the orgs with their counters, `GET /shard/stats` gives the totals and the
//! ceilings. The close of an org (`POST /shard/close`) comes in Task 6.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};

use super::{
    OpenRequest, Shard, ShardError,
    protocol::{ErrorAnswer, ErrorBody, OPEN_PATH, ORGS_PATH, OpenAnswer, OpenBody, OrgsAnswer, STATS_PATH},
};

/// The router of the config socket of `shard`.
pub(crate) fn router(shard: Arc<Shard>) -> Router {
    Router::new().route(OPEN_PATH, post(open)).route(ORGS_PATH, get(orgs)).route(STATS_PATH, get(stats)).with_state(shard)
}

/// `POST /shard/open`: the body is an [`OpenBody`]. The answer comes when the boot of the org ended. A client that goes
/// away does not stop the boot (ruling 9).
async fn open(State(shard): State<Arc<Shard>>, body: axum::body::Bytes) -> Response {
    let body: OpenBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => return refusal(&ShardError::invalid_request(format!("the body is not an open request: {error}"))),
    };
    let request = match OpenRequest::from_body(body) {
        Ok(request) => request,
        Err(error) => return refusal(&error),
    };
    match shard.open(request).await {
        Ok(()) => Json(OpenAnswer { opened: true }).into_response(),
        Err(error) => refusal(&error),
    }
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
