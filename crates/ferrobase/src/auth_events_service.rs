//! The read of the audit log for server code (`ctx.auth.events`; the read of the audit log by managers, Task 4): the
//! [`AppAuthEvents`] of the binary, over the auth service.
//!
//! The pool rechecked the caller and refused an API token before it calls this. Here each call counts in class G by the
//! caller's user id (the server's own counters, `Auth::throttle`), then the reader is read again from the users row of
//! that id (a superuser reads each row, a manager the manager view, each other user is `forbidden`), then the filter
//! gets the checks of R48 (`EventFilter::query`), then the page is read. It never reads with full authority: the reader
//! is always the caller.
use std::sync::{Arc, Weak};

use ferrobase_auth::events_read::EventFilter;
use ferrobase_auth::throttle::{LimitClass, ThrottleKey};
use ferrobase_auth::{Auth, AuthError};
use ferrobase_js::RouteIdentity;
use ferrobase_js::auth_events::{AppAuthEvents, AuthEventsFilter, AuthEventsFuture, AuthEventsRefusal};
use serde_json::Value;

/// The read of the audit log of server code. It holds the service weakly: the pool holds this value, and the service must
/// not live as long as the pool.
pub struct AuthEventsService(Weak<Auth>);

impl AuthEventsService {
    /// The read through the auth service `auth`.
    #[must_use]
    pub fn of(auth: &Arc<Auth>) -> AuthEventsService {
        AuthEventsService(Arc::downgrade(auth))
    }
}

/// The refusal of an auth error. A fault of the server (a status of 500 or more but `server_busy` and `read_only`) gets
/// a fixed message, and its cause goes to the log only: a storage message is not for server code.
fn refusal_of(error: AuthError) -> AuthEventsRefusal {
    if error.status >= 500 && !matches!(error.code, "server_busy" | "read_only") {
        tracing::error!(code = error.code, cause = %error.message, "the read of the audit log for server code failed");
        return AuthEventsRefusal { code: "server_error", message: "the audit log could not be read".to_string() };
    }
    AuthEventsRefusal { code: error.code, message: error.message }
}

/// The read of one call, on a blocking thread: the count of class G, the reader, the checks of the filter, the page.
fn read(auth: &Auth, user: &str, filter: AuthEventsFilter) -> Result<Value, AuthEventsRefusal> {
    auth.throttle().check(LimitClass::G, &ThrottleKey::User(user.to_string())).map_err(refusal_of)?;
    let reader = auth.event_reader_of_user(user).map_err(refusal_of)?;
    let AuthEventsFilter { user: subject, event, since, until, before, limit } = filter;
    let query = EventFilter { user: subject, event, since, until, before, limit }.query().map_err(refusal_of)?;
    let page = auth.read_events(&reader, query).map_err(refusal_of)?;
    serde_json::to_value(page).map_err(|error| {
        tracing::error!(%error, "a page of the audit log for server code is not JSON");
        AuthEventsRefusal { code: "server_error", message: "the audit log could not be read".to_string() }
    })
}

impl AppAuthEvents for AuthEventsService {
    fn events(&self, caller: RouteIdentity, filter: AuthEventsFilter) -> AuthEventsFuture {
        let auth = self.0.clone();
        // An impersonation caller has the user it acts as here, as `ctx.db` has.
        let user = caller.user.id.to_string();
        Box::pin(async move {
            let Some(auth) = auth.upgrade() else {
                return Err(AuthEventsRefusal { code: "server_busy", message: "the server is stopping".to_string() });
            };
            match ferrobase_log::spawn_blocking(move || read(&auth, &user, filter)).await {
                Ok(answer) => answer,
                Err(error) => {
                    tracing::error!(%error, "the read of the audit log for server code did not end");
                    Err(AuthEventsRefusal { code: "server_error", message: "the audit log could not be read".to_string() })
                }
            }
        })
    }
}
