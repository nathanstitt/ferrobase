//! The test package of Ferrobase (plan 4b). It has one collection, one private table, two registries, a setting, a
//! secret, a listener and a top-level path, so that each part of a Rust package has a test that runs on a real binary.
//! No product build holds it: the binary lists it only under the cargo feature `pkg-fbtest`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ferrobase_data::WriteError;
use ferrobase_js::{Cardinality, EntryOutcome, RegistryDecl, RegistryForm, ValueFault};
use ferrobase_packages::manifest::ConfigType;
use ferrobase_packages::rust::{CapabilitiesDecl, EmbeddedMigration, KeyDecl, ListenerDecl, PackageDecl};
use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture, PackageHandle, RustPackage};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tracing::Instrument;

/// The most bytes of a token and of a label.
const MAX_TEXT_BYTES: usize = 64;

/// The function registry `fbtest.echo`: an entry gets `{ text }` and gives an object with a text `text`.
const ECHO: RegistryDecl = RegistryDecl {
    name: "fbtest.echo",
    form: RegistryForm::Function,
    cardinality: Cardinality::Many,
    check: check_echo,
    limit: Duration::from_secs(5),
    max_entries: 8,
    failure: "the echo route leaves out the answer of a failed entry",
};

/// The data registry `fbtest.labels`: each entry is a text of 1 to 64 bytes.
const LABELS: RegistryDecl = RegistryDecl {
    name: "fbtest.labels",
    form: RegistryForm::Data,
    cardinality: Cardinality::Many,
    check: check_label,
    limit: Duration::ZERO,
    max_entries: 16,
    failure: "a data entry is never called",
};

/// The declaration of `fbtest`.
pub const DECL: PackageDecl = PackageDecl {
    name: "fbtest",
    version: env!("CARGO_PKG_VERSION"),
    crate_name: env!("CARGO_PKG_NAME"),
    description: "The test package of Ferrobase",
    peer_versions: &[],
    schema: Some(include_str!("../schema.compiled.json")),
    migrations: &[
        EmbeddedMigration { name: "0001_items.sql", sql: include_str!("../migrations/0001_items.sql") },
        EmbeddedMigration { name: "0002_tokens.sql", sql: include_str!("../migrations/0002_tokens.sql") },
    ],
    private_tables: &["_fbtest_tokens"],
    registries: &[ECHO, LABELS],
    config: &[KeyDecl {
        key: "greeting",
        key_type: ConfigType::String,
        default: Some("\"hello\""),
        description: "The text that the listener writes to each connection",
    }],
    secrets: &[KeyDecl {
        key: "token",
        key_type: ConfigType::String,
        default: None,
        description: "The secret that makes the package active",
    }],
    required: &["token"],
    listeners: &[ListenerDecl { name: "greet", port: 7070 }],
    top_level_paths: &["/.well-known/fbtest"],
    capabilities: CapabilitiesDecl { fetch: &[], sql: false },
};

fn check_echo(value: &Value) -> Result<(), ValueFault> {
    let Some(object) = value.as_object() else {
        return Err(ValueFault::new("$", "is not an object"));
    };
    match object.get("text") {
        Some(Value::String(_)) => Ok(()),
        _ => Err(ValueFault::new("$.text", "is not a text")),
    }
}

fn check_label(value: &Value) -> Result<(), ValueFault> {
    match value.as_str() {
        Some(text) if (1..=MAX_TEXT_BYTES).contains(&text.len()) => Ok(()),
        _ => Err(ValueFault::new("$", "is not a text of 1 to 64 bytes")),
    }
}

/// The test package.
pub struct Fbtest;

impl RustPackage for Fbtest {
    fn decl(&self) -> &'static PackageDecl {
        &DECL
    }

    fn router(&self, cx: &Arc<PackageContext>) -> Router {
        Router::new()
            .route("/api/fbtest/state", get(state))
            .route("/api/fbtest/tokens", axum::routing::post(add_token))
            .route("/api/fbtest/echo", get(echo))
            .route("/api/fbtest/labels", get(labels))
            .route("/.well-known/fbtest", get(well_known))
            .route("/.well-known/fbtest/{*rest}", get(well_known))
            .with_state(cx.clone())
    }

    fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async move {
            let Some(socket) = cx.take_listener("greet") else {
                return Ok(PackageHandle::none());
            };
            let fault = |error: std::io::Error| PackageError { code: "fbtest_listener", message: error.to_string() };
            socket.set_nonblocking(true).map_err(fault)?;
            let listener = tokio::net::TcpListener::from_std(socket).map_err(fault)?;
            let greeting = cx.setting("greeting").and_then(Value::as_str).unwrap_or_default().to_string();
            let mut task = AbortOnDrop(tokio::spawn(greet(listener, greeting).instrument(cx.span())));
            Ok(PackageHandle::new(move || {
                Box::pin(async move {
                    task.0.abort();
                    // The task ends by the abort; its result is a cancellation.
                    let _ = (&mut task.0).await;
                })
            }))
        })
    }
}

/// Aborts its task when it drops: a handle that drops with no `stop` (a later package failed to start) leaves no task.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Writes the greeting to each connection and closes it.
async fn greet(listener: tokio::net::TcpListener, greeting: String) {
    let line = format!("{greeting}\r\n");
    loop {
        let (mut stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "the greet listener stopped");
                return;
            }
        };
        if let Err(error) = stream.write_all(line.as_bytes()).await {
            tracing::debug!(%error, "a greeting was not written");
            continue;
        }
        if let Err(error) = stream.shutdown().await {
            tracing::debug!(%error, "a connection was not closed clean");
        }
    }
}

fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

fn storage_failure(message: &str) -> Response {
    tracing::warn!(error = message, "a database call of fbtest failed");
    failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_storage", "the database call failed")
}

async fn state(State(cx): State<Arc<PackageContext>>) -> Response {
    let db = cx.db().clone();
    // The database calls block their thread (`PackageDb`), so they run on the blocking pool.
    let count = tokio::task::spawn_blocking(move || {
        db.read(|conn| conn.query_row("SELECT count(*) FROM _fbtest_tokens", [], |row| row.get::<_, i64>(0)))
    })
    .await;
    match count {
        Ok(Ok(tokens)) => Json(json!({ "greeting": cx.setting("greeting"), "tokens": tokens })).into_response(),
        Ok(Err(error)) => storage_failure(&error.to_string()),
        Err(error) => storage_failure(&error.to_string()),
    }
}

async fn add_token(State(cx): State<Arc<PackageContext>>, body: String) -> Response {
    if !(1..=MAX_TEXT_BYTES).contains(&body.len()) {
        return failure(StatusCode::BAD_REQUEST, "fbtest_token_invalid", "a token is a text of 1 to 64 bytes");
    }
    let db = cx.db().clone();
    let written = tokio::task::spawn_blocking(move || {
        db.write(move |tx| match tx.execute("INSERT INTO _fbtest_tokens (id, value) VALUES (?1, ?1)", [&body]) {
            Ok(_) => Ok(true),
            // A refused row leaves the transaction sound: the statement is the unit that failed.
            Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ConstraintViolation => Ok(false),
            Err(error) => Err(WriteError::Storage(error.to_string())),
        })
    })
    .await;
    match written {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => failure(StatusCode::CONFLICT, "fbtest_token_exists", "the token is stored already"),
        Ok(Err(error)) => storage_failure(&error.to_string()),
        Err(error) => storage_failure(&error.to_string()),
    }
}

async fn echo(State(cx): State<Arc<PackageContext>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let Some(text) = query.get("text") else {
        return failure(StatusCode::BAD_REQUEST, "fbtest_text_missing", "the query has no text");
    };
    let Some(pool) = cx.pool() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "fbtest_no_pool", "the server code is not ready");
    };
    match pool.call_registry("fbtest.echo", &json!({ "text": text }), None).await {
        Ok(answers) => {
            let rows: Vec<Value> = answers
                .into_iter()
                .map(|answer| {
                    let value = match answer.outcome {
                        EntryOutcome::Answered(value) => value,
                        other => json!({ "error": other.code() }),
                    };
                    json!({ "package": answer.package.to_string(), "answer": value })
                })
                .collect();
            Json(rows).into_response()
        }
        Err(error) => failure(StatusCode::INTERNAL_SERVER_ERROR, error.code(), &error.to_string()),
    }
}

async fn labels(State(cx): State<Arc<PackageContext>>) -> Response {
    let Some(pool) = cx.pool() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "fbtest_no_pool", "the server code is not ready");
    };
    match pool.registry_data("fbtest.labels") {
        Ok(values) => {
            let rows: Vec<Value> =
                values.into_iter().map(|entry| json!({ "package": entry.package.to_string(), "value": entry.value })).collect();
            Json(rows).into_response()
        }
        Err(error) => failure(StatusCode::INTERNAL_SERVER_ERROR, error.code(), &error.to_string()),
    }
}

async fn well_known() -> &'static str {
    "fbtest"
}
