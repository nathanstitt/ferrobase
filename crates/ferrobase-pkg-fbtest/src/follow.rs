//! The follow routes of the test package (plan mail-1b, Task 6): `POST /api/fbtest/follow` starts a task that follows the
//! changes of the package (`cx.follow(after)`) and keeps each batch; `GET /api/fbtest/follow` gives the count of the calls
//! of `next` and the batches, when they reach the counts of the query. A test so sees on a real binary which changes a
//! follow gives, and when the task waits in `next`. The routes have no sign-in, as the other routes of this test package; no
//! product build holds it. A batch holds the collection, the id, the number and the delete mark of each change, no value.

use std::sync::{Arc, Mutex, PoisonError};

use axum::Json;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use ferrobase_packages::package_handles::{ChangeBatch, Follow};
use ferrobase_packages::rust_package::PackageContext;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use tracing::Instrument as _;

use crate::{AbortOnDrop, failure};

/// What the follow task did.
#[derive(Debug, Default, Clone)]
struct Seen {
    /// How many times the task called `next`: one more than the batches while it waits in `next`.
    calls: u64,
    /// Each batch, in order.
    batches: Vec<Value>,
    /// The error that ended the task.
    error: Option<String>,
}

/// The state of the routes: the context, what the task did, and the task (aborted when it is replaced or dropped).
struct Slot {
    cx: Arc<PackageContext>,
    seen: Arc<watch::Sender<Seen>>,
    task: Mutex<Option<AbortOnDrop>>,
}

/// The routes `POST /api/fbtest/follow` and `GET /api/fbtest/follow`.
pub(crate) fn routes(cx: &Arc<PackageContext>) -> Router {
    let slot = Slot { cx: cx.clone(), seen: Arc::new(watch::Sender::new(Seen::default())), task: Mutex::default() };
    Router::new().route("/api/fbtest/follow", post(start).get(read)).with_state(Arc::new(slot))
}

/// The body of `start`: the number after which the follow starts; the newest number of the database when it is absent.
#[derive(Deserialize)]
struct StartBody {
    after: Option<u64>,
}

/// Starts a new follow task (the earlier one stops) and gives `{ "after" }`.
async fn start(State(slot): State<Arc<Slot>>, Json(body): Json<StartBody>) -> Response {
    let after = match body.after {
        Some(after) => after,
        None => match slot.cx.changes().map(|changes| changes.newest_seq()) {
            Some(Ok(seq)) => seq,
            Some(Err(error)) => return failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_storage", &error.to_string()),
            None => return failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_no_changes", "the context has no data parts"),
        },
    };
    let Some(follow) = slot.cx.follow(after) else {
        return failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_no_follow", "the context has no follow handle");
    };
    let mut task = slot.task.lock().unwrap_or_else(PoisonError::into_inner);
    // The earlier task stops before the state is new, so it writes no more into it.
    drop(task.take());
    slot.seen.send_replace(Seen::default());
    *task = Some(AbortOnDrop(ferrobase_spawn::spawn(run(follow, slot.seen.clone()).instrument(slot.cx.span()))));
    Json(json!({ "after": after })).into_response()
}

/// Calls `next` until it fails, and keeps each batch.
async fn run(mut follow: Follow, seen: Arc<watch::Sender<Seen>>) {
    loop {
        seen.send_modify(|seen| seen.calls += 1);
        match follow.next().await {
            Ok(batch) => seen.send_modify(|seen| seen.batches.push(batch_json(&batch))),
            Err(error) => {
                seen.send_modify(|seen| seen.error = Some(error.to_string()));
                return;
            }
        }
    }
}

/// The JSON of a batch: `{ "through", "changes": [{ "collection", "id", "seq", "deleted" }] }`.
fn batch_json(batch: &ChangeBatch) -> Value {
    let changes: Vec<Value> = batch
        .changes
        .iter()
        .map(|change| json!({ "collection": change.collection.to_string(), "id": change.id, "seq": change.seq, "deleted": change.row.is_none() }))
        .collect();
    json!({ "through": batch.through, "changes": changes })
}

/// The counts that `read` waits for.
#[derive(Deserialize)]
struct ReadQuery {
    /// The least count of the calls of `next`.
    calls: Option<u64>,
    /// The least `through` of the last batch.
    through: Option<u64>,
}

/// Waits until the task called `next` `calls` times and its last batch is through `through` (or the task failed), and
/// gives `{ "calls", "batches", "error" }`.
async fn read(State(slot): State<Arc<Slot>>, Query(query): Query<ReadQuery>) -> Response {
    let (calls, through) = (query.calls.unwrap_or(0), query.through.unwrap_or(0));
    let mut seen = slot.seen.subscribe();
    let reached = seen
        .wait_for(|seen| {
            let last = seen.batches.last().and_then(|batch| batch["through"].as_u64()).unwrap_or(0);
            seen.error.is_some() || (seen.calls >= calls && last >= through)
        })
        .await
        .map(|seen| seen.clone());
    match reached {
        Ok(seen) => Json(json!({ "calls": seen.calls, "batches": seen.batches, "error": seen.error })).into_response(),
        Err(_) => failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_follow_gone", "the follow state is gone"),
    }
}
