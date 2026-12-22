//! The writer of multistatus bodies (spec 13.2). Each text and each attribute value is escaped.

use std::fmt::Write as _;

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;

use crate::error::Precondition;
use crate::xml::names::{PREFIXES, PropName, prefix_for};
use crate::xml::read::XmlValue;
use crate::xml::text::esc;

/// The type of each XML body that the package sends.
pub const XML_CONTENT_TYPE: &str = "application/xml; charset=\"utf-8\"";

/// The prolog of each body.
pub(crate) const PROLOG: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>";

/// A 207 body.
#[derive(Debug, Clone, PartialEq)]
pub struct Multistatus {
    /// The responses.
    pub responses: Vec<MsResponse>,
    /// The `DAV:sync-token` of a sync report.
    pub sync_token: Option<String>,
}

/// One `DAV:response`.
#[derive(Debug, Clone, PartialEq)]
pub enum MsResponse {
    /// A response with propstats.
    Props {
        /// The href of the resource.
        href: String,
        /// The propstats.
        propstats: Vec<PropStat>,
    },
    /// A response with one status.
    Status {
        /// The href of the resource.
        href: String,
        /// The HTTP status.
        status: u16,
        /// The error element.
        error: Option<Precondition>,
    },
}

/// A `DAV:propstat`.
#[derive(Debug, Clone, PartialEq)]
pub struct PropStat {
    /// The HTTP status.
    pub status: u16,
    /// The properties.
    pub props: Vec<(PropName, PropValue)>,
    /// The error element.
    pub error: Option<Precondition>,
}

/// The value of a property in a response.
#[derive(Debug, Clone, PartialEq)]
pub enum PropValue {
    /// An empty element.
    Empty,
    /// Text.
    Text(String),
    /// One `DAV:href`.
    Href(String),
    /// Some `DAV:href` elements.
    Hrefs(Vec<String>),
    /// Inner XML that the caller made; the caller owns its escaping.
    Xml(String),
    /// A `DAV:resourcetype`: one empty element for each name.
    ResourceType(Vec<PropName>),
    /// A dead property: its inner XML, with its `xml:lang` on the property element.
    Dead(XmlValue),
}

/// The prefixes that the root of a multistatus declares.
const DECLARED: [&str; 6] = ["D", "C", "CARD", "CS", "A", "F"];

/// The tag of an element and the namespace declaration that it needs: a name with a prefix that the root declares has
/// none; another name has `xmlns` on the element itself.
fn tag(ns: &str, local: &str, declared: &[&str]) -> (String, String) {
    match prefix_for(ns) {
        Some(prefix) if declared.contains(&prefix) => (format!("{prefix}:{local}"), String::new()),
        Some(prefix) => (format!("{prefix}:{local}"), format!(" xmlns:{prefix}=\"{}\"", esc(ns))),
        None if ns.is_empty() => (local.to_string(), String::new()),
        None => (local.to_string(), format!(" xmlns=\"{}\"", esc(ns))),
    }
}

fn text_element(out: &mut String, local: &str, text: &str) {
    let _ = write!(out, "<D:{local}>{}</D:{local}>", esc(text));
}

/// The `DAV:status` text of a status code.
fn status_line(status: u16) -> String {
    let reason = StatusCode::from_u16(status).ok().and_then(|code| code.canonical_reason()).unwrap_or("Unknown");
    format!("HTTP/1.1 {status} {reason}")
}

/// A precondition element with its hrefs; `declared` lists the prefixes that the root element declares.
pub(crate) fn write_precondition(out: &mut String, precondition: &Precondition, declared: &[&str]) {
    let (tag, declaration) = tag(precondition.ns, precondition.local, declared);
    if precondition.hrefs.is_empty() {
        let _ = write!(out, "<{tag}{declaration}/>");
        return;
    }
    let _ = write!(out, "<{tag}{declaration}>");
    for href in &precondition.hrefs {
        text_element(out, "href", href);
    }
    let _ = write!(out, "</{tag}>");
}

fn write_error(out: &mut String, precondition: Option<&Precondition>) {
    if let Some(precondition) = precondition {
        out.push_str("<D:error>");
        write_precondition(out, precondition, &DECLARED);
        out.push_str("</D:error>");
    }
}

fn write_prop(out: &mut String, name: &PropName, value: &PropValue) {
    let (name_tag, declaration) = tag(&name.ns, &name.local, &DECLARED);
    match value {
        PropValue::Empty => {
            let _ = write!(out, "<{name_tag}{declaration}/>");
            return;
        }
        PropValue::Text(text) => {
            let _ = write!(out, "<{name_tag}{declaration}>{}", esc(text));
        }
        PropValue::Href(href) => {
            let _ = write!(out, "<{name_tag}{declaration}>");
            text_element(out, "href", href);
        }
        PropValue::Hrefs(hrefs) => {
            let _ = write!(out, "<{name_tag}{declaration}>");
            for href in hrefs {
                text_element(out, "href", href);
            }
        }
        PropValue::Dead(value) => {
            let lang = value.lang.as_deref().map(|lang| format!(" xml:lang=\"{}\"", esc(lang))).unwrap_or_default();
            if value.xml.is_empty() {
                let _ = write!(out, "<{name_tag}{declaration}{lang}/>");
                return;
            }
            let _ = write!(out, "<{name_tag}{declaration}{lang}>{}", value.xml);
        }
        PropValue::Xml(xml) => {
            let _ = write!(out, "<{name_tag}{declaration}>{xml}");
        }
        PropValue::ResourceType(types) => {
            let _ = write!(out, "<{name_tag}{declaration}>");
            for kind in types {
                let (kind_tag, kind_declaration) = tag(&kind.ns, &kind.local, &DECLARED);
                let _ = write!(out, "<{kind_tag}{kind_declaration}/>");
            }
        }
    }
    let _ = write!(out, "</{name_tag}>");
}

fn write_propstat(out: &mut String, propstat: &PropStat) {
    out.push_str("<D:propstat><D:prop>");
    for (name, value) in &propstat.props {
        write_prop(out, name, value);
    }
    let _ = write!(out, "</D:prop><D:status>{}</D:status>", status_line(propstat.status));
    write_error(out, propstat.error.as_ref());
    out.push_str("</D:propstat>");
}

fn write_response(out: &mut String, response: &MsResponse) {
    out.push_str("<D:response>");
    match response {
        MsResponse::Props { href, propstats } => {
            text_element(out, "href", href);
            for propstat in propstats {
                write_propstat(out, propstat);
            }
        }
        MsResponse::Status { href, status, error } => {
            text_element(out, "href", href);
            let _ = write!(out, "<D:status>{}</D:status>", status_line(*status));
            write_error(out, error.as_ref());
        }
    }
    out.push_str("</D:response>");
}

/// The prolog and the start tag of a multistatus.
fn open_multistatus() -> String {
    let mut out = String::from(PROLOG);
    out.push_str("<D:multistatus");
    for (prefix, ns) in PREFIXES {
        let _ = write!(out, " xmlns:{prefix}=\"{ns}\"");
    }
    out.push('>');
    out
}

/// The XML of one response, so that a writer of a long answer can count its bytes as it goes (plan dav-3, P6).
pub(crate) fn response_xml(response: &MsResponse) -> String {
    let mut out = String::new();
    write_response(&mut out, response);
    out
}

/// The start of a multistatus body (the prolog and the start tag). A writer of a long answer adds the XML of each
/// response (from [`response_xml`]) to it and gives it to [`multistatus_close`], so the body is in one buffer.
pub(crate) fn multistatus_open() -> String {
    open_multistatus()
}

/// The 207 response of `out`, a body from [`multistatus_open`] with its responses; this adds the end tag.
pub(crate) fn multistatus_close(mut out: String) -> Response {
    out.push_str("</D:multistatus>");
    multistatus_response(out.into_bytes())
}

fn multistatus_response(bytes: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::MULTI_STATUS;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(XML_CONTENT_TYPE));
    response
}

impl Multistatus {
    /// The bytes of the body.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = open_multistatus();
        for response in &self.responses {
            write_response(&mut out, response);
        }
        if let Some(token) = &self.sync_token {
            text_element(&mut out, "sync-token", token);
        }
        out.push_str("</D:multistatus>");
        out.into_bytes()
    }

    /// The 207 response with the body.
    #[must_use]
    pub fn to_response(&self) -> Response {
        multistatus_response(self.to_bytes())
    }
}
