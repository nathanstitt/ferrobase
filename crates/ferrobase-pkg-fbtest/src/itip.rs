//! The typed peer handles of the test package (plan mail-1b, Task 7, ruling 14): `fbtest` gives an `ItipReceiver` that
//! records each message, and the route `GET /api/fbtest/itip` gives the records. The probe package `fbitipprobe` takes
//! the receiver of a package by type through `PackagePool::handle` in its route `GET /api/fbitipprobe/receive`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Json;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ferrobase_packages::itip::{ItipIncoming, ItipMethod, ItipReceiver, ItipRefusal};
use ferrobase_packages::rust::PackageDecl;
use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture, PackageHandle, RustPackage};
use serde_json::{Value, json};

/// A receiver that records each message that it takes.
#[derive(Debug, Default)]
pub struct Recorder {
    taken: Mutex<Vec<ItipIncoming>>,
}

impl ItipReceiver for Recorder {
    fn receive(&self, message: ItipIncoming) -> PackageFuture<'_, Result<(), ItipRefusal>> {
        self.taken.lock().unwrap_or_else(PoisonError::into_inner).push(message);
        Box::pin(async { Ok(()) })
    }
}

/// The route `GET /api/fbtest/itip`: the messages that the receiver took, in order.
pub(crate) fn routes(recorder: &Arc<Recorder>) -> Router {
    Router::new().route("/api/fbtest/itip", get(taken)).with_state(recorder.clone())
}

async fn taken(State(recorder): State<Arc<Recorder>>) -> Json<Value> {
    let taken = recorder.taken.lock().unwrap_or_else(PoisonError::into_inner);
    let rows: Vec<Value> = taken
        .iter()
        .map(|message| {
            json!({
                "user": message.user,
                "sender": message.sender,
                "verified": message.sender_verified,
                "method": format!("{:?}", message.method),
                "message": message.message,
            })
        })
        .collect();
    Json(Value::Array(rows))
}

/// The declaration of `fbitipprobe`: a package with no peer, whose route takes the `ItipReceiver` of another package.
/// It has no peer on purpose: a live uninstall of `fbtest` leaves it installed.
pub const ITIP_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbitipprobe",
    description: "The route of this package takes the iTIP receiver of another package, to test the typed peer handles",
    ..crate::FAIL_PROBE_DECL
};

/// The message that the probe hands to a receiver.
fn probe_message() -> ItipIncoming {
    ItipIncoming {
        user: "probe-user".to_string(),
        sender: "organizer@example.test".to_string(),
        sender_verified: true,
        method: ItipMethod::Request,
        ical: "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n".to_string(),
        message: "<probe@example.test>".to_string(),
    }
}

/// The test package of the typed peer handles: no service, no seed.
pub struct ItipProbe;

impl RustPackage for ItipProbe {
    fn decl(&self) -> &'static PackageDecl {
        &ITIP_PROBE_DECL
    }

    fn router(&self, cx: &Arc<PackageContext>) -> Router {
        Router::new().route("/api/fbitipprobe/receive", get(receive)).with_state(cx.clone())
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Ok(PackageHandle::none()) })
    }
}

/// `GET /api/fbitipprobe/receive?package=<name>`: `{"handle": "none"}` when `<name>` gives no `ItipReceiver`, else the
/// probe message goes to its `receive` and the answer is `{"handle": "received"}`.
async fn receive(State(cx): State<Arc<PackageContext>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let Some(package) = query.get("package") else {
        return crate::failure(StatusCode::BAD_REQUEST, "fbitipprobe_package_missing", "the query has no package");
    };
    let Some(pool) = cx.pool() else {
        return crate::failure(StatusCode::SERVICE_UNAVAILABLE, "fbitipprobe_no_pool", "the server code is not ready");
    };
    let Some(receiver) = pool.handle::<dyn ItipReceiver>(package) else {
        return Json(json!({ "handle": "none" })).into_response();
    };
    match receiver.receive(probe_message()).await {
        Ok(()) => Json(json!({ "handle": "received" })).into_response(),
        Err(refusal) => crate::failure(StatusCode::CONFLICT, &refusal.code, &refusal.message),
    }
}
