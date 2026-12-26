//! The errors of the DAV layer and their response bodies (spec 20).

use std::fmt::Write as _;

use crate::xml::names::{NS_CALDAV, NS_CARDDAV, NS_DAV, NS_FERROBASE};
use crate::xml::text::esc;
use crate::xml::write::{PROLOG, XML_CONTENT_TYPE, write_precondition};
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;

/// A precondition or postcondition element of an error body (RFC 4918 section 16): its namespace, its local name and
/// the hrefs that it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Precondition {
    /// The namespace URI.
    pub ns: &'static str,
    /// The local name.
    pub local: &'static str,
    /// The hrefs inside the element.
    pub hrefs: Vec<String>,
}

impl Precondition {
    /// A precondition of the namespace `DAV:` with no href.
    #[must_use]
    pub fn dav(local: &'static str) -> Precondition {
        Precondition { ns: NS_DAV, local, hrefs: Vec::new() }
    }

    /// A precondition of the namespace of CalDAV (RFC 4791) with no href.
    #[must_use]
    pub fn caldav(local: &'static str) -> Precondition {
        Precondition { ns: NS_CALDAV, local, hrefs: Vec::new() }
    }

    /// A precondition of the namespace of CardDAV (RFC 6352) with no href.
    #[must_use]
    pub fn carddav(local: &'static str) -> Precondition {
        Precondition { ns: NS_CARDDAV, local, hrefs: Vec::new() }
    }
}

/// A refusal of a DAV request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DavError {
    /// A plain refusal.
    #[error("dav refusal {status}: {code}")]
    Status {
        /// The HTTP status.
        status: u16,
        /// The precondition element of the body.
        precondition: Option<Precondition>,
        /// The code of the `F:code` element.
        code: &'static str,
    },
    /// A hook that failed: 500 with an error id.
    #[error("dav hook failed: {error_id}")]
    HookFailed {
        /// The id that the log line of the failure has too.
        error_id: String,
    },
    /// A hook that refused: 403, 409 or 507.
    #[error("dav hook refused with {status}")]
    HookRefused {
        /// The HTTP status.
        status: u16,
        /// The reason that the hook gave.
        reason: String,
    },
    /// No credentials, another scheme, or a refused sign-in.
    #[error("dav unauthorized")]
    Unauthorized {
        /// The realm of the challenge.
        realm: String,
    },
    /// The sign-in throttle.
    #[error("dav throttled")]
    Throttled {
        /// The seconds to wait.
        retry_after: u64,
    },
    /// The hash queue is full.
    #[error("dav busy")]
    Busy {
        /// The seconds to wait.
        retry_after: u64,
    },
    /// The app is in read-only mode (plan 9-1, ruling 14): the write did not run. 503 with `Retry-After`, as the other
    /// surfaces of the app; the client sends the request again later.
    #[error("dav read-only")]
    ReadOnly,
    /// A method that a partial stage does not serve.
    #[error("dav not implemented")]
    NotImplemented,
}

/// The default realm, for a realm that a header cannot carry.
const FALLBACK_REALM: &str = "Ferrobase";

/// The pieces of an error body.
struct ErrorBody<'a> {
    precondition: Option<&'a Precondition>,
    code: &'a str,
    error_id: Option<&'a str>,
    reason: Option<&'a str>,
}

impl ErrorBody<'_> {
    /// The body: the precondition element, the code, and the optional error id and reason. It names no value of a row.
    fn render(&self) -> String {
        let mut out = format!("{PROLOG}<D:error xmlns:D=\"{NS_DAV}\" xmlns:F=\"{NS_FERROBASE}\">");
        if let Some(precondition) = self.precondition {
            write_precondition(&mut out, precondition, &["D", "F"]);
        }
        let _ = write!(out, "<F:code>{}</F:code>", esc(self.code));
        if let Some(error_id) = self.error_id {
            let _ = write!(out, "<F:error-id>{}</F:error-id>", esc(error_id));
        }
        if let Some(reason) = self.reason {
            let _ = write!(out, "<F:reason>{}</F:reason>", esc(reason));
        }
        out.push_str("</D:error>");
        out
    }
}

/// The challenge of a 401. A quote or a backslash of the realm is escaped.
fn challenge(realm: &str) -> HeaderValue {
    let quoted = realm.replace('\\', "\\\\").replace('"', "\\\"");
    HeaderValue::from_str(&format!("Basic realm=\"{quoted}\", charset=\"UTF-8\""))
        .unwrap_or_else(|_| HeaderValue::from_static("Basic realm=\"Ferrobase\", charset=\"UTF-8\""))
}

impl DavError {
    /// The response of the refusal.
    #[must_use]
    pub fn into_response(self) -> Response {
        let mut body = ErrorBody { precondition: None, code: "", error_id: None, reason: None };
        let need_privileges = Precondition::dav("need-privileges");
        let mut extra = Vec::new();
        let status = match &self {
            DavError::Status { status, precondition, code } => {
                body.precondition = precondition.as_ref();
                body.code = code;
                *status
            }
            DavError::HookFailed { error_id } => {
                body.code = "dav_hook_failed";
                body.error_id = Some(error_id);
                500
            }
            DavError::HookRefused { status, reason } => {
                body.code = "dav_hook_refused";
                body.reason = Some(reason);
                match *status {
                    403 => {
                        body.precondition = Some(&need_privileges);
                        403
                    }
                    409 | 507 => *status,
                    // A hook can name any status; only these three are the answers of a refusal.
                    _ => 500,
                }
            }
            DavError::Unauthorized { realm } => {
                body.code = "unauthorized";
                let realm = if realm.is_empty() { FALLBACK_REALM } else { realm };
                extra.push((header::WWW_AUTHENTICATE, challenge(realm)));
                401
            }
            DavError::Throttled { retry_after } => {
                body.code = "throttled";
                extra.push((header::RETRY_AFTER, HeaderValue::from(*retry_after)));
                429
            }
            DavError::Busy { retry_after } => {
                body.code = "busy";
                extra.push((header::RETRY_AFTER, HeaderValue::from(*retry_after)));
                503
            }
            DavError::ReadOnly => {
                body.code = "read_only";
                extra.push((header::RETRY_AFTER, HeaderValue::from(ferrobase_data::READ_ONLY_RETRY_AFTER_SECONDS)));
                503
            }
            DavError::NotImplemented => {
                body.code = "not_implemented";
                501
            }
        };
        let mut response = Response::new(Body::from(body.render()));
        *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(XML_CONTENT_TYPE));
        for (name, value) in extra {
            response.headers_mut().insert(name, value);
        }
        response
    }
}
