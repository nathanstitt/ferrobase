//! `auth.admin.remove` and `auth.removeSelf` of server code (plan offboard, rulings C4 and C6): the side request
//! `auth.delete`, which hands a user delete to the auth service that the binary gives the pool.
//!
//! It is served only where the call has a user: a route call with a caller, a call of `rpc.define` and a listener call
//! whose connection has a user. A public route with no caller, a job, `after`, cron, a seed, a migration step and a
//! function rule of a channel get `unavailable_here`; a guard, a hook and an offboard hook too (`Lease::serve` refuses each
//! side request of a hook), and so does a call in a transaction (the delete needs the writer that the transaction holds).
//! The user and the session come from the call (`SideContext::route`), never from the text of the request. The caller is
//! read again first (its `Recheck`). Only the caller of a sign-in session may delete: an API token and an impersonation
//! session get `not_allowed`, as on R44 and R57 (fail closed). The service then deletes as that user.
//!
//! The JS half checks the form (`server_module.js`). This half reads each field again and trusts none of it.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ferrobase_data::{PackageName, SessionKindValue};
use serde_json::Value;

use crate::route_call::{CallerGone, RouteIdentity};
use crate::side::{SideContext, Taken, error_message, unavailable_here};

/// What server code asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum AuthDeleteTarget {
    /// `auth.admin.remove(user)`: the delete of another user, as the caller (ruling C4).
    User(String),
    /// `auth.removeSelf()`: the caller deletes the own account (ruling C6).
    OwnAccount,
}

/// A user delete of server code, with its form checked.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthDeleteRequest {
    /// Whom to delete.
    pub target: AuthDeleteTarget,
    /// The new owner of the declared rows; `None` keeps them. Always `None` for a self-delete.
    pub transfer_to: Option<String>,
    /// The options for the offboard steps, as server code gave them; the service checks their size.
    pub options: Option<Value>,
    /// True for a dry run.
    pub dry_run: bool,
}

/// The answer of a delete that the service refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthDeleteRefusal {
    /// The error code that server code sees (`not_allowed`, `offboard_refused`, `reauth_required`, ...).
    pub code: &'static str,
    /// The message that server code sees.
    pub message: String,
    /// The reason of an `offboard_refused`: the code of the package that refused.
    pub reason: Option<String>,
}

/// The work of one delete: the answer as JSON (`{ reassigned, packages, dryRun }`), or a refusal.
pub type AuthDeleteFuture = Pin<Box<dyn Future<Output = Result<Value, AuthDeleteRefusal>> + Send + 'static>>;

/// The user delete for server code; the binary gives it (`AuthDeleteService`).
pub trait AppAuthDelete: Send + Sync {
    /// The delete of `request` as `caller`, for the server code of `package`. The caller was read again just before, and is
    /// the caller of a sign-in session. The service checks the rights of the caller (and for a self-delete the fresh
    /// step-up proof of its session) in the delete.
    fn delete(&self, caller: RouteIdentity, package: PackageName, request: AuthDeleteRequest) -> AuthDeleteFuture;
}

/// The names that a request of `auth.delete` may have.
const NAMES: [&str; 7] = ["op", "h", "self", "user", "transferTo", "options", "dryRun"];

/// A request that passed the checks that need no service: the work that answers it.
pub(crate) type Work = Pin<Box<dyn Future<Output = String> + Send>>;

fn invalid(message: &str) -> String {
    error_message("invalid_request", message)
}

/// Where a user delete may run: a route call, a call of `rpc.define` and a listener call (`admin` true), and not a seed.
/// `Some(caller)` there (`None` when the call has no user: a public route with no caller, a listener before
/// `authenticate`); `None` for each other call.
fn served_caller(context: &SideContext) -> Option<Option<RouteIdentity>> {
    let scope = context.route.as_ref()?;
    if !scope.admin || context.seed.is_some() {
        return None;
    }
    Some(scope.caller.clone())
}

/// The text field `field`: `None` when it is absent or null.
fn string(json: &serde_json::Map<String, Value>, field: &str) -> Result<Option<String>, String> {
    match json.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(invalid(&format!("{field} must be a string"))),
    }
}

/// Reads the request `text` of `auth.delete` again, and trusts none of it.
fn read(text: &str) -> Result<AuthDeleteRequest, String> {
    let Some(Value::Object(json)) = ferrobase_json::from_str::<Value>(text).ok() else {
        return Err(invalid("a request of a user delete is a JSON object"));
    };
    if let Some(name) = json.keys().find(|name| !NAMES.contains(&name.as_str())) {
        let cut: String = name.chars().take(64).collect();
        return Err(invalid(&format!("{cut} is not an option of a user delete")));
    }
    let own = match json.get("self") {
        Some(Value::Bool(own)) => *own,
        _ => return Err(invalid("self must be a boolean")),
    };
    let dry_run = match json.get("dryRun") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(dry_run)) => *dry_run,
        Some(_) => return Err(invalid("dryRun must be a boolean")),
    };
    // The JS half sends the options as their JSON text: a side request carries primitives only.
    let options = match string(&json, "options")? {
        None => None,
        Some(text) => Some(ferrobase_json::from_str::<Value>(&text).map_err(|_| invalid("options must be a JSON object"))?),
    };
    let transfer_to = string(&json, "transferTo")?;
    let target = match (own, string(&json, "user")?) {
        (true, None) if transfer_to.is_some() => return Err(invalid("a self-delete keeps the rows: it takes no transferTo")),
        (true, None) => AuthDeleteTarget::OwnAccount,
        (false, Some(user)) => AuthDeleteTarget::User(user),
        (true, Some(_)) => return Err(invalid("a self-delete names no user")),
        (false, None) => return Err(invalid("auth.admin.remove needs the id of a user")),
    };
    Ok(AuthDeleteRequest { target, transfer_to, options, dry_run })
}

/// The caller as it is now: [`RouteIdentity::recheck`] on a blocking thread, or the identity as it is when it has none
/// (a test). A caller that is gone marks the record of its call and gets `session_ended`; a fault gets `server_busy`.
async fn fresh(caller: RouteIdentity, record: Option<Arc<crate::rpc::CallSeq>>) -> Result<RouteIdentity, String> {
    let Some(recheck) = caller.recheck.clone() else { return Ok(caller) };
    let context = crate::TraceContext::capture();
    match ferrobase_log::spawn_blocking(move || context.run(|| recheck.0.check())).await {
        Ok(Ok(identity)) => Ok(identity),
        Ok(Err(CallerGone::Ended)) => {
            if let Some(record) = &record {
                record.mark_caller_gone();
            }
            Err(error_message("session_ended", "a user delete: the session of this request has ended"))
        }
        Ok(Err(CallerGone::Fault)) => {
            Err(error_message("server_busy", "a user delete: the session of this request could not be read; send it again"))
        }
        Err(cause) => {
            // The cause can name the internals of the server: it goes to the log, and server code gets a fixed message.
            tracing::error!(%cause, "the recheck of the caller of a user delete did not end");
            Err(error_message("server_error", "the caller of a user delete could not be checked"))
        }
    }
}

/// The answer text of a refusal of the service: an `offboard_refused` carries the reason of the package.
fn refusal_text(refusal: &AuthDeleteRefusal) -> String {
    let error = serde_json::json!({ "code": refusal.code, "message": refusal.message, "reason": refusal.reason });
    serde_json::json!({ "error": error }).to_string()
}

/// Checks the request `text` of `auth.delete` and gives the work that answers it, or the answer of a refusal.
pub(crate) fn prepare(text: &str, context: &SideContext, taken: Taken) -> Result<Work, String> {
    let Some(caller) = served_caller(context) else {
        return Err(unavailable_here(
            "a user delete of server code works only in a route call, an rpc call and a listener call".to_string(),
        ));
    };
    // The delete acts as the user of the call (ruling C4): with no user there is no one with rights over the target.
    let Some(caller) = caller else {
        return Err(error_message("not_allowed", "a user delete of server code needs the user of the calling route"));
    };
    let Some(service) = context.auth_delete.clone() else {
        return Err(unavailable_here("a user delete of server code needs a server".to_string()));
    };
    let Some(package) = context.fetch.package.clone() else {
        return Err(unavailable_here("a user delete of server code needs the package of the call".to_string()));
    };
    let request = read(text)?;
    // A delete waits on the blocking pool for the writer: one past the cap of the call is refused at once.
    let permit = taken
        .ok_or_else(|| error_message("limit_exceeded", "a call has too many user deletes or fetches in flight: wait for one to end"))?;
    let record = context.seq.clone();
    Ok(Box::pin(async move {
        let _held = permit;
        let caller = match fresh(caller, record).await {
            Ok(caller) => caller,
            Err(answer) => return answer,
        };
        // Fail closed: only the caller of a sign-in session deletes. An API token and an impersonation session cannot use
        // R44 or R57, so they cannot delete through server code either; each other kind is refused too.
        if caller.scopes.is_some() || caller.user.session.kind != SessionKindValue::User {
            return error_message("not_allowed", "a user delete of server code needs the caller of a sign-in session");
        }
        match service.delete(caller, package, request).await {
            Ok(answer) => answer.to_string(),
            Err(refusal) => refusal_text(&refusal),
        }
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn code_of(request: &Value) -> String {
        let Err(answer) = read(&request.to_string()) else { panic!("the request was accepted: {request}") };
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["error"]["code"], "invalid_request", "{answer}");
        answer["error"]["message"].as_str().unwrap().to_string()
    }

    #[test]
    fn a_good_request_is_read_and_each_bad_one_is_refused() {
        let full =
            json!({ "op": "auth.delete", "h": 1, "self": false, "user": "u", "transferTo": "t", "options": "{\"a\":1}", "dryRun": true });
        assert_eq!(
            read(&full.to_string()).unwrap(),
            AuthDeleteRequest {
                target: AuthDeleteTarget::User("u".into()),
                transfer_to: Some("t".into()),
                options: Some(json!({ "a": 1 })),
                dry_run: true,
            }
        );
        let own = json!({ "op": "auth.delete", "h": 1, "self": true });
        assert_eq!(
            read(&own.to_string()).unwrap(),
            AuthDeleteRequest { target: AuthDeleteTarget::OwnAccount, transfer_to: None, options: None, dry_run: false }
        );
        assert!(code_of(&json!({ "op": "auth.delete", "h": 1, "self": true, "extra": 1 })).contains("extra is not an option"));
        assert!(code_of(&json!({ "op": "auth.delete", "h": 1 })).contains("self must be a boolean"));
        assert!(code_of(&json!({ "op": "auth.delete", "h": 1, "self": true, "transferTo": "t" })).contains("no transferTo"));
        assert!(code_of(&json!({ "op": "auth.delete", "h": 1, "self": true, "user": "u" })).contains("names no user"));
        assert!(code_of(&json!({ "op": "auth.delete", "h": 1, "self": false })).contains("needs the id"));
        assert!(code_of(&json!({ "op": "auth.delete", "h": 1, "self": false, "user": 5 })).contains("user must be a string"));
        assert!(code_of(&json!({ "op": "auth.delete", "h": 1, "self": true, "dryRun": 1 })).contains("dryRun must be a boolean"));
        assert!(code_of(&json!({ "op": "auth.delete", "h": 1, "self": true, "options": "{" })).contains("options must be"));
    }
}
