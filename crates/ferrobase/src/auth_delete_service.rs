//! The user delete of server code (`auth.admin.remove` and `auth.removeSelf`; plan offboard, rulings C4 and C6): the
//! [`AppAuthDelete`] of the binary, over the auth service.
//!
//! The pool rechecked the caller and refused each caller that is not of a sign-in session before it calls this. Here the
//! delete runs on a blocking thread, as the user of the call: `ops::user_delete_as_server` checks the rights of that user
//! over the target in the delete, and `ops::account_delete_as_server` checks the fresh step-up proof of the session of the
//! call. The event names the package of the server code. The origin of the request (address, user agent) is not in the
//! event: server code has no such origin for an rpc call or a listener call.
use std::sync::{Arc, Weak};

use ferrobase_auth::ops::{DeleteRequest, account_delete_as_server, user_delete_as_server};
use ferrobase_auth::{Auth, AuthError, Caller};
use ferrobase_data::{PackageName, SessionKindValue};
use ferrobase_js::RouteIdentity;
use ferrobase_js::auth_delete::{AppAuthDelete, AuthDeleteFuture, AuthDeleteRefusal, AuthDeleteRequest, AuthDeleteTarget};
use ferrobase_sync::auth::{Scopes, SessionKind};
use serde_json::Value;

/// The user delete of server code. It holds the service weakly: the pool holds this value, and the service must not live
/// as long as the pool.
pub struct AuthDeleteService(Weak<Auth>);

impl AuthDeleteService {
    /// The delete through the auth service `auth`.
    #[must_use]
    pub fn of(auth: &Arc<Auth>) -> AuthDeleteService {
        AuthDeleteService(Arc::downgrade(auth))
    }
}

fn server_error() -> AuthDeleteRefusal {
    AuthDeleteRefusal { code: "server_error", message: "the user could not be deleted".to_string(), reason: None }
}

/// The refusal of an auth error. A fault of the server (a status of 500 or more but `server_busy`, `read_only` and the
/// codes of the offboard) gets a fixed message, and its cause goes to the log only. An `offboard_refused` carries the
/// reason of the package that refused.
fn refusal_of(error: AuthError) -> AuthDeleteRefusal {
    let kept = matches!(error.code, "server_busy" | "read_only" | "offboard_failed" | "offboard_unavailable");
    if error.status >= 500 && !kept {
        tracing::error!(code = error.code, cause = %error.message, "a user delete of server code failed");
        return server_error();
    }
    let reason = error.detail.as_deref().and_then(|detail| detail.get("reason")).and_then(Value::as_str).map(ToString::to_string);
    AuthDeleteRefusal { code: error.code, message: error.message, reason }
}

/// The auth caller of the route caller `caller`, with the kind and the scopes of its own session. The pool refuses an
/// API token and an impersonation session first; the auth ops refuse them again, so the kind must be the real one. An
/// API token has no session row here: its session is the empty text, which no row has. A route caller is never of the
/// kind `server`; if one was, it gets a kind that the ops refuse.
fn caller_of(caller: &RouteIdentity) -> Caller {
    let kind = match caller.user.session.kind {
        SessionKindValue::User => SessionKind::User,
        SessionKindValue::ApiToken | SessionKindValue::Server => SessionKind::ApiToken,
        SessionKindValue::Impersonation => SessionKind::Impersonation,
        // A package session cannot call R44 or R57, and the pool refuses it here first; the ops refuse its kind again.
        SessionKindValue::Package => SessionKind::Package,
    };
    Caller {
        user: caller.user.id.clone(),
        session: caller.session.clone().unwrap_or_default(),
        kind,
        scopes: caller.scopes.map(|scopes| Scopes { read: scopes.read, write: scopes.write, admin: false }),
    }
}

/// One delete, on a blocking thread.
fn delete(auth: &Auth, caller: &RouteIdentity, package: &PackageName, request: AuthDeleteRequest) -> Result<Value, AuthDeleteRefusal> {
    let AuthDeleteRequest { target, transfer_to, options, dry_run } = request;
    let options = DeleteRequest::options_of(options).map_err(refusal_of)?;
    let request = DeleteRequest { transfer_to, options, dry_run };
    let caller = caller_of(caller);
    let answer = match target {
        AuthDeleteTarget::User(id) => user_delete_as_server(auth, Some(&caller), package.as_str(), &id, &request),
        AuthDeleteTarget::OwnAccount => account_delete_as_server(auth, Some(&caller), package.as_str(), &request),
    }
    .map_err(refusal_of)?;
    serde_json::to_value(answer).map_err(|error| {
        tracing::error!(%error, "the answer of a user delete of server code is not JSON");
        server_error()
    })
}

impl AppAuthDelete for AuthDeleteService {
    fn delete(&self, caller: RouteIdentity, package: PackageName, request: AuthDeleteRequest) -> AuthDeleteFuture {
        let auth = self.0.clone();
        Box::pin(async move {
            let Some(auth) = auth.upgrade() else {
                return Err(AuthDeleteRefusal { code: "server_busy", message: "the server is stopping".to_string(), reason: None });
            };
            match ferrobase_log::spawn_blocking(move || delete(&auth, &caller, &package, request)).await {
                Ok(answer) => answer,
                Err(error) => {
                    tracing::error!(%error, "a user delete of server code did not end");
                    Err(server_error())
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ruling 26 (G226): an offboard step over the change cap is `write_too_large` (413); server code gets that code and
    /// its message, not `server_error`.
    #[test]
    fn a_write_too_large_keeps_its_code() {
        let refusal = refusal_of(AuthError::new("write_too_large", 413, "the rows are too large"));
        assert_eq!(refusal.code, "write_too_large");
        assert_eq!(refusal.message, "the rows are too large");
        assert_eq!(refusal.reason, None);
    }
}
