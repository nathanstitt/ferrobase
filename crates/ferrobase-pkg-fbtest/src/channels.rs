//! The channels of `fbtest` (plan 2d-2, Task 8), so that each rule kind of a Rust channel and the publish of a Rust
//! package have a test on the hub: `fbtest.feed` (signed-in users subscribe and publish), `fbtest.notes` (the row rule
//! `read` on `fbtest/shared`) and `fbtest.gated` (a function rule), and the route `POST /api/fbtest/feed`, which writes one
//! row and then publishes its id.
//!
//! The route is test code: it takes the id of the row from the request, with no sign-in. Only the binary of the tests has
//! `fbtest`.
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use ferrobase_data::{CollectionName, Op, Row, Value as RowValue, WriteError, is_ulid};
use ferrobase_js::channels::RowCan;
use ferrobase_packages::package_channels::{RustChannel, RustChannelRule, RustRuleCall};
use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture};
use serde::Deserialize;
use serde_json::json;

use crate::failure;

/// The largest message of `fbtest.feed` in bytes of JSON text.
pub const FEED_MAX_BYTES: usize = 1024;

/// The title of the row that the rule of `fbtest.gated` writes for a key that is a row id.
pub const GATED_TITLE: &str = "gated";

/// The rule of `fbtest.gated`: the key `open` passes and `shut` does not; `boom` panics, `fail` gives an `Err` and `hang`
/// never ends (each of them must refuse). A key that is a row id writes a row of `fbtest/items` with that id through the
/// database of the user, ignores the result of the write and passes: a rule that swallows a refusal.
fn gated(call: RustRuleCall) -> PackageFuture<'static, Result<bool, PackageError>> {
    Box::pin(async move {
        match call.key() {
            Some("open") => Ok(true),
            Some("boom") => panic!("the rule of fbtest.gated panics for the key boom"),
            Some("fail") => Err(PackageError { code: "fbtest_fail", message: "the rule of fbtest.gated fails for the key fail".into() }),
            Some("hang") => std::future::pending().await,
            Some(id) if is_ulid(id) => {
                let row: Row = BTreeMap::from([
                    ("id".to_string(), RowValue::Text(id.into())),
                    ("title".to_string(), RowValue::Text(GATED_TITLE.into())),
                ]);
                let items = CollectionName::parse("fbtest/items")
                    .map_err(|error| PackageError { code: "fbtest_items", message: error.to_string() })?;
                // The result is ignored on purpose: the hub must refuse a user whom the recheck found gone all the same.
                let _ = call.db().write(vec![Op::Insert { collection: items, row }]).await;
                Ok(true)
            }
            _ => Ok(false),
        }
    })
}

/// The channels of `fbtest`.
pub(crate) fn channels() -> Vec<RustChannel> {
    vec![
        RustChannel {
            name: "feed",
            subscribe: RustChannelRule::SignedIn,
            publish: Some(RustChannelRule::SignedIn),
            max_bytes: Some(FEED_MAX_BYTES),
            publish_per_second: None,
        },
        RustChannel {
            name: "notes",
            subscribe: RustChannelRule::Row { collection: "fbtest/shared", can: RowCan::Read },
            publish: None,
            max_bytes: None,
            publish_per_second: None,
        },
        RustChannel {
            name: "gated",
            subscribe: RustChannelRule::Function(Arc::new(gated)),
            publish: None,
            max_bytes: None,
            publish_per_second: None,
        },
    ]
}

/// `POST /api/fbtest/feed`.
pub(crate) fn routes(cx: &Arc<PackageContext>) -> Router {
    Router::new().route("/api/fbtest/feed", axum::routing::post(feed)).with_state(cx.clone())
}

#[derive(Deserialize)]
struct Feed {
    id: String,
}

/// Writes the row `id` of `fbtest/items` with the database of the package, and after the write returned (it has
/// committed then) publishes `{ id }` to `fbtest.feed`. The answer is `{ id }`.
async fn feed(State(cx): State<Arc<PackageContext>>, Json(body): Json<Feed>) -> Response {
    let Some(channels) = cx.channels().cloned() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "fbtest_no_channels", "the binary gave this package no channels");
    };
    let (db, id) = (cx.db().clone(), body.id.clone());
    let written = ferrobase_spawn::spawn_blocking(move || {
        db.write(move |tx| {
            tx.execute("INSERT INTO fbtest_items (id, title) VALUES (?1, 'feed')", [&id])
                .map(drop)
                .map_err(|error| WriteError::Storage(error.to_string()))
        })
    })
    .await;
    match written {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return failure(StatusCode::CONFLICT, error.code(), &error.to_string()),
        Err(error) => return failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_task", &error.to_string()),
    }
    match channels.publish("fbtest.feed", None, json!({ "id": body.id })) {
        Ok(()) => Json(json!({ "id": body.id })).into_response(),
        Err(error) => failure(StatusCode::BAD_REQUEST, error.code, &error.message),
    }
}
