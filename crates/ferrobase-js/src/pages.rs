//! The frame policy of a page: a strict parser of a web origin, the parser of the answer of a
//! `pages.frameAncestors` function, and the call of that function on the pool (`Pool::find_frame`,
//! `Pool::frame_ancestors`).
//!
//! An origin enters a header value, so the parser accepts only `scheme://host[:port]` with a small set of bytes.
//! Each bad entry makes the full answer an error, and the caller then uses `'none'` (fail closed).

use std::sync::Arc;
use std::time::Instant;

use ferrobase_data::Origin;
use serde_json::json;

use crate::TraceContext;
use crate::pool::Pool;
use crate::route_call::{Reported, RouteChannels, RouteLimits, report};
use crate::routes::{RouteLookup, RouteMatch};
use crate::shared::{TopCall, TopTarget};
use crate::trace::{Outcome, record_end, route_span};

impl Pool {
    /// The page pattern of `pages.frameAncestors` that `path` (a page path, as the request has it) matches in the
    /// table of page patterns of the current generation (`RouteTable::find` with `GET`), or `None`. Each literal
    /// segment of the pattern must also be the raw segment of `path`, byte for byte (`literals_match_raw`); a parameter
    /// stays decoded. The match holds the generation until `frame_ancestors` takes a place, as `find_route` does.
    #[must_use]
    pub fn find_frame(&self, path: &str) -> Option<RouteMatch> {
        let hold = Arc::new(self.hold_current());
        match hold.registrations().frames.find("GET", path) {
            RouteLookup::Found(mut found) if found.entry.pattern.literals_match_raw(path) => {
                found.hold = Some(hold);
                Some(found)
            }
            _ => None,
        }
    }

    /// The frame policy of the page `path` (the raw request path, with no query) that `matched` (of `find_frame`) found.
    /// The function runs as `fn({ params, path }, { params, admin })` on a place of the class `Route` of the generation
    /// whose table gave the match, with no user and with full authority (`ctx.admin.db`). It waits at most `limits.wait`
    /// for a place. It runs at most `limits.call` of CPU time, and at most `limits.call_wall` of wall time (the backstop).
    /// The drop of this future cuts the run.
    ///
    /// It never fails: a throw, a timeout, no place (`server_busy`), a retired pool, a match with no generation, an
    /// answer of a bad shape, an answer of more than `MAX_FRAME_ANSWER_BYTES` and a bad origin each give
    /// `FrameAncestors::None` (no origin can frame the page), with one warn line `frame_ancestors_failed`.
    pub async fn frame_ancestors(
        self: &Arc<Self>,
        mut matched: RouteMatch,
        path: &str,
        request_id: String,
        limits: RouteLimits,
    ) -> FrameAncestors {
        let pattern = matched.entry.pattern.text().to_string();
        let Some(hold) = matched.hold.take() else {
            tracing::warn!(route = %pattern, "frame_ancestors_failed: the match holds no generation, so no origin can frame the page");
            return FrameAncestors::None;
        };
        let Some(package) = hold.registrations().package_of(matched.entry.index).cloned() else {
            tracing::warn!(route = %pattern, "frame_ancestors_failed: the match has no package, so no origin can frame the page");
            return FrameAncestors::None;
        };
        if self.is_retired() {
            tracing::warn!(route = %pattern, "frame_ancestors_failed: pool_retired: the generation has ended, so no origin can frame the page");
            return FrameAncestors::None;
        }
        // The call runs on the generation whose table gave the match, or not at all (as a route, ruling 31). It keeps the
        // memory of a call: only routes and `rpc.define` functions get the `routeMemoryMb` of their package.
        let Some(place) = self.route_place(limits.wait, matched.generation, false, None).await else {
            tracing::warn!(route = %pattern, "frame_ancestors_failed: server_busy: no place came in time, so no origin can frame the page");
            return FrameAncestors::None;
        };
        // The place keeps the thread of the generation from here on.
        drop(hold);
        let input = json!({ "params": matched.params, "path": path });
        let span = route_span(&package, "FRAME", &pattern, &request_id, None, &place);
        let call = TopCall {
            target: TopTarget::FrameAncestors { entry: matched.entry },
            input: input.to_string(),
            origin: Origin::new(request_id, None),
            // The rule of a route call (ruling 15 of g88): the CPU call limit, with the call wall backstop.
            limit: limits.call,
            wall_limit: limits.call_wall,
            job: None,
            // No caller (a page document has no session), and the view `admin` with full authority; no body, no head.
            route: Some(Arc::new(RouteChannels::for_listener(None))),
            // No seq: a call with no signed-in caller never names its commits (owner ruling Q1 of Task 5).
            seq: None,
            listener: None,
        };
        let trace = span.in_scope(TraceContext::capture);
        let started = Instant::now();
        let result = trace.instrument(place.run(call)).await;
        record_end(&span, started, Outcome::of_result(&result));
        let _entered = span.enter();
        match result {
            Ok(text) => match frame_answer(&text) {
                Ok(answer) => self.allowed_frame(answer),
                Err(reason) => {
                    tracing::warn!(reason = %reason, "frame_ancestors_failed: {reason}, so no origin can frame the page");
                    FrameAncestors::None
                }
            },
            Err(error) => {
                report(&error, Reported::FrameAncestors);
                FrameAncestors::None
            }
        }
    }

    /// `answer`, or `None` when one of its listed origins fails `frame_origin_check`, with one line that names the
    /// reason. `any` is the explicit choice of the package and stays.
    fn allowed_frame(&self, answer: FrameAncestors) -> FrameAncestors {
        let settings = self.settings();
        let refused = match &answer {
            FrameAncestors::Origins(origins) => origins
                .iter()
                .find_map(|origin| frame_origin_check(origin, settings.public_url.as_ref()).err().map(|refusal| (origin, refusal))),
            FrameAncestors::Any | FrameAncestors::None => None,
        };
        let Some((origin, refusal)) = refused else { return answer };
        let (reason, origin) = (refusal.reason(), crate::error::escape_control(origin, MAX_ECHO_CHARS));
        if settings.development {
            tracing::error!(
                reason,
                "frame_ancestors_failed: {reason}: the origin \"{origin}\" is refused, so no origin can frame the page"
            );
        } else {
            tracing::warn!(reason, "frame_ancestors_failed: {reason}: the origin \"{origin}\" is refused, so no origin can frame the page");
        }
        FrameAncestors::None
    }
}

/// The most bytes of one origin.
pub const MAX_ORIGIN_BYTES: usize = 300;

/// The most entries of a list answer.
pub const MAX_FRAME_ORIGINS: usize = 32;

/// The most bytes of the JSON text of an answer.
pub const MAX_FRAME_ANSWER_BYTES: usize = 16_384;

/// The most bytes of an entry that an error text shows.
const MAX_ECHO_CHARS: usize = 120;

/// The `frame-ancestors` sources of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameAncestors {
    /// Each origin can frame the page (`*`).
    Any,
    /// No origin can frame the page (`'none'`).
    None,
    /// Only these origins can frame the page: checked by `web_origin`, in lowercase, each one time.
    Origins(Vec<String>),
}

impl FrameAncestors {
    /// The source list of the `frame-ancestors` directive.
    pub fn source_list(&self) -> String {
        match self {
            FrameAncestors::Any => "*".to_string(),
            FrameAncestors::None => "'none'".to_string(),
            FrameAncestors::Origins(origins) => origins.join(" "),
        }
    }

    /// True when the policy lets an origin frame the page.
    pub fn allows_frame(&self) -> bool {
        !matches!(self, FrameAncestors::None)
    }
}

/// The origin `scheme://host[:port]` of `text` in lowercase, or `None` when the text is not a strict web origin of
/// one of `schemes` (lowercase names).
///
/// One trailing `/` is dropped. The host is dot-separated labels of 1-63 bytes of `[a-z0-9-]` that do not start or
/// end with `-` (an IPv6 literal is refused: a CSP host-source cannot hold one). The port is 1-65535 with no
/// leading `0`. Each other byte (`*`, `@`, `/`, `?`, `#`, `\`, space, a control byte) refuses the text.
pub fn web_origin(text: &str, schemes: &[&str]) -> Option<String> {
    if text.len() > MAX_ORIGIN_BYTES || !text.is_ascii() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let (scheme, rest) = lower.split_once("://")?;
    if !schemes.contains(&scheme) {
        return None;
    }
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if !is_host(host) {
        return None;
    }
    if let Some(port) = port
        && !is_port(port)
    {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

fn is_host(host: &str) -> bool {
    !host.is_empty() && host.len() <= 253 && host.split('.').all(is_label)
}

fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_port(port: &str) -> bool {
    !port.is_empty()
        && port.len() <= 5
        && !port.starts_with('0')
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u32>().is_ok_and(|value| (1..=65_535).contains(&value))
}

/// The policy of the JSON answer of a frame function: `"any"`, `"none"`, or an array of 0-32 web origins (`http`
/// or `https`).
///
/// # Errors
///
/// The reason for the log, when the answer has more than `MAX_FRAME_ANSWER_BYTES` bytes, is not JSON, is not one
/// of the three forms, has more than `MAX_FRAME_ORIGINS` entries, or has one entry that is not a web origin.
pub fn frame_answer(json: &str) -> Result<FrameAncestors, String> {
    if json.len() > MAX_FRAME_ANSWER_BYTES {
        return Err(format!("the answer has more than {MAX_FRAME_ANSWER_BYTES} bytes"));
    }
    let value = ferrobase_json::from_str::<serde_json::Value>(json).map_err(|_| "the answer is not JSON".to_string())?;
    let entries = match value {
        serde_json::Value::String(text) if text == "any" => return Ok(FrameAncestors::Any),
        serde_json::Value::String(text) if text == "none" => return Ok(FrameAncestors::None),
        serde_json::Value::Array(entries) => entries,
        _ => return Err("the answer must be 'any', 'none' or an array of origins".to_string()),
    };
    if entries.len() > MAX_FRAME_ORIGINS {
        return Err(format!("the answer has more than {MAX_FRAME_ORIGINS} origins"));
    }
    let mut origins: Vec<String> = Vec::with_capacity(entries.len());
    for entry in entries {
        let serde_json::Value::String(text) = entry else {
            return Err("each origin of the answer must be a text".to_string());
        };
        let Some(origin) = web_origin(&text, &["http", "https"]) else {
            return Err(format!("the origin \"{}\" is not a web origin", crate::error::escape_control(&text, MAX_ECHO_CHARS)));
        };
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    if origins.is_empty() {
        return Ok(FrameAncestors::None);
    }
    Ok(FrameAncestors::Origins(origins))
}

/// Why an origin cannot be in the list of a frame answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameOriginRefusal {
    /// The text is not a strict web origin of `http` or `https`.
    NotAnOrigin,
    /// The pool has no public URL, so no origin can be compared with it.
    NoPublicUrl,
    /// The origin is of the site of the public URL.
    SameSite,
    /// An `http` origin, and the public URL is `https`.
    Insecure,
}

impl FrameOriginRefusal {
    /// The stable name of the reason, for the log.
    pub fn reason(self) -> &'static str {
        match self {
            FrameOriginRefusal::NotAnOrigin => "frame_origin_invalid",
            FrameOriginRefusal::NoPublicUrl => "frame_origin_no_public_url",
            FrameOriginRefusal::SameSite => "frame_origin_same_site",
            FrameOriginRefusal::Insecure => "frame_origin_insecure",
        }
    }
}

/// True when `origin` has the scheme and the site of `public` (the rule of the browsers for `SameSite` cookies). The
/// site of a host is its registrable domain by the Public Suffix List; a host with none (an IP address, `localhost`, a
/// bare suffix) is its own site. The port does not count. A text that is not a URL has no site.
pub fn same_site(origin: &str, public: &url::Url) -> bool {
    // The parse gives the host that a browser compares: an IPv4 address in another form is that address.
    url::Url::parse(origin).is_ok_and(|origin| origin.scheme() == public.scheme() && site(&origin) == site(public))
}

fn site(url: &url::Url) -> Option<&str> {
    match url.host()? {
        url::Host::Domain(host) => {
            let host = host.strip_suffix('.').unwrap_or(host);
            Some(psl::domain_str(host).unwrap_or(host))
        }
        // The list would read the last part of an address as a suffix.
        url::Host::Ipv4(_) | url::Host::Ipv6(_) => url.host_str(),
    }
}

/// The rule of one listed origin. Unlike `same_site`, it compares the sites with no scheme: not each browser takes the
/// scheme into its `SameSite` rule, so `https` on the host of an `http` server can get the session cookie.
///
/// # Errors
///
/// Why the origin cannot frame a page of the server at `public`.
pub fn frame_origin_check(origin: &str, public: Option<&url::Url>) -> Result<(), FrameOriginRefusal> {
    // A text that `url` refuses (a bad IPv4 or punycode host) passes `web_origin`, and its site is not known.
    let origin =
        web_origin(origin, &["http", "https"]).filter(|origin| url::Url::parse(origin).is_ok()).ok_or(FrameOriginRefusal::NotAnOrigin)?;
    let public = public.ok_or(FrameOriginRefusal::NoPublicUrl)?;
    if public.scheme() == "https" && origin.starts_with("http://") {
        return Err(FrameOriginRefusal::Insecure);
    }
    if url::Url::parse(&origin).is_ok_and(|origin| site(&origin) == site(public)) {
        return Err(FrameOriginRefusal::SameSite);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_web_origin_is_scheme_host_and_port_in_lowercase() {
        let http = ["http", "https"];
        assert_eq!(web_origin("https://a.example", &http).as_deref(), Some("https://a.example"));
        assert_eq!(web_origin("HTTPS://A.Example:8443/", &http).as_deref(), Some("https://a.example:8443"));
        assert_eq!(web_origin("http://localhost:4200", &http).as_deref(), Some("http://localhost:4200"));
        assert_eq!(web_origin("http://192.0.2.7", &http).as_deref(), Some("http://192.0.2.7"));
        assert_eq!(web_origin("wss://push.a.example", &["https", "wss", "http", "ws"]).as_deref(), Some("wss://push.a.example"));
    }

    #[test]
    fn each_bad_origin_is_refused() {
        let http = ["http", "https"];
        for bad in [
            "https://*.a.example",
            "https://a.example/path",
            "https://a.example?x=1",
            "https://a.example#f",
            "javascript:x",
            "https://user@a.example",
            "https://a.example\r\nX-Evil: 1",
            "https://a.example ",
            "https://[::1]",
            "ftp://a.example",
            "wss://a.example",
            "https://",
            "https://-a.example",
            "https://a..example",
            "https://a.example:0",
            "https://a.example:65536",
            "https://a.example:080",
            "https://a.example:",
            "https://a.example//",
            "*",
            "'self'",
            "https://a.example.",
            "https://exämple.com",
            "https://a.example;x",
            "https://a.example,https://b.example",
            "https://a.example:1:2",
            "https://:443",
        ] {
            assert_eq!(web_origin(bad, &http), None, "{bad:?}");
        }
        let long = format!("https://{}.example", "a".repeat(MAX_ORIGIN_BYTES));
        assert_eq!(web_origin(&long, &http), None);
    }

    #[test]
    fn an_answer_is_any_none_or_a_list() {
        assert_eq!(frame_answer("\"any\""), Ok(FrameAncestors::Any));
        assert_eq!(frame_answer("\"none\""), Ok(FrameAncestors::None));
        assert_eq!(frame_answer("[]"), Ok(FrameAncestors::None));
        assert_eq!(frame_answer("[\"https://a.example\"]"), Ok(FrameAncestors::Origins(vec!["https://a.example".into()])));
        assert_eq!(FrameAncestors::Any.source_list(), "*");
        assert_eq!(FrameAncestors::None.source_list(), "'none'");
    }

    #[test]
    fn an_answer_is_written_lowercase_with_no_duplicates() {
        let answer = frame_answer(r#"["HTTPS://A.Example", "https://a.example/", "http://b.example:8080"]"#).unwrap();
        assert_eq!(answer.source_list(), "https://a.example http://b.example:8080");
    }

    fn check(origin: &str, public: &str) -> Result<(), FrameOriginRefusal> {
        frame_origin_check(origin, Some(&url::Url::parse(public).unwrap()))
    }

    #[test]
    fn a_same_site_origin_is_refused_and_another_site_passes() {
        let public = "https://app.example.co.uk/";
        assert_eq!(check("https://forms.example.co.uk", public), Err(FrameOriginRefusal::SameSite));
        assert_eq!(check("https://example.co.uk:8443", public), Err(FrameOriginRefusal::SameSite), "the port does not count");
        assert_eq!(check("https://other.co.uk", public), Ok(()));
        // A private suffix of the list: each name below it is its own site.
        assert_eq!(check("https://b.github.io", "https://a.github.io/"), Ok(()));
        // An IP address has no registrable domain: the whole host.
        assert_eq!(check("https://192.0.2.7:9000", "https://192.0.2.7/"), Err(FrameOriginRefusal::SameSite));
        assert_eq!(check("https://192.0.2.8", "https://192.0.2.7/"), Ok(()));
        // Two addresses that share their last labels are two sites.
        assert_eq!(check("https://198.51.2.7", "https://192.0.2.7/"), Ok(()));
        // A trailing dot of the public host does not make another site.
        assert_eq!(check("https://forms.example.com", "https://app.example.com./"), Err(FrameOriginRefusal::SameSite));
        assert_eq!(check("https://localhost:5000", "https://localhost./"), Err(FrameOriginRefusal::SameSite), "also with no domain");
        // A public host that is a bare suffix is its own site, so a name below it is another site.
        assert_eq!(check("https://a.github.io", "https://github.io/"), Ok(()));
        // A name with letters outside ASCII compares in its punycode form.
        assert_eq!(check("https://forms.xn--bcher-kva.example", "https://bücher.example/"), Err(FrameOriginRefusal::SameSite));
        assert_eq!(check("HTTPS://Forms.Example.CO.UK", public), Err(FrameOriginRefusal::SameSite));
    }

    /// A browser that compares sites with no scheme sends the `SameSite=Strict` cookie of an `http` server to a frame of
    /// the same host on `https`.
    #[test]
    fn a_listed_origin_of_the_same_host_is_refused_in_the_other_scheme() {
        assert_eq!(check("https://app.example", "http://app.example/"), Err(FrameOriginRefusal::SameSite));
        assert_eq!(check("https://forms.example.co.uk", "http://app.example.co.uk/"), Err(FrameOriginRefusal::SameSite));
        assert_eq!(check("https://partner.test", "http://app.example/"), Ok(()));
        // `isSameSite` keeps the scheme.
        let public = url::Url::parse("http://app.example/").unwrap();
        assert!(!same_site("https://app.example", &public));
        assert!(same_site("http://app.example", &public));
    }

    #[test]
    fn an_http_origin_is_refused_when_the_public_url_is_https() {
        assert_eq!(check("http://partner.test", "https://app.example/"), Err(FrameOriginRefusal::Insecure));
        assert_eq!(check("http://partner.test", "http://localhost:4000/"), Ok(()));
        // The list takes no scheme into the site.
        assert_eq!(check("https://localhost:5000", "http://localhost:4000/"), Err(FrameOriginRefusal::SameSite));
        assert_eq!(check("http://localhost:5000", "http://localhost:4000/"), Err(FrameOriginRefusal::SameSite));
    }

    #[test]
    fn no_public_url_refuses_each_origin() {
        assert_eq!(frame_origin_check("https://a.example", None), Err(FrameOriginRefusal::NoPublicUrl));
        assert_eq!(frame_origin_check("a.example", None), Err(FrameOriginRefusal::NotAnOrigin));
    }

    #[test]
    fn a_bad_answer_is_an_error() {
        let many = serde_json::to_string(&(0..33).map(|i| format!("https://h{i}.example")).collect::<Vec<_>>()).unwrap();
        for bad in [
            "null",
            "\"*\"",
            "\"ANY\"",
            "{\"origins\":[]}",
            "[1]",
            "[\"https://a.example\", null]",
            "[\"https://*.a.example\"]",
            many.as_str(),
            "not json",
        ] {
            assert!(frame_answer(bad).is_err(), "{bad}");
        }
        let over = format!("[\"https://a.example\"{}]", " ".repeat(MAX_FRAME_ANSWER_BYTES));
        assert!(frame_answer(&over).is_err());
    }
}
