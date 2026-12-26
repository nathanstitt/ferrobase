//! The after-append trigger of `fbtest` (plan 2d-3, Task 17): `fbtest/docs.body`. The mode of the row tells the handler
//! what to do, and each run that ends with no error writes one row of `_fbtest_runs`.
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use ferrobase_data::yjs::DocTarget;
use ferrobase_data::{CollectionName, RowId, WriteError};
use ferrobase_packages::package_yjs::{RustTriggerCall, RustYjsTrigger};
use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture};
use serde_json::{Value, json};

use crate::failure;

/// The delay of the trigger. It is long, so that a server of a test does not run the trigger before the test stops it.
pub const TRIGGER_DELAY: Duration = Duration::from_secs(600);

/// The message of the log line of a run that ended.
pub const TRIGGER_RAN: &str = "fbtest: the yjs trigger ran";

/// The update of one string item `z` of the client 77 at clock 0 in the root `t`.
const OWN: &[u8] = &[1, 1, 77, 0, 4, 1, 1, b't', 1, b'z', 0];

fn failed(message: impl std::fmt::Display) -> PackageError {
    PackageError { code: "fbtest_trigger", message: message.to_string() }
}

/// The mode of the row `id` of `docs`.
async fn mode_of(call: &RustTriggerCall, id: RowId) -> Result<Option<String>, PackageError> {
    let db = call.db().clone();
    let read = move || db.read(move |conn| conn.query_row("SELECT mode FROM fbtest_docs WHERE id = ?1", [id.as_str()], |row| row.get(0)));
    ferrobase_spawn::spawn_blocking(read).await.map_err(failed)?.map_err(failed)
}

fn run(call: RustTriggerCall) -> PackageFuture<'static, Result<(), PackageError>> {
    Box::pin(async move {
        let target = call.target().clone();
        match mode_of(&call, target.record.clone()).await?.as_deref() {
            Some("fail") => return Err(failed("the mode of the row fails the run")),
            Some("hang") => std::future::pending().await,
            Some("apply") => {
                call.yjs().apply(&target, OWN.to_vec(), None, None).await.map_err(|refusal| failed(format!("{refusal:?}")))?;
            }
            _ => {}
        }
        let db = call.db().clone();
        let (seq, from_seq) = (call.seq(), call.from_seq());
        let write = move || {
            db.write(move |tx| {
                tx.execute("INSERT INTO _fbtest_runs (seq, from_seq) VALUES (?1, ?2)", [seq, from_seq])
                    .map_err(|error| WriteError::ServerError(error.to_string()))
            })
        };
        ferrobase_spawn::spawn_blocking(write).await.map_err(failed)?.map_err(failed)?;
        tracing::info!("{TRIGGER_RAN}");
        Ok(())
    })
}

/// `POST /api/fbtest/yjs/apply`: `{"id"}`. Applies the fixed update to the body of the row `id` of `docs`. It is test
/// code: it takes the row from the request, with no sign-in. Only the binary of the tests has `fbtest`.
pub(crate) async fn apply(State(cx): State<Arc<PackageContext>>, Json(body): Json<Value>) -> Response {
    let target = |collection| {
        let record = RowId::from(body["id"].as_str()?);
        Some(DocTarget { collection, record, field: "body".to_string() })
    };
    let Some(target) = CollectionName::parse("fbtest/docs").ok().and_then(target) else {
        return failure(StatusCode::BAD_REQUEST, "fbtest_bad_request", "the text id is missing");
    };
    match cx.yjs().apply(&target, OWN.to_vec(), None, None).await {
        Ok(seq) => Json(json!({ "seq": seq })).into_response(),
        Err(refusal) => failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_yjs", &format!("{refusal:?}")),
    }
}

/// The triggers of `fbtest`.
pub(crate) fn triggers() -> Vec<RustYjsTrigger> {
    vec![RustYjsTrigger { field: "fbtest/docs.body", delay: Some(TRIGGER_DELAY), handler: Arc::new(run) }]
}
