//! The test routes of the package (feature `test-support`, which `ferrobase/test-support` turns on; a release build has
//! no such code), for the end-to-end tests of the binary (plan mail-2, Task 13; security T13):
//!
//! - `POST /api/mailproto/_test/deliver/{user}`: the body is the raw bytes of a message. The route stores it as an
//!   inbound copy in the personal mailbox of `user` with the delivery path (`put_message`, `targets`, `store_copy`) and
//!   sends the id of each stored copy to the extraction job after the commit. The answer is `{"messages": [<id>, …]}`.
//!   The query `verdict=<value>` gives the copy that verdict (for example `virus`); with no query it is `accept`. The
//!   query `direction=draft` stores it as a draft of `user` in the Drafts folder of that mailbox (`sent_by` = `user`, a
//!   strict quota) in place of an inbound copy; another value of `direction` than `in` or `draft` is refused.
//! - `GET /api/mailproto/_test/extracted/{count}`: waits until the extraction job wrote the text of at least `count`
//!   messages; the answer is `{"done": <count>}`.
//! - `GET /api/mailproto/_test/after-commit?done=<n>&batched=<n>&pushed=<n>` (mail-3, Task 13): waits until the
//!   after-commit runner deleted at least `done` rows whose work ended and put at least `batched` push rows into the push
//!   batch, and the drains made at least `pushed` push calls that the push service answered (a missing value is 0). The
//!   answer is `{"done": <n>, "batched": <n>, "pushed": <n>}`, the counts at the end of the wait.
//! - `POST /api/mailproto/_test/drain` (mail-3, Task 13): drains the push batch now; the answer is `{"sent": <n>}`.
//!
//! As the core routes below `/_test/`, these routes take no credential. Each answers only a loopback peer: a request
//! from another peer, or with no peer address, gets the 404 of a path that does not exist, and the route does nothing.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::json;

use crate::extract::job::parse_limits;
use crate::ids::{ClockIds, RowIds as _};
use crate::instance::MailInstance;
use crate::model::{Direction, SpecialFolder, Verdict};
use crate::route::{Recipient, targets};
use crate::store::blob::put_message;
use crate::store::deliver::{CopyMeta, CopyOutcome, QuotaMode, StateTarget, Store, store_copy};

/// The test routes, for the state of an instance.
pub(crate) fn routes() -> Router<Arc<MailInstance>> {
    Router::new()
        .route("/api/mailproto/_test/deliver/{user}", post(deliver_route))
        .route("/api/mailproto/_test/extracted/{count}", get(extracted_route))
        .route("/api/mailproto/_test/after-commit", get(after_commit_route))
        .route("/api/mailproto/_test/drain", post(drain_route))
}

/// True when the core gave the request a loopback peer.
fn from_loopback(request: &Request) -> bool {
    request.extensions().get::<ConnectInfo<SocketAddr>>().is_some_and(|ConnectInfo(peer)| peer.ip().is_loopback())
}

/// The verdict of the query `verdict` of `request`: `accept` when the query does not have it, `None` when its value is
/// not a verdict.
fn verdict_of(request: &Request) -> Option<Verdict> {
    let Ok(Query(query)) = Query::<HashMap<String, String>>::try_from_uri(request.uri()) else { return None };
    match query.get("verdict") {
        Some(text) => Verdict::parse(text),
        None => Some(Verdict::Accept),
    }
}

/// The direction of the query `direction` of `request`: `in` when the query does not have it, `None` when its value is
/// not `in` or `draft`.
fn direction_of(request: &Request) -> Option<Direction> {
    let Ok(Query(query)) = Query::<HashMap<String, String>>::try_from_uri(request.uri()) else { return None };
    match query.get("direction").map(|text| Direction::parse(text)) {
        None => Some(Direction::In),
        Some(Some(direction @ (Direction::In | Direction::Draft))) => Some(direction),
        Some(_) => None,
    }
}

/// The answer to a peer that is not loopback: the answer of a path that does not exist.
fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found")
}

/// A JSON error answer.
fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": { "code": code } }))).into_response()
}

/// `POST /api/mailproto/_test/deliver/{user}` (see the module text).
async fn deliver_route(State(inst): State<Arc<MailInstance>>, user: Result<Path<String>, PathRejection>, request: Request) -> Response {
    // The path and the query are read after the peer check, so a peer that is not loopback never gets their refusal.
    if !from_loopback(&request) {
        return not_found();
    }
    let Ok(Path(user)) = user else { return not_found() };
    let Some(verdict) = verdict_of(&request) else { return error(StatusCode::BAD_REQUEST, "mail_bad_verdict") };
    let Some(direction) = direction_of(&request) else { return error(StatusCode::BAD_REQUEST, "mail_bad_direction") };
    let limit = usize::try_from(inst.settings.max_message_bytes).unwrap_or(usize::MAX);
    let Ok(raw) = axum::body::to_bytes(request.into_body(), limit).await else {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "mail_too_large");
    };
    match deliver(&inst, &user, &raw, verdict, direction).await {
        Ok(messages) => Json(json!({ "messages": messages })).into_response(),
        Err(code) => error(StatusCode::INTERNAL_SERVER_ERROR, code),
    }
}

/// Stores `raw` with `verdict` in the personal mailbox of `user`: an inbound copy in the inbox, or for
/// `Direction::Draft` a draft of `user` in Drafts. Then sends the id of each stored copy to the extraction job (after the
/// commit; a full queue drops the id, and the next start scan finds the row). Gives the id of each copy.
async fn deliver(
    inst: &Arc<MailInstance>,
    user: &str,
    raw: &[u8],
    verdict: Verdict,
    direction: Direction,
) -> Result<Vec<String>, &'static str> {
    let (Some(files), Some(data)) = (inst.cx.files(), inst.cx.system()) else { return Err("mail_no_data") };
    let settings = Arc::clone(&inst.settings);
    let stored = put_message(&files, None, raw, &settings.hostname, settings.max_message_bytes, parse_limits(inst))
        .await
        .map_err(|fault| fault.code())?;
    let ids = ClockIds::new(inst.cx.clock());
    let received_at = inst.cx.clock().now_ms();
    let user = user.to_string();
    // A system() handle, as the delivery path has: the route chose the target itself (the personal mailbox of `user`),
    // and a test route of a loopback peer has no user whose rules could apply.
    let copies = ferrobase_spawn::spawn_blocking(move || -> Result<Vec<String>, &'static str> {
        // `Admins` of one user is the personal mailbox of that user, with no `delivered_to`.
        let recipients = [(user.clone(), Recipient::Admins)];
        let copies = targets(&data, std::slice::from_ref(&user), &recipients, verdict).map_err(|_| "mail_route_failed")?;
        let store = Store { data: &data, files: &files, settings: &settings, ids: &ids };
        let draft = direction == Direction::Draft;
        let mut messages = Vec::new();
        for target in &copies {
            let mut target = target.clone();
            if draft {
                target.state = StateTarget { folder: SpecialFolder::Drafts, seen: true, flagged: false };
            }
            let meta = CopyMeta {
                id: ids.new_id().map_err(|_| "mail_no_id")?,
                direction,
                verdict,
                score: 0.0,
                reasons: Vec::new(),
                auth: None,
                envelope_from: None,
                sent_by: draft.then(|| user.clone()),
                received_at,
                quota: if draft { QuotaMode::Strict } else { QuotaMode::Grace },
            };
            match store_copy(store, &stored.record, &stored.parsed, &target, &meta, &[]) {
                Ok(CopyOutcome::Stored { message, .. } | CopyOutcome::Duplicate { message }) => messages.push(message),
                Err(_) => return Err("mail_store_failed"),
            }
        }
        Ok(messages)
    })
    .await
    .map_err(|_| "stopped")??;
    if copies.is_empty() {
        return Err("mail_no_mailbox");
    }
    for message in &copies {
        if inst.extract_queue.try_send(message.clone()).is_err() {
            tracing::debug!(event = "mail_extract_queue_full", id = message.as_str(), "the start scan finds the message");
        }
    }
    Ok(copies)
}

/// The counts that the query of `request` asks for: `done`, `batched` and `pushed` (0 when missing); `None` when a value
/// is not a number.
fn wanted_counts(request: &Request) -> Option<(u64, u64, u64)> {
    let Ok(Query(query)) = Query::<HashMap<String, String>>::try_from_uri(request.uri()) else { return None };
    let count = |name: &str| query.get(name).map_or(Some(0), |text| text.parse::<u64>().ok());
    Some((count("done")?, count("batched")?, count("pushed")?))
}

/// `GET /api/mailproto/_test/after-commit` (see the module text).
async fn after_commit_route(State(inst): State<Arc<MailInstance>>, request: Request) -> Response {
    // The query is read after the peer check, so a peer that is not loopback never gets its refusal.
    if !from_loopback(&request) {
        return not_found();
    }
    let Some((done, batched, pushed)) = wanted_counts(&request) else { return error(StatusCode::BAD_REQUEST, "mail_bad_count") };
    let mut counts = inst.after_commit.counts();
    let mut calls = inst.push_batch.pushed();
    // The senders are fields of the instance, which this request holds, so each wait ends only when the work runs.
    let Ok(counts) = counts.wait_for(|counts| counts.done >= done && counts.batched >= batched).await.map(|counts| *counts) else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "stopped");
    };
    let Ok(calls) = calls.wait_for(|calls| *calls >= pushed).await.map(|calls| *calls) else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "stopped");
    };
    Json(json!({ "done": counts.done, "batched": counts.batched, "pushed": calls })).into_response()
}

/// `POST /api/mailproto/_test/drain` (see the module text).
async fn drain_route(State(inst): State<Arc<MailInstance>>, request: Request) -> Response {
    if !from_loopback(&request) {
        return not_found();
    }
    let sent = inst.push_batch.drain(&inst).await;
    Json(json!({ "sent": sent })).into_response()
}

/// `GET /api/mailproto/_test/extracted/{count}` (see the module text).
async fn extracted_route(State(inst): State<Arc<MailInstance>>, count: Result<Path<String>, PathRejection>, request: Request) -> Response {
    // The path is read after the peer check, so a peer that is not loopback never gets a refusal of the path.
    if !from_loopback(&request) {
        return not_found();
    }
    let Some(count) = count.ok().and_then(|Path(count)| count.parse::<u64>().ok()) else { return not_found() };
    let mut counts = inst.extract_counts();
    // The sender is a field of the instance, which this request holds, so the wait ends only when the job writes.
    match counts.wait_for(|counts| counts.done >= count).await {
        Ok(counts) => Json(json!({ "done": counts.done })).into_response(),
        Err(_) => error(StatusCode::SERVICE_UNAVAILABLE, "stopped"),
    }
}
