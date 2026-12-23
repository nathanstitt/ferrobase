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
use ferrobase_auth::package_sessions::{EnsureArgs, ProvedEmail, StartArgs};
use ferrobase_auth::service::Request;
use ferrobase_auth::sessions::Which;
use ferrobase_auth::throttle::{LimitClass, ThrottleKey};
use ferrobase_auth::{Actor, Auth, AuthError};
use ferrobase_data::PackageName;
use ferrobase_js::mail::{AppMail, AppMailContent, AppMailRefusal, AppMailRequest};
use ferrobase_js::package_sessions::{
    AppSessions, CODE_PLACE, EnsureRequest, MailCodeRequest, SessionsFuture, SessionsRefusal, StartRequest,
};
use serde_json::json;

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
        let auth = self.auth.clone();
        Box::pin(async move {
            let Some(grant) = request.grant.clone() else {
                let message = format!("ctx.auth.sessions.start needs the capability sessions of the package {}", request.package);
                return Err(SessionsRefusal { code: "capability_missing", status: 403, message });
            };
            let auth = auth.upgrade().ok_or_else(stopping)?;
            let browser = request.client.browser;
            let started = ferrobase_log::spawn_blocking(move || {
                // Only the proof of this package counts: a proof of another package proves nothing here.
                let proof_email = request.proof.as_ref().filter(|proof| proof.package == request.package).map(|proof| proof.email.as_str());
                let client = &request.client;
                let http = Request { ip: client.ip, user_agent: &client.user_agent, browser: client.browser };
                auth.package_start(StartArgs {
                    package: &request.package,
                    grant: &grant,
                    proof_email,
                    user: &request.user,
                    reason: &request.reason,
                    ttl_ms: request.ttl_ms,
                    request: &http,
                })
            })
            .await;
            match started {
                Ok(Ok(mut answer)) => {
                    // A browser gets its refresh token only in the cookie that Rust sets, never in the body (R15).
                    if browser {
                        answer.refresh_token = None;
                    }
                    serde_json::to_value(&answer).map_err(|error| {
                        tracing::error!(%error, "the answer of a start of server code is not JSON");
                        SessionsRefusal { code: "server_error", status: 500, message: "the request could not be served".to_string() }
                    })
                }
                Ok(Err(error)) => Err(refusal_of(error)),
                Err(error) => {
                    tracing::error!(%error, "a start of server code did not run");
                    Err(SessionsRefusal { code: "server_error", status: 500, message: "the request could not be served".to_string() })
                }
            }
        })
    }

    fn end_started(&self, session: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let auth = self.auth.clone();
        Box::pin(async move {
            let Some(auth) = auth.upgrade() else { return };
            let ended =
                ferrobase_log::spawn_blocking(move || auth.end_sessions(Which::One(&session), "route_failed", &Actor::System, None)).await;
            match ended {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => tracing::error!(code = error.code, cause = %error.message, "a session of a failed route did not end"),
                Err(error) => tracing::error!(%error, "the end of a session of a failed route did not run"),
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
