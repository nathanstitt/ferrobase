//! `ctx.auth.events` of server code (the read of the auth event log by managers, Task 4; ruling 7): the side request
//! `auth.events`, which hands a read of the auth event log to the auth service that the binary gives the pool.
//!
//! It is served only where the call has a caller: a route call with a caller, and a call of `rpc.define`. The `ctx` of a
//! job, `after`, cron, a hook, a seed, a migration step, a listener call and a function rule of a channel has no
//! `ctx.auth`, so a call there is a JS `TypeError` (spec 1c, section 23.1). This half checks the call that sends the
//! request, not the `ctx` that the function came from: a call from a public route with no caller, a call of a
//! `ctx.auth` kept from a route or rpc call and made in a call with no caller, and each call when no service is
//! attached get `unavailable_here`. The caller comes from the call (`SideContext::route`), never from the text of the
//! request. The caller is read again first (its `Recheck`): a caller that is gone gets `session_ended`, a fault
//! `server_busy`. An API token gets `forbidden`, and so does each kind of session that is not a sign-in session or an
//! impersonation session (fail closed). The service then reads as that caller; it never reads with full authority.
//!
//! The JS half checks that the filter is a plain object of primitives (`server_module.js`). This half reads each field
//! again and trusts none: the names, the types and the whole numbers are checked here; the service checks the values
//! (`ferrobase_auth::events_read::EventFilter::query`, the checks of R48).
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ferrobase_data::SessionKindValue;
use serde_json::Value;

use crate::route_call::{CallerGone, RouteIdentity};
use crate::side::{SideContext, Taken, error_message, unavailable_here};

/// The filter of `ctx.auth.events` as server code gave it: names and types checked, values not yet checked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthEventsFilter {
    /// Only the rows about this user.
    pub user: Option<String>,
    /// Only the rows of this kind.
    pub event: Option<String>,
    /// Only the rows with `at >= since`, in milliseconds.
    pub since: Option<i64>,
    /// Only the rows with `at < until`, in milliseconds.
    pub until: Option<i64>,
    /// Only the rows with an id below this one: the `next` of the page before.
    pub before: Option<i64>,
    /// The most rows of the page.
    pub limit: Option<i64>,
}

/// The answer of a read that the service refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthEventsRefusal {
    /// The error code that server code sees (`forbidden`, `invalid_request`, `rate_limited`, `server_busy`, ...).
    pub code: &'static str,
    /// The message that server code sees.
    pub message: String,
}

/// The work of one read: the page as JSON (`{ events, next }`, the answer of R48), or a refusal.
pub type AuthEventsFuture = Pin<Box<dyn Future<Output = Result<Value, AuthEventsRefusal>> + Send + 'static>>;

/// The read of the auth event log for server code; the binary gives it (`AuthEventsService`).
pub trait AppAuthEvents: Send + Sync {
    /// A page of the auth event log for `caller`, with `filter`. The caller was read again just before, and is the caller of a
    /// sign-in session or of an impersonation session (never an API token). The service counts the call in class G by
    /// the caller's user id, reads the reader from the users row of that id, checks the filter, and reads the page.
    fn events(&self, caller: RouteIdentity, filter: AuthEventsFilter) -> AuthEventsFuture;
}

/// The names that a request of `auth.events` may have: `op`, `h` and the six filters.
const NAMES: [&str; 8] = ["op", "h", "user", "event", "since", "until", "before", "limit"];

/// A request that passed the checks that need no service: the work that answers it.
pub(crate) type Work = Pin<Box<dyn Future<Output = String> + Send>>;

fn invalid(message: &str) -> String {
    error_message("invalid_request", message)
}

/// The caller of the call when the call may read the auth event log: a route call with a caller or a call of `rpc.define`
/// (`admin` true), and not a listener call or a seed. `None` for each other call.
fn served_caller(context: &SideContext) -> Option<RouteIdentity> {
    let scope = context.route.as_ref()?;
    if !scope.admin || context.listener.is_some() || context.seed.is_some() {
        return None;
    }
    scope.caller.clone()
}

/// The text field `field`: `None` when it is absent or null.
fn string(json: &serde_json::Map<String, Value>, field: &str) -> Result<Option<String>, String> {
    match json.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(invalid(&format!("{field} must be a string"))),
    }
}

/// The largest `limit`: the page size of the auth event log (`EVENTS_PAGE` of `ferrobase-auth`, which checks it again).
const LIMIT_MAX: i64 = 100;

/// The whole number `field`, of 1 to `max`: `None` when it is absent or null. A number that is not whole or that is
/// outside `i64` is refused here; the service checks the range.
fn whole(json: &serde_json::Map<String, Value>, field: &str, max: i64) -> Result<Option<i64>, String> {
    match json.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_i64() {
            Some(number) => Ok(Some(number)),
            None => Err(invalid(&format!("{field} must be a whole number from 1 to {max}"))),
        },
    }
}

/// Reads the request `text` of `auth.events` again, and trusts none of it.
fn read(text: &str) -> Result<AuthEventsFilter, String> {
    let Some(Value::Object(json)) = ferrobase_json::from_str::<Value>(text).ok() else {
        return Err(invalid("a request of ctx.auth.events is a JSON object"));
    };
    if let Some(name) = json.keys().find(|name| !NAMES.contains(&name.as_str())) {
        let cut: String = name.chars().take(64).collect();
        return Err(invalid(&format!("{cut} is not a filter of ctx.auth.events")));
    }
    Ok(AuthEventsFilter {
        user: string(&json, "user")?,
        event: string(&json, "event")?,
        since: whole(&json, "since", i64::MAX)?,
        until: whole(&json, "until", i64::MAX)?,
        before: whole(&json, "before", i64::MAX)?,
        limit: whole(&json, "limit", LIMIT_MAX)?,
    })
}

/// The caller as it is now: [`RouteIdentity::recheck`] on a blocking thread, or the identity as it is when it has none
/// (a test). A caller that is gone marks the record of its call (the hub closes its socket) and gets `session_ended`; a
/// fault gets `server_busy`.
async fn fresh(caller: RouteIdentity, record: Option<Arc<crate::rpc::CallSeq>>) -> Result<RouteIdentity, String> {
    let Some(recheck) = caller.recheck.clone() else { return Ok(caller) };
    let context = crate::TraceContext::capture();
    match ferrobase_log::spawn_blocking(move || context.run(|| recheck.0.check())).await {
        Ok(Ok(identity)) => Ok(identity),
        Ok(Err(CallerGone::Ended)) => {
            if let Some(record) = &record {
                record.mark_caller_gone();
            }
            Err(error_message("session_ended", "ctx.auth.events: the session of this request has ended"))
        }
        Ok(Err(CallerGone::Fault)) => {
            Err(error_message("server_busy", "ctx.auth.events: the session of this request could not be read; send it again"))
        }
        Err(cause) => {
            // The cause can name the internals of the server: it goes to the log, and server code gets a fixed message.
            tracing::error!(%cause, "the recheck of the caller of ctx.auth.events did not end");
            Err(error_message("server_error", "the caller of ctx.auth.events could not be checked"))
        }
    }
}

/// Checks the request `text` of `auth.events` and gives the work that answers it, or the answer of a refusal.
pub(crate) fn prepare(text: &str, context: &SideContext, taken: Taken) -> Result<Work, String> {
    let Some(caller) = served_caller(context) else {
        return Err(unavailable_here(
            "ctx.auth.events does not work here: it works only in a route call with a caller and in an rpc call".to_string(),
        ));
    };
    let Some(service) = context.auth_events.clone() else {
        return Err(unavailable_here("ctx.auth.events needs a server".to_string()));
    };
    let filter = read(text)?;
    // A call has as many reads in flight as it has fetches (the same permits, taken when the JS made the request); one
    // past the cap is refused at once, as `mail.send` is.
    let permit = taken.ok_or_else(|| {
        error_message("limit_exceeded", "a call has too many reads of the auth event log or fetches in flight: wait for one to end")
    })?;
    let record = context.seq.clone();
    Ok(Box::pin(async move {
        let _held = permit;
        let caller = match fresh(caller, record).await {
            Ok(caller) => caller,
            Err(answer) => return answer,
        };
        // An API token never reads the auth event log through server code (ruling 7), also when its user is a superuser.
        if caller.scopes.is_some() || caller.user.session.kind == SessionKindValue::ApiToken {
            return error_message("forbidden", "ctx.auth.events: an API token cannot read the auth event log");
        }
        // Fail closed: only a sign-in session and an impersonation session read. Each other kind (`server`, and any kind
        // that comes later) is refused.
        if !matches!(caller.user.session.kind, SessionKindValue::User | SessionKindValue::Impersonation) {
            return error_message(
                "forbidden",
                "ctx.auth.events: only the caller of a sign-in session or of an impersonation session can read the auth event log",
            );
        }
        match service.events(caller, filter).await {
            Ok(page) => page.to_string(),
            Err(refusal) => error_message(refusal.code, &refusal.message),
        }
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The refusal of the request `request`: its `error.message`; the request must be refused with `invalid_request`.
    fn refusal(request: &Value) -> String {
        let Err(answer) = read(&request.to_string()) else { panic!("the request was accepted: {request}") };
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["error"]["code"], "invalid_request", "{answer}");
        answer["error"]["message"].as_str().unwrap().to_string()
    }

    #[test]
    fn a_good_request_is_read_and_each_bad_one_is_refused_with_the_name_of_the_field() {
        let full = json!({ "op": "auth.events", "h": 1, "user": "u", "event": "sign_in", "since": 1, "until": 2, "before": 3, "limit": 4 });
        assert_eq!(
            read(&full.to_string()).unwrap(),
            AuthEventsFilter {
                user: Some("u".into()),
                event: Some("sign_in".into()),
                since: Some(1),
                until: Some(2),
                before: Some(3),
                limit: Some(4),
            }
        );
        let nulls = json!({ "op": "auth.events", "h": 1, "user": null, "since": null });
        assert_eq!(read(&nulls.to_string()).unwrap(), AuthEventsFilter::default());
        assert!(refusal(&json!({ "op": "auth.events", "h": 1, "extra": 1 })).contains("extra is not a filter"));
        assert!(refusal(&json!({ "op": "auth.events", "h": 1, "user": 5 })).contains("user must be a string"));
        assert!(refusal(&json!({ "op": "auth.events", "h": 1, "event": [] })).contains("event must be a string"));
        for field in ["since", "until", "before", "limit"] {
            for bad in [json!(1.5), json!("1"), json!(u64::MAX), json!(true)] {
                let mut request = json!({ "op": "auth.events", "h": 1 });
                request[field] = bad.clone();
                assert!(refusal(&request).contains(&format!("{field} must be a whole number")), "{field}: {bad}");
            }
        }
        for not_an_object in ["[1]", "1", "null", "{", ""] {
            let Err(answer) = read(not_an_object) else { panic!("{not_an_object} was accepted") };
            assert!(answer.contains("invalid_request"), "{not_an_object}: {answer}");
        }
    }
}
