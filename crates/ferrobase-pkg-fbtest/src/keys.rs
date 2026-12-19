//! The key routes of the test package (plan mail-1b, Task 3): they give the bodies of a request to the seal and the keyed
//! hash handles of the context (`cx.seal()`, `cx.mac()`), so that a test sees each answer of the handles on a real binary.
//! Each byte value of a body is base64url with no padding. No answer and no log line holds a plain value or a key.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use data_encoding::BASE64URL_NOPAD;
use ferrobase_auth::secrets::PackageKeyError;
use ferrobase_data::WriteError;
use ferrobase_packages::package_handles::{PackageMac, PackageSeal};
use ferrobase_packages::rust_package::PackageContext;
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{SEALED, failure, storage_failure};

/// The routes `POST /api/fbtest/keys/{seal,open,sign,verify,store}`.
pub(crate) fn routes(cx: &Arc<PackageContext>) -> Router {
    Router::new()
        .route("/api/fbtest/keys/seal", post(seal))
        .route("/api/fbtest/keys/open", post(open))
        .route("/api/fbtest/keys/sign", post(sign))
        .route("/api/fbtest/keys/verify", post(verify))
        .route("/api/fbtest/keys/store", post(store))
        .with_state(cx.clone())
}

/// A refused request: its status, its code and a message that holds no value.
struct Refusal {
    status: StatusCode,
    code: String,
    message: &'static str,
}

impl Refusal {
    fn bad(code: &str, message: &'static str) -> Refusal {
        Refusal { status: StatusCode::BAD_REQUEST, code: code.to_owned(), message }
    }

    fn internal(code: &str, message: &'static str) -> Refusal {
        Refusal { status: StatusCode::INTERNAL_SERVER_ERROR, code: code.to_owned(), message }
    }

    /// A refusal of a handle: 400 with the code of the error (`invalid_label`, `open_failed`), 500 for `storage` and
    /// `other_key`.
    fn key(error: &PackageKeyError) -> Refusal {
        let message = "the key handle refused the request";
        match error {
            PackageKeyError::InvalidLabel | PackageKeyError::OpenFailed => Refusal::bad(&error.to_string(), message),
            PackageKeyError::Storage | PackageKeyError::OtherKey => Refusal::internal(&error.to_string(), message),
        }
    }

    fn response(&self) -> Response {
        failure(self.status, &self.code, self.message)
    }
}

/// The answer 200 with `body`, or the answer of the refusal.
fn answer(result: Result<Value, Refusal>) -> Response {
    match result {
        Ok(body) => Json(body).into_response(),
        Err(refusal) => refusal.response(),
    }
}

/// The body of `seal`, `open`, `sign` and `verify`. `value` is the plain value (seal, sign, verify), `sealed` the sealed
/// value (open) and `mac` the MAC (verify).
#[derive(Deserialize)]
struct KeyBody {
    label: String,
    #[serde(default)]
    aad: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    sealed: String,
    #[serde(default)]
    mac: String,
}

/// The bytes of one base64url field.
fn bytes(field: &'static str, text: &str) -> Result<Zeroizing<Vec<u8>>, Refusal> {
    BASE64URL_NOPAD.decode(text.as_bytes()).map(Zeroizing::new).map_err(|_| Refusal::bad("fbtest_base64", field))
}

fn seal_of(cx: &PackageContext) -> Result<&PackageSeal, Refusal> {
    cx.seal().ok_or_else(|| Refusal::internal("fbtest_no_seal", "the context has no seal handle"))
}

fn mac_of(cx: &PackageContext) -> Result<&PackageMac, Refusal> {
    cx.mac().ok_or_else(|| Refusal::internal("fbtest_no_mac", "the context has no keyed hash handle"))
}

/// `{label, aad, value}` -> 200 `{sealed}`.
async fn seal(State(cx): State<Arc<PackageContext>>, Json(body): Json<KeyBody>) -> Response {
    answer(seal_body(&cx, &body))
}

fn seal_body(cx: &PackageContext, body: &KeyBody) -> Result<Value, Refusal> {
    let (aad, value) = (bytes("aad", &body.aad)?, bytes("value", &body.value)?);
    let sealed = seal_of(cx)?.seal(&body.label, &aad, &value).map_err(|error| Refusal::key(&error))?;
    Ok(json!({ "sealed": BASE64URL_NOPAD.encode(&sealed) }))
}

/// `{label, aad, sealed}` -> 200 `{value}`, or 400 `open_failed`.
async fn open(State(cx): State<Arc<PackageContext>>, Json(body): Json<KeyBody>) -> Response {
    answer(open_body(&cx, &body))
}

fn open_body(cx: &PackageContext, body: &KeyBody) -> Result<Value, Refusal> {
    let (aad, sealed) = (bytes("aad", &body.aad)?, bytes("sealed", &body.sealed)?);
    let value = seal_of(cx)?.open(&body.label, &aad, &sealed).map_err(|error| Refusal::key(&error))?;
    Ok(json!({ "value": BASE64URL_NOPAD.encode(&value) }))
}

/// `{label, value}` -> 200 `{mac}`.
async fn sign(State(cx): State<Arc<PackageContext>>, Json(body): Json<KeyBody>) -> Response {
    answer(sign_body(&cx, &body))
}

fn sign_body(cx: &PackageContext, body: &KeyBody) -> Result<Value, Refusal> {
    let value = bytes("value", &body.value)?;
    let mac = mac_of(cx)?.sign(&body.label, &value).map_err(|error| Refusal::key(&error))?;
    Ok(json!({ "mac": BASE64URL_NOPAD.encode(&mac) }))
}

/// `{label, value, mac}` -> 200 `{valid}`.
async fn verify(State(cx): State<Arc<PackageContext>>, Json(body): Json<KeyBody>) -> Response {
    answer(verify_body(&cx, &body))
}

fn verify_body(cx: &PackageContext, body: &KeyBody) -> Result<Value, Refusal> {
    let (value, mac) = (bytes("value", &body.value)?, bytes("mac", &body.mac)?);
    let valid = mac_of(cx)?.verify(&body.label, &value, &mac).map_err(|error| Refusal::key(&error))?;
    Ok(json!({ "valid": valid }))
}

/// The body of `store`: the row `id` of `_fbtest_sealed` with its `aad`, and one of `value` (a plain value, sealed in the
/// write) or `sealed` (a value of `keys/seal`, made before the write).
#[derive(Deserialize)]
struct StoreBody {
    id: String,
    aad: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    sealed: Option<String>,
}

/// What a store gives for one row.
enum Input {
    Plain(Zeroizing<Vec<u8>>),
    Sealed(Zeroizing<Vec<u8>>),
}

/// The input, the aad and the seal handle of a store.
fn store_parts(cx: &PackageContext, body: &StoreBody) -> Result<(Input, Zeroizing<Vec<u8>>, PackageSeal), Refusal> {
    let input = match (&body.value, &body.sealed) {
        (Some(value), None) => Input::Plain(bytes("value", value)?),
        (None, Some(sealed)) => Input::Sealed(bytes("sealed", sealed)?),
        _ => return Err(Refusal::bad("fbtest_store_body", "the body has one of value and sealed")),
    };
    Ok((input, bytes("aad", &body.aad)?, seal_of(cx)?.clone()))
}

/// `{id, aad, value | sealed}` -> 204: the row of `_fbtest_sealed` with a value sealed with the label `sealed`, through
/// `PackageSeal::write`. A plain `value` is sealed with the key of the write. A `sealed` value is opened with the key of
/// the write first, so a value of a replaced key is refused (400 `open_failed`) and no row is stored.
async fn store(State(cx): State<Arc<PackageContext>>, Json(body): Json<StoreBody>) -> Response {
    let (input, aad, seal) = match store_parts(&cx, &body) {
        Ok(parts) => parts,
        Err(refusal) => return refusal.response(),
    };
    let (db, id) = (cx.db().clone(), body.id);
    let written = tokio::task::spawn_blocking(move || {
        seal.write(&db, move |tx, keys| {
            let stored = match input {
                Input::Plain(value) => keys.seal(SEALED.label, &aad, &value),
                Input::Sealed(sealed) => keys.open(SEALED.label, &aad, &sealed).map(|_| sealed.to_vec()),
            };
            let stored = match stored {
                Ok(stored) => stored,
                Err(error) => return Ok(Err(error)),
            };
            tx.execute("INSERT INTO _fbtest_sealed (id, aad, value) VALUES (?1, ?2, ?3)", rusqlite::params![id, aad.as_slice(), stored])
                .map_err(|error| WriteError::Storage(error.to_string()))?;
            Ok(Ok(()))
        })
    })
    .await;
    match written {
        Ok(Ok(Ok(()))) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(Err(error))) => Refusal::key(&error).response(),
        Ok(Err(error)) => storage_failure(&error.to_string()),
        Err(error) => storage_failure(&error.to_string()),
    }
}
