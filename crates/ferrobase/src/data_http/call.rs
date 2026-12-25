//! `POST call/{name}` of the v1 data API (plan remote-cli-1, Task 15; rulings 21, 23 and 30): a call of a function of
//! the server code, as the sync socket calls it. The body is the arguments (JSON, at most 1 MiB; an empty body is
//! `null`), and the answer is `{value, seq}`, or the error body with the status of its code.
//!
//! The router checks the caller with `read` before it looks up the name, so a credential with no `read` learns nothing
//! of the functions of the server. A function of the scope `read` then needs `read`, and a function of the scope
//! `write` needs `read` and `write`: the value of each function is data (ruling 30). The call runs in a task that holds
//! the place of the credential until the call ends, also when the client goes away.
use std::net::IpAddr;
use std::sync::Arc;

use bytes::Bytes;
use ferrobase_data::CallSeq;
use ferrobase_js::ScopeNeed;
use ferrobase_sync::auth::Identity;
use ferrobase_sync::calls::{CallAnswer, CallFuture, CallRequest, FunctionScope};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

use super::errors::{ApiError, of_call};
use super::limit::InFlight;
use super::{PREFIX, json_answer};
use axum::response::Response;

/// The name of the function of a `call/{name}` path, percent-decoded.
///
/// # Errors
///
/// `invalid_request` for a name that is empty, is not UTF-8 after the decode, or has more than one segment.
pub fn name_of(path: &str) -> Result<String, ApiError> {
    let invalid = || ApiError::invalid_request("the path is not call/<package>.<name> in UTF-8");
    let rest = path.strip_prefix(PREFIX).and_then(|rest| rest.strip_prefix("/call/")).ok_or_else(invalid)?;
    if rest.is_empty() || rest.contains('/') {
        return Err(invalid());
    }
    percent_decode_str(rest).decode_utf8().map(std::borrow::Cow::into_owned).map_err(|_| invalid())
}

/// The arguments of a call: the JSON of the body; `null` for an empty body.
///
/// # Errors
///
/// `invalid_request` for a body that is not one JSON value.
pub fn args_of(body: &Bytes) -> Result<Value, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    ferrobase_json::from_slice(body).map_err(|_| ApiError::invalid_request("the body of a call is not one JSON value"))
}

/// The scope that a call of a function of `scope` needs (ruling 30): its value is data, so each function needs `read`,
/// and a function that can write needs `write` too.
#[must_use]
pub fn need_of(scope: FunctionScope) -> ScopeNeed {
    match scope {
        FunctionScope::Read => ScopeNeed::Read,
        FunctionScope::Write => ScopeNeed::ReadWrite,
    }
}

/// The call of `name` with `args` by the caller `identity` from the address `client`. The request id is also the id of
/// the call.
#[must_use]
pub fn request_of(name: String, args: Value, request_id: &str, identity: Identity, client: IpAddr) -> CallRequest {
    CallRequest {
        name,
        args,
        call_id: request_id.to_owned(),
        request_id: request_id.to_owned(),
        user: identity.user,
        scopes: identity.scopes,
        mark: identity.mark,
        binding: identity.binding,
        client: Some(client),
        commits: Arc::default(),
    }
}

/// Runs `call` in a task that holds `place` until the call ends: a client that goes away drops the answer, not the call,
/// and the place stays taken while the call runs (ruling 21). A call that panics is `500 server_error`. A 500 body has
/// `requestId`: `request_id`, the id of the request. `commits` is the record of the commits of `call`
/// ([`CallRequest::commits`]).
pub async fn run(place: InFlight, call: CallFuture, commits: Arc<CallSeq>, request_id: &str) -> Response {
    let joined = ferrobase_log::spawn(async move {
        let _held = place;
        call.await
    })
    .await;
    match joined {
        Ok(answer) => answer_of(answer, request_id),
        Err(error) => {
            tracing::error!(target: "ferrobase::data_api", %error, request_id, "the task of a call stopped with no answer");
            ApiError::new(500, "server_error", "the function failed").response_with_seq(request_id, commits.get())
        }
    }
}

/// The answer of a call that ended: `{value, seq}` (`seq` is `null` when the call wrote nothing), or the error body with
/// the status of its code (a 500 body with `requestId`, and `seq` when the call committed before it failed).
fn answer_of(answer: CallAnswer, request_id: &str) -> Response {
    match answer.outcome {
        Ok(value) => json_answer(&json!({"value": value, "seq": answer.seq})),
        Err(body) => of_call(&body).response_with_seq(request_id, answer.seq),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::limit::{CredentialLimits, LimitSettings};
    use super::*;

    /// The name of a path is percent-decoded; a path with no name, two segments or bytes that are not UTF-8 is refused.
    #[test]
    fn the_name_of_a_path() {
        assert_eq!(name_of("/api/ferrobase/v1/call/rmt.echo"), Ok("rmt.echo".to_owned()));
        assert_eq!(name_of("/api/ferrobase/v1/call/rmt%2Eecho"), Ok("rmt.echo".to_owned()));
        for path in ["/api/ferrobase/v1/call/", "/api/ferrobase/v1/call/a/b", "/api/ferrobase/v1/call/%FF"] {
            assert_eq!(name_of(path).map_err(|error| error.code), Err("invalid_request".to_owned()), "{path}");
        }
    }

    /// A call whose task panicked answers `500 server_error` with the `seq` of what it committed, and with no `seq` when
    /// it committed nothing.
    #[tokio::test]
    async fn a_panicked_call_keeps_the_seq_of_its_commits() {
        let limits = CredentialLimits::new(LimitSettings::STANDARD);
        for committed in [Some(7), None] {
            let commits = Arc::new(CallSeq::new());
            let record = commits.clone();
            let call: CallFuture = Box::pin(async move {
                if let Some(seq) = committed {
                    record.record(seq);
                }
                std::panic::resume_unwind(Box::new("a call that panics"))
            });
            let place = limits.admit("t:a", Duration::ZERO).expect("a place");
            let response = run(place, call, commits, "request-1").await;
            assert_eq!(response.status(), 500);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("the body");
            let body: Value = serde_json::from_slice(&body).expect("a JSON body");
            assert_eq!(body["error"]["code"], "server_error", "{body}");
            assert_eq!(body["error"]["seq"].as_u64(), committed, "{body}");
        }
    }

    /// An empty body is `null`; a body that is not JSON is refused.
    #[test]
    fn the_arguments_of_a_body() {
        assert_eq!(args_of(&Bytes::new()), Ok(Value::Null));
        assert_eq!(args_of(&Bytes::from_static(b" \n")), Ok(Value::Null));
        assert_eq!(args_of(&Bytes::from_static(br#"{"a": 1}"#)), Ok(json!({"a": 1})));
        assert_eq!(args_of(&Bytes::from_static(b"{")).map_err(|error| error.code), Err("invalid_request".to_owned()));
    }
}
