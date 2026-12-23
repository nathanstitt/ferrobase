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
use ferrobase_data::PackageName;
use ferrobase_js::RouteIdentity;
use ferrobase_js::auth_delete::{AppAuthDelete, AuthDeleteFuture, AuthDeleteRefusal, AuthDeleteRequest, AuthDeleteTarget};
use ferrobase_sync::auth::SessionKind;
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

/// One delete, on a blocking thread.
fn delete(auth: &Auth, caller: &RouteIdentity, package: &PackageName, request: AuthDeleteRequest) -> Result<Value, AuthDeleteRefusal> {
    let AuthDeleteRequest { target, transfer_to, options, dry_run } = request;
    let options = DeleteRequest::options_of(options).map_err(refusal_of)?;
    let request = DeleteRequest { transfer_to, options, dry_run };
    let answer = match target {
        AuthDeleteTarget::User(id) => user_delete_as_server(auth, Some(&caller.user.id), package.as_str(), &id, &request),
        AuthDeleteTarget::OwnAccount => {
            // The pool passes only the caller of a sign-in session; with no session row there is no proof to check.
            let own = caller.session.as_ref().map(|session| Caller {
                user: caller.user.id.clone(),
                session: session.clone(),
                kind: SessionKind::User,
                scopes: None,
            });
            account_delete_as_server(auth, own.as_ref(), package.as_str(), &request)
        }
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
