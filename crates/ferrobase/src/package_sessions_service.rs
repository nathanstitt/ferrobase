//! The sessions service of server code (the package-sessions design): the [`AppSessions`] of the binary, over the auth
//! service and the app mail.
//!
//! An email-proof code gets the auth normal form of its email (`invalid_email` otherwise) and the class K counts of auth
//! before the pool makes it; the pool then stores it and this service mails it with the app mail (`mail.sendsPerMinute`
//! applies). A redeem in a route call checks class T of the client address first, and a wrong code of an email-proof code
//! counts there. `ensure` and `start` hand the request to the auth service on a blocking thread, with the proof of the
//! call; `start` uses only a proof of the package of the call.
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Weak};

use ferrobase_auth::http::address::limit_key;
use ferrobase_auth::http::session_routes::refresh_cookie;
use ferrobase_auth::package_sessions::{EnsureArgs, ProvedEmail, StartArgs};
use ferrobase_auth::service::Request;
use ferrobase_auth::sessions::Which;
use ferrobase_auth::throttle::{LimitClass, ThrottleKey};
use ferrobase_auth::{Actor, Auth, AuthError};
use ferrobase_data::PackageName;
use ferrobase_data::grants::SessionsGrant;
use ferrobase_js::mail::{AppMail, AppMailContent, AppMailRefusal, AppMailRequest};
use ferrobase_js::package_sessions::{
    AppSessions, CODE_PLACE, EnsureRequest, MailCodeRequest, SessionsFuture, SessionsRefusal, StartRequest, StartedSession,
};
use serde_json::json;
use zeroize::Zeroizing;

/// The sessions service of server code. It holds the auth service weakly: the pool holds this value, and the service must
/// not live as long as the pool.
pub struct PackageSessionsService {
    auth: Weak<Auth>,
    mail: Arc<dyn AppMail>,
}

impl PackageSessionsService {
    /// The service over `auth`, which mails through `mail`.
    #[must_use]
    pub fn of(auth: &Arc<Auth>, mail: Arc<dyn AppMail>) -> PackageSessionsService {
        PackageSessionsService { auth: Arc::downgrade(auth), mail }
    }

    fn auth(&self) -> Result<Arc<Auth>, SessionsRefusal> {
        self.auth.upgrade().ok_or_else(stopping)
    }
}

/// The refusal while the server stops: the auth service is gone.
fn stopping() -> SessionsRefusal {
    SessionsRefusal { code: "server_busy", status: 503, message: "the server is stopping".to_string() }
}

/// The refusal of an auth error. A fault of the server (a status of 500 or more but `server_busy` and `read_only`) gets a
/// fixed message, and its cause goes to the log only.
fn refusal_of(error: AuthError) -> SessionsRefusal {
    if error.status >= 500 && !matches!(error.code, "server_busy" | "read_only") {
        tracing::error!(code = error.code, cause = %error.message, "a request of the sessions service of server code failed");
        return SessionsRefusal { code: "server_error", status: 500, message: "the request could not be served".to_string() };
    }
    SessionsRefusal { code: error.code, status: error.status, message: error.message }
}

/// The refusal of a fault of the server, with a fixed message.
fn server_error() -> SessionsRefusal {
    SessionsRefusal { code: "server_error", status: 500, message: "the request could not be served".to_string() }
}

/// `ctx.auth.sessions.start` on a blocking thread: the write of the session, then its hand-over to the slot of the route
/// request. A browser gets its refresh token only in the cookie that Rust sets, never in the body (R15). A session that
/// the slot does not take (the route answered first), or whose answer cannot be made, ends with the reason
/// `route_failed`, and the answer is `server_error`.
fn start_in_slot(auth: &Auth, request: &StartRequest, grant: &SessionsGrant) -> Result<serde_json::Value, SessionsRefusal> {
    // Only the proof of this package counts: a proof of another package proves nothing here.
    let proof_email = request.proof.as_ref().filter(|proof| proof.package == request.package).map(|proof| proof.email.as_str());
    let client = &request.client;
    let http = Request { ip: client.ip, user_agent: &client.user_agent, browser: client.browser };
    let mut answer = auth
        .package_start(StartArgs {
            package: &request.package,
            grant,
            proof_email,
            user: &request.user,
            reason: &request.reason,
            ttl_ms: request.ttl_ms,
            request: &http,
        })
        .map_err(refusal_of)?;
    let id = answer.session.id.clone();
    let token = if client.browser { answer.refresh_token.take().map(Zeroizing::new) } else { None };
    let cookie = match token {
        None => Ok(None),
        Some(token) => refresh_cookie(&token, auth.settings().session_idle_days)
            .and_then(|value| value.to_str().ok().map(|text| Some(Zeroizing::new(text.to_string()))))
            .ok_or("the refresh cookie is not a header value"),
    };
    let body = serde_json::to_value(&answer).map_err(|_| "the answer is not JSON");
    let ready = cookie.and_then(|cookie| body.map(|body| (cookie, body)));
    let (cookie, body) = match ready {
        Ok(ready) => ready,
        Err(fault) => {
            tracing::error!(fault, "a start of server code has no answer: its session ends");
            end_route_failed(auth, &id);
            return Err(server_error());
        }
    };
    match request.slot.finish(StartedSession { id, cookie }) {
        Ok(()) => Ok(body),
        // The answer of the route went out before the start ended: no answer carries the session, so it ends.
        Err(back) => {
            tracing::warn!(package = %request.package, "a route answered before its session start ended: the session ends");
            end_route_failed(auth, &back.id);
            Err(SessionsRefusal { code: "server_error", status: 500, message: "the route answered before the session started".to_string() })
        }
    }
}

/// Ends the session `session` of a route call that no answer carries, with the reason `route_failed`. A failure goes to
/// the log: the session then ends at its idle or ttl limit.
fn end_route_failed(auth: &Auth, session: &str) {
    if let Err(error) = auth.end_sessions(Which::One(session), "route_failed", &Actor::System, None) {
        tracing::error!(code = error.code, cause = %error.message, "a session of a failed route did not end");
    }
}

/// The refusal of a mail that the app mail did not send. Its message holds no address and no text.
fn mail_refusal(refused: AppMailRefusal) -> SessionsRefusal {
    let status = match refused.code {
        "rate_limited" => 429,
        "invalid_request" => 400,
        "not_found" => 404,
        _ => 502,
    };
    SessionsRefusal { code: refused.code, status, message: refused.message }
}

impl AppSessions for PackageSessionsService {
    fn code_check(&self, _package: &PackageName, ip: IpAddr, email: &str) -> Result<String, SessionsRefusal> {
        let auth = self.auth()?;
        let normal = ferrobase_auth::names::email(email).map_err(refusal_of)?;
        auth.package_code_check(&normal, ip).map_err(refusal_of)?;
        Ok(normal)
    }

    fn send_code(&self, request: MailCodeRequest) -> SessionsFuture {
        let MailCodeRequest { email, code, mail, .. } = request;
        // The texts with the code go only to the mail service: no log line holds them. They are plain `String`s (the
        // type of `AppMailContent`), so they are not wiped when they are dropped; only `code` itself is.
        let fill = |text: &str| text.replacen(CODE_PLACE, code.as_str(), 1);
        let content = AppMailContent::Given { subject: mail.subject, text: fill(&mail.text), html: mail.html.as_deref().map(fill) };
        let sent = self.mail.send(AppMailRequest { to: email, reply_to: None, content });
        Box::pin(async move {
            sent.await.map_err(mail_refusal)?;
            Ok(json!({}))
        })
    }

    fn ensure(&self, request: EnsureRequest) -> SessionsFuture {
        let auth = self.auth.clone();
        Box::pin(async move {
            let Some(grant) = request.grant.clone() else {
                let message = format!("ctx.auth.users.ensure needs the capability sessions of the package {}", request.package);
                return Err(SessionsRefusal { code: "capability_missing", status: 403, message });
            };
            let auth = auth.upgrade().ok_or_else(stopping)?;
            let ensured = ferrobase_log::spawn_blocking(move || {
                let proof = request.proof.as_ref().map(|proof| ProvedEmail { package: &proof.package, email: &proof.email });
                auth.package_ensure(EnsureArgs {
                    package: &request.package,
                    grant: &grant,
                    proof,
                    email: &request.email,
                    name: request.name.as_deref(),
                    ip: request.client.ip,
                    user_agent: &request.client.user_agent,
                })
            })
            .await;
            match ensured {
                Ok(Ok(ensured)) => Ok(ensured.answer()),
                Ok(Err(error)) => Err(refusal_of(error)),
                Err(error) => {
                    tracing::error!(%error, "an ensure of server code did not run");
                    Err(SessionsRefusal { code: "server_error", status: 500, message: "the request could not be served".to_string() })
                }
            }
        })
    }

    fn start_check(&self, reason: &str, ttl_ms: Option<i64>) -> Result<(), SessionsRefusal> {
        let auth = self.auth()?;
        ferrobase_auth::package_sessions::check_reason(reason).map_err(refusal_of)?;
        match ttl_ms {
            Some(ttl) => ferrobase_auth::package_sessions::check_ttl(auth.settings(), ttl).map_err(refusal_of),
            None => Ok(()),
        }
    }

    fn start(&self, request: StartRequest) -> SessionsFuture {
        let Some(grant) = request.grant.clone() else {
            let message = format!("ctx.auth.sessions.start needs the capability sessions of the package {}", request.package);
            return Box::pin(std::future::ready(Err(SessionsRefusal { code: "capability_missing", status: 403, message })));
        };
        // The host refuses a browser of another origin before the slot; this check fails closed when it did not.
        if request.client.browser && !request.client.origin_allowed {
            let message = "ctx.auth.sessions.start: the origin of the request is not allowed".to_string();
            return Box::pin(std::future::ready(Err(SessionsRefusal { code: "origin_refused", status: 403, message })));
        }
        let auth = match self.auth() {
            Ok(auth) => auth,
            Err(refusal) => return Box::pin(std::future::ready(Err(refusal))),
        };
        // The work starts now, on a blocking thread that runs to its end when the future is dropped: the write and the
        // hand-over of the session to the slot are one piece of work, so a committed session is either in the slot or
        // ended.
        let started = ferrobase_log::spawn_blocking(move || start_in_slot(&auth, &request, &grant));
        Box::pin(async move {
            started.await.unwrap_or_else(|error| {
                tracing::error!(%error, "a start of server code did not run");
                Err(server_error())
            })
        })
    }

    fn end_started(&self, session: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let auth = self.auth.clone();
        Box::pin(async move {
            let Some(auth) = auth.upgrade() else { return };
            if let Err(error) = ferrobase_log::spawn_blocking(move || end_route_failed(&auth, &session)).await {
                tracing::error!(%error, "the end of a session of a failed route did not run");
            }
        })
    }

    fn failed_proof(&self, ip: IpAddr) {
        if let Some(auth) = self.auth.upgrade() {
            auth.throttle().fail(LimitClass::T, &ThrottleKey::Address(limit_key(ip)));
        }
    }

    fn proof_check(&self, ip: IpAddr) -> Result<(), SessionsRefusal> {
        let auth = self.auth()?;
        auth.throttle().check(LimitClass::T, &ThrottleKey::Address(limit_key(ip))).map_err(refusal_of)
    }
}
