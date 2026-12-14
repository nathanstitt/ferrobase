//! `fetch` of server code (plan 3b, Task 7; ruling 18): the side request `{ op: 'fetch', h, method, url, headers, body,
//! redirect }`.
//!
//! The JS half sends only primitive values (`headers` is one text of `name: value` lines, no array), so that nothing
//! the app code can reach shapes the request. Rust follows each redirect itself, so that every hop passes the same
//! checks as the first request: the scheme, the address of an IP literal (here) and each address of a host name (in the
//! resolver of the client, `egress.rs`).
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ::bytes::Bytes;
use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION, USER_AGENT};
use reqwest::{Method, StatusCode};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use url::{Host, Url};

use crate::egress::{EGRESS_REFUSED, Egress, EgressRefused};
use crate::side::{Incoming, OutgoingBody, Permits, StreamError, StreamTable};

/// The most redirects that one fetch follows.
const MAX_REDIRECTS: usize = 20;

/// The chunks that the task of an answer body holds that the JS did not read yet.
const ANSWER_CHUNKS: usize = 4;

/// A refused or failed fetch: the code and the message of the `cause` of the `TypeError` of the JS half.
#[derive(Debug)]
pub(crate) struct Failure {
    code: &'static str,
    message: String,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Failure {
        Failure { code, message: message.into() }
    }

    /// The answer text of the side request.
    pub(crate) fn answer(&self) -> String {
        serde_json::json!({ "error": { "code": self.code, "message": self.message } }).to_string()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Redirect {
    Follow,
    Manual,
    Error,
}

/// The body of the request: nothing, bytes (sent again by a redirect that keeps the body), a stream of the JS (sent one
/// time), or a stream that a hop already sent.
enum Body {
    None,
    Bytes(Bytes),
    Stream(OutgoingBody),
    Spent,
}

/// A fetch request that passed the checks that need no network: it is ready to run.
pub(crate) struct Prepared {
    method: Method,
    url: Url,
    headers: HeaderMap,
    body: Body,
    redirect: Redirect,
}

/// The headers of the JS that a server drops (the forbidden request headers of the Fetch standard that a server needs
/// to drop): the client sets them itself.
fn is_forbidden(name: &str) -> bool {
    matches!(name, "host" | "connection" | "content-length" | "transfer-encoding" | "upgrade") || name.starts_with("proxy-")
}

/// The header lines `name: value` (a value of characters up to U+00FF, one byte each) as a map; the forbidden headers
/// are left out, and a `User-Agent` of `ferrobase` is added when there is none.
fn parse_headers(text: &str) -> Result<HeaderMap, Failure> {
    let mut headers = HeaderMap::new();
    for line in text.split('\n').filter(|line| !line.is_empty()) {
        let invalid = || Failure::new("invalid_header", "a header of the request is not valid");
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let name = name.to_ascii_lowercase();
        if is_forbidden(&name) {
            continue;
        }
        let bytes: Vec<u8> = value.trim_matches([' ', '\t']).chars().map(u8::try_from).collect::<Result<_, _>>().map_err(|_| invalid())?;
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?;
        headers.append(name, HeaderValue::from_bytes(&bytes).map_err(|_| invalid())?);
    }
    if !headers.contains_key(USER_AGENT) {
        headers.insert(USER_AGENT, HeaderValue::from_static("ferrobase"));
    }
    Ok(headers)
}

/// The scheme of `url` must be `http` or `https`.
fn check_scheme(url: &Url) -> Result<(), Failure> {
    match url.scheme() {
        "http" | "https" => Ok(()),
        scheme => Err(Failure::new("scheme_refused", format!("fetch reaches http and https URLs only, not {scheme}:"))),
    }
}

/// An IP literal in the URL does not reach the resolver of the client, so it is checked here.
fn check_literal(egress: &Egress, url: &Url) -> Result<(), Failure> {
    let address = match url.host() {
        Some(Host::Ipv4(address)) => IpAddr::V4(address),
        Some(Host::Ipv6(address)) => IpAddr::V6(address),
        _ => return Ok(()),
    };
    if egress.allowed(address) {
        return Ok(());
    }
    Err(Failure::new(EGRESS_REFUSED, "fetch refused: the address in the URL is in a range that server code may not reach"))
}

impl Prepared {
    /// Reads the request `json` and its `bytes`, and takes the body stream of the call that it names.
    pub(crate) fn new(json: &serde_json::Value, bytes: Option<Bytes>, streams: &StreamTable) -> Result<Prepared, Failure> {
        let text = |field: &str| json.get(field).and_then(serde_json::Value::as_str);
        let invalid = |what: &str| Failure::new("invalid_request", format!("the fetch request has no valid {what}"));
        // The body stream is taken first: a request that a later check refuses drops it, and does not leave it in the table.
        let body = match json.get("body") {
            Some(serde_json::Value::String(kind)) if kind == "none" => Body::None,
            Some(serde_json::Value::String(kind)) if kind == "bytes" => Body::Bytes(bytes.unwrap_or_default()),
            Some(serde_json::Value::Number(id)) => {
                let stream = id.as_u64().and_then(|id| streams.take_body(id));
                Body::Stream(stream.ok_or_else(|| invalid("body stream"))?)
            }
            _ => return Err(invalid("body")),
        };
        let method = Method::from_bytes(text("method").ok_or_else(|| invalid("method"))?.as_bytes()).map_err(|_| invalid("method"))?;
        let url = Url::parse(text("url").ok_or_else(|| invalid("url"))?).map_err(|_| invalid("url"))?;
        check_scheme(&url)?;
        // The Fetch standard refuses a URL with credentials; reqwest would turn them into an Authorization header.
        if !url.username().is_empty() || url.password().is_some() {
            return Err(Failure::new("credentials_refused", "fetch does not take a URL with a user name or a password: use a header"));
        }
        let headers = parse_headers(text("headers").unwrap_or(""))?;
        let redirect = match text("redirect") {
            Some("follow") => Redirect::Follow,
            Some("manual") => Redirect::Manual,
            Some("error") => Redirect::Error,
            _ => return Err(invalid("redirect")),
        };
        Ok(Prepared { method, url, headers, body, redirect })
    }
}

/// A response that the redirects ended at.
struct Done {
    response: reqwest::Response,
    url: Url,
    redirected: bool,
}

fn cause_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> {
    std::iter::successors(Some(error), |error| error.source())
}

/// The failure of a request that did not get an answer. The message never has an address or the path of the URL.
fn failed(error: &reqwest::Error, url: &Url, cut: &AtomicBool) -> Failure {
    let host = url.host_str().unwrap_or("");
    if cause_chain(error).any(|cause| cause.downcast_ref::<EgressRefused>().is_some()) {
        return Failure::new(EGRESS_REFUSED, format!("fetch refused: the host {host} has no address that server code may reach"));
    }
    if cut.load(Ordering::Acquire) {
        return Failure::new("upload_cut", "the request body was cut: its writer did not end it");
    }
    if error.is_connect() {
        return Failure::new("network", format!("could not connect to {host}"));
    }
    Failure::new("network", format!("the request to {host} failed"))
}

/// Sends one request of the chain. A stream body is taken: it goes out one time.
async fn send(egress: &Egress, method: &Method, url: &Url, headers: &HeaderMap, body: &mut Body) -> Result<reqwest::Response, Failure> {
    let cut = Arc::new(AtomicBool::new(false));
    let mut request = egress.client().request(method.clone(), url.clone()).headers(headers.clone());
    request = match std::mem::replace(body, Body::Spent) {
        Body::None => {
            *body = Body::None;
            request
        }
        Body::Bytes(bytes) => {
            *body = Body::Bytes(bytes.clone());
            request.body(bytes)
        }
        Body::Stream(stream) => {
            // A body that was cut gives one error, so the client aborts the request: it never ends the body as complete.
            let flag = cut.clone();
            let chunks = futures_util::stream::unfold((stream, flag), |(mut stream, flag)| async move {
                let item = stream.next().await?;
                if item.is_err() {
                    flag.store(true, Ordering::Release);
                }
                Some((item, (stream, flag)))
            });
            request.body(reqwest::Body::wrap_stream(chunks))
        }
        Body::Spent => return Err(Failure::new("body_not_replayable", "a request body that is a stream cannot be sent again")),
    };
    request.send().await.map_err(|error| failed(&error, url, &cut))
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

/// The headers that describe a body: a redirect that drops the body drops them too.
const BODY_HEADERS: [&str; 4] = ["content-encoding", "content-language", "content-location", "content-type"];

/// Runs the request through its redirects (`prepared.redirect` decides what a 3xx answer does).
async fn exchange(egress: &Egress, prepared: Prepared) -> Result<Done, Failure> {
    let Prepared { mut method, mut url, mut headers, mut body, redirect } = prepared;
    let (mut hops, mut redirected) = (0_usize, false);
    loop {
        check_literal(egress, &url)?;
        let response = send(egress, &method, &url, &headers, &mut body).await?;
        let status = response.status();
        let location = response.headers().get(LOCATION).and_then(|value| std::str::from_utf8(value.as_bytes()).ok()).map(str::to_string);
        let Some(location) = location.filter(|_| is_redirect(status) && redirect != Redirect::Manual) else {
            return Ok(Done { response, url, redirected });
        };
        if redirect == Redirect::Error {
            return Err(Failure::new("redirect_refused", "the server answered with a redirect, and the redirect mode is error"));
        }
        if hops >= MAX_REDIRECTS {
            return Err(Failure::new("too_many_redirects", format!("fetch follows at most {MAX_REDIRECTS} redirects")));
        }
        hops += 1;
        let next = url.join(&location).map_err(|_| Failure::new("invalid_redirect", "the Location of a redirect is not a URL"))?;
        check_scheme(&next)?;
        let to_get = match status.as_u16() {
            303 => method != Method::GET && method != Method::HEAD,
            301 | 302 => method == Method::POST,
            _ => false,
        };
        if to_get {
            method = Method::GET;
            body = Body::None;
            for name in BODY_HEADERS {
                headers.remove(name);
            }
        }
        if next.origin() != url.origin() {
            headers.remove(AUTHORIZATION);
            headers.remove(COOKIE);
            headers.remove("proxy-authorization");
        }
        url = next;
        redirected = true;
    }
}

/// The pairs `[name, value]` of the headers of a response; a value is read one byte for each character.
fn header_pairs(headers: &HeaderMap) -> Vec<[String; 2]> {
    headers
        .iter()
        .map(|(name, value)| [name.as_str().to_string(), value.as_bytes().iter().map(|byte| char::from(*byte)).collect()])
        .collect()
}

/// The body of an answer as a stream of the call. A task fills it and keeps the connection and the permits until the
/// body ends (they are freed before the stream shows its end or its error) or the stream is dropped (a cancel, the end of
/// the call).
fn answer_body(response: reqwest::Response, permits: Arc<Permits>) -> Incoming {
    let (sender, chunks) = tokio::sync::mpsc::channel(ANSWER_CHUNKS);
    let held = permits.clone();
    let task = tokio::spawn(async move {
        let mut response = response;
        let failure = loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if sender.send(Ok(chunk)).await.is_err() {
                        break None;
                    }
                }
                Ok(None) => break None,
                Err(_) => break Some(StreamError::Cut),
            }
        };
        held.release();
        if let Some(failure) = failure {
            let _ = sender.send(Err(failure)).await;
        }
    });
    Incoming::new(chunks, u64::MAX).pumped_by(task.abort_handle(), permits)
}

/// The permit of one fetch of a call. A call has `per_call` of them; the one past the cap is refused at once with
/// `limit_exceeded`, because only the call itself can free a permit (by reading a body to its end or cancelling it).
pub(crate) fn call_permit(taken: crate::side::Taken, calls: &Arc<Semaphore>) -> Result<OwnedSemaphorePermit, Failure> {
    taken.permit(calls).ok_or_else(|| {
        Failure::new("limit_exceeded", "a call has too many fetches open: read each body to its end or cancel it before the next fetch")
    })
}

/// Serves one fetch, which holds `call` (a permit of its call): the answer text of the side request. It waits for a
/// permit of the process. Its future is dropped at the end of the call and by a `cancel`, and then the request ends.
pub(crate) async fn run(egress: &Egress, prepared: Prepared, call: OwnedSemaphorePermit, streams: &StreamTable) -> String {
    let started = Instant::now();
    let (method, scheme, host) =
        (prepared.method.to_string(), prepared.url.scheme().to_string(), prepared.url.host_str().unwrap_or("").to_string());
    let outcome = answer(egress, prepared, call, streams).await;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let status = match &outcome {
        Ok((status, _)) => *status,
        Err(_) => 0,
    };
    // Never the path, the query, a header or the body.
    tracing::debug!(event = "fetch", method = %method, scheme = %scheme, host = %host, status, elapsed_ms, "fetch");
    match outcome {
        Ok((_, text)) => text,
        Err(failure) => failure.answer(),
    }
}

async fn answer(egress: &Egress, prepared: Prepared, call: OwnedSemaphorePermit, streams: &StreamTable) -> Result<(u16, String), Failure> {
    let closed = |_| Failure::new("unavailable_here", "fetch does not work here: the limits of fetch were closed");
    // The wait for a process permit ends with the future: at the end of the call, which is its deadline at the latest.
    let connection = egress.connections().clone().acquire_owned().await.map_err(closed)?;
    let Done { response, url, redirected } = exchange(egress, prepared).await?;
    let status = response.status();
    let (answer_has_no_body, headers) =
        (status.as_u16() == 204 || status.as_u16() == 205 || status.as_u16() == 304, header_pairs(response.headers()));
    let text = status.canonical_reason().unwrap_or("").to_string();
    // Both permits go with the body, or are freed here when the answer has none.
    let body =
        if answer_has_no_body { None } else { Some(streams.add_incoming(answer_body(response, Permits::new(vec![call, connection])))) };
    let answer = serde_json::json!({
        "status": status.as_u16(),
        "statusText": text,
        "headers": headers,
        "url": url.as_str(),
        "redirected": redirected,
        "body": body,
    });
    Ok((status.as_u16(), answer.to_string()))
}
