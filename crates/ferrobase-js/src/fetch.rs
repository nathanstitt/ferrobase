//! `fetch` of server code (plan 3b, Task 7; ruling 18): the side request `{ op: 'fetch', h, method, url, headers, body,
//! redirect }`.
//!
//! The JS half sends only primitive values (`headers` is one text of `name: value` lines, no array), so that nothing
//! the app code can reach shapes the request. Rust follows each redirect itself, so that every hop passes the same
//! checks as the first request: the grant `fetch` of the package for the host (before the call permit and at each hop),
//! the scheme, that the URL has no credentials, the address of an IP literal (here) and each address of a host name (in
//! the resolver of the client, `egress.rs`).
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ::bytes::Bytes;
use ferrobase_data::grants::UrlHost;
use ferrobase_data::{Grants, PackageName};
use futures_util::{FutureExt, Stream, StreamExt};
use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION, USER_AGENT};
use reqwest::{Method, StatusCode};
use tokio::sync::OwnedSemaphorePermit;
use url::{Host, Url};

use crate::egress::{EGRESS_REFUSED, Egress, EgressRefused};
use crate::side::{Incoming, OutgoingBody, Permits, StreamError, StreamTable};

/// The code of a fetch that the grant of its package does not allow.
const CAPABILITY_MISSING: &str = "capability_missing";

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

/// The Fetch standard refuses a URL with credentials (reqwest would turn them into an Authorization header). A redirect
/// target is checked too, so that credentials in a `Location` are never sent to the next hop.
fn check_credentials(url: &Url) -> Result<(), Failure> {
    if url.username().is_empty() && url.password().is_none() {
        return Ok(());
    }
    Err(Failure::new("credentials_refused", "fetch does not take a URL with a user name or a password: use a header"))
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

/// The grant `fetch` of the package of the call (plan 4f, ruling 6).
pub(crate) struct FetchGrant {
    /// The package of the call; `None` only in a unit test.
    pub(crate) package: Option<PackageName>,
    pub(crate) grants: Grants,
}

/// Refuses the host of `url` when the grant has no pattern for it. The message never has the path, the query or a header.
fn check_grant(grant: &FetchGrant, url: &Url) -> Result<(), Failure> {
    // A URL with no host has no grant to match.
    if UrlHost::of_url(url).is_some_and(|host| grant.grants.allows_host(&host)) {
        return Ok(());
    }
    let host = url.host_str().unwrap_or("");
    let package = grant.package.as_ref().map_or("(no package)", PackageName::as_str);
    Err(Failure::new(
        CAPABILITY_MISSING,
        format!("fetch refused: the package {package} has no grant to reach the host {host}: see `ferrobase package grants {package}`"),
    ))
}

impl Prepared {
    /// Refuses the first hop when the grant does not match its host.
    pub(crate) fn check_grant(&self, grant: &FetchGrant) -> Result<(), Failure> {
        check_grant(grant, &self.url)
    }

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
        check_credentials(&url)?;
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
async fn exchange(egress: &Egress, grant: &FetchGrant, prepared: Prepared) -> Result<Done, Failure> {
    let Prepared { mut method, mut url, mut headers, mut body, redirect } = prepared;
    let (mut hops, mut redirected) = (0_usize, false);
    loop {
        check_grant(grant, &url)?;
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
        check_credentials(&next)?;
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
///
/// The stream comes back when the task has read the whole body and freed the permits, when the buffer is full and the
/// task waits for the JS, or when the next chunk is not there yet (a streamed body: the peer sends the rest later, or
/// never). So a body that came whole with the answer and that the buffer holds has freed its permits before the answer
/// of the fetch goes to the JS, and the next fetch of the call finds them free, in any order of the threads, even when
/// the JS does not read the body.
async fn answer_body<B, E>(mut body: B, permits: Arc<Permits>) -> Incoming
where
    B: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
    E: Send + 'static,
{
    let (sender, chunks) = tokio::sync::mpsc::channel(ANSWER_CHUNKS);
    let held = permits.clone();
    // The drop of `ready` without a send (the end of the body, after the release) also ends the wait below.
    let (ready, waited) = tokio::sync::oneshot::channel::<()>();
    let task = ferrobase_log::spawn(async move {
        let mut ready = Some(ready);
        let mut answer_now = move || {
            if let Some(ready) = ready.take() {
                let _ = ready.send(());
            }
        };
        let failure = loop {
            // `next` is cancel-safe: a poll that finds no chunk loses nothing.
            let step = match body.next().now_or_never() {
                Some(step) => step,
                None => {
                    // The rest of the body is not there yet: the JS gets its answer now.
                    answer_now();
                    body.next().await
                }
            };
            match step {
                Some(Ok(chunk)) => {
                    let chunk = match sender.try_send(Ok(chunk)) {
                        Ok(()) => continue,
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break None,
                        Err(tokio::sync::mpsc::error::TrySendError::Full(chunk)) => chunk,
                    };
                    // The buffer is full: the rest waits for the JS, which gets its answer now.
                    answer_now();
                    if sender.send(chunk).await.is_err() {
                        break None;
                    }
                }
                None => break None,
                Some(Err(_)) => break Some(StreamError::Cut),
            }
        };
        held.release();
        drop(answer_now);
        if let Some(failure) = failure {
            let _ = sender.send(Err(failure)).await;
        }
    });
    let incoming = Incoming::new(chunks, u64::MAX).pumped_by(task.abort_handle(), permits);
    // An error is a task that ended (or was aborted) without a send: the permits are free either way.
    let _ = waited.await;
    incoming
}

/// The permit of one fetch of a call. A call has `per_call` of them; the one past the cap is refused at once with
/// `limit_exceeded`, because only the call itself can free a permit (by reading a body to its end or cancelling it).
pub(crate) fn call_permit(taken: crate::side::Taken) -> Result<OwnedSemaphorePermit, Failure> {
    taken.ok_or_else(|| {
        Failure::new("limit_exceeded", "a call has too many fetches open: read each body to its end or cancel it before the next fetch")
    })
}

/// Serves one fetch, which holds `call` (a permit of its call): the answer text of the side request. It waits for a
/// permit of the process. Its future is dropped at the end of the call and by a `cancel`, and then the request ends.
pub(crate) async fn run(
    egress: &Egress,
    grant: Arc<FetchGrant>,
    prepared: Prepared,
    call: OwnedSemaphorePermit,
    streams: &StreamTable,
) -> String {
    let started = Instant::now();
    let (method, scheme, host) =
        (prepared.method.to_string(), prepared.url.scheme().to_string(), prepared.url.host_str().unwrap_or("").to_string());
    let outcome = answer(egress, &grant, prepared, call, streams).await;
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

async fn answer(
    egress: &Egress,
    grant: &FetchGrant,
    prepared: Prepared,
    call: OwnedSemaphorePermit,
    streams: &StreamTable,
) -> Result<(u16, String), Failure> {
    let closed = |_| Failure::new("unavailable_here", "fetch does not work here: the limits of fetch were closed");
    // The wait for a process permit ends with the future: at the end of the call, which is its deadline at the latest.
    let connection = egress.connections().clone().acquire_owned().await.map_err(closed)?;
    let Done { response, url, redirected } = exchange(egress, grant, prepared).await?;
    let status = response.status();
    let (answer_has_no_body, headers) =
        (status.as_u16() == 204 || status.as_u16() == 205 || status.as_u16() == 304, header_pairs(response.headers()));
    let text = status.canonical_reason().unwrap_or("").to_string();
    // Both permits go with the body, or are freed here when the answer has none.
    let body = if answer_has_no_body {
        None
    } else {
        Some(streams.add_incoming(answer_body(response.bytes_stream(), Permits::new(vec![call, connection])).await))
    };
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

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::Arc;

    use ::bytes::Bytes;
    use futures_util::StreamExt;
    use futures_util::stream::{self, BoxStream};
    use tokio::sync::Semaphore;

    use super::{ANSWER_CHUNKS, answer_body};
    use crate::side::Permits;

    /// A body of `chunks` chunks that are all there at once, then its end.
    fn whole(chunks: usize) -> BoxStream<'static, Result<Bytes, Infallible>> {
        stream::iter((0..chunks).map(|_| Ok(Bytes::from_static(b"0123456789")))).boxed()
    }

    /// The one permit of a test, taken, and its semaphore.
    fn taken() -> (Arc<Semaphore>, Arc<Permits>) {
        let semaphore = Arc::new(Semaphore::new(1));
        let Ok(permit) = semaphore.clone().try_acquire_owned() else { panic!("the one permit is free") };
        (semaphore, Permits::new(vec![permit]))
    }

    /// The permits of an answer body that the buffer holds whole are free when the answer of the fetch goes to the JS, so
    /// that the next fetch of the call finds them free in any order of the threads (an unread small body does not hold
    /// them). On a runtime of one thread, the task that `answer_body` spawns runs only when the code waits, and the test
    /// does not wait after `answer_body`.
    ///
    /// Mutation: the answer does not wait for the task (the task frees the permits later) → the permit is taken.
    #[tokio::test(flavor = "current_thread")]
    async fn a_body_that_the_buffer_holds_whole_frees_its_permits_before_the_answer() {
        let (semaphore, permits) = taken();
        let incoming = answer_body(whole(ANSWER_CHUNKS), permits).await;
        assert_eq!(semaphore.available_permits(), 1, "the permit of a body read whole is free at the answer");
        drop(incoming);
    }

    /// The twin: a body larger than the buffer keeps its permits at the answer (the task waits for the JS), and the
    /// answer does not wait for the JS.
    ///
    /// Mutation: the answer waits for the end of the body → the test hangs (nothing reads the stream).
    #[tokio::test(flavor = "current_thread")]
    async fn a_body_larger_than_the_buffer_keeps_its_permits_at_the_answer() {
        let (semaphore, permits) = taken();
        let incoming = answer_body(whole(ANSWER_CHUNKS + 2), permits).await;
        assert_eq!(semaphore.available_permits(), 0, "the permit of a body that is not read whole is taken at the answer");
        drop(incoming);
        assert_eq!(semaphore.available_permits(), 1, "the drop of the stream frees the permit");
    }

    /// A streamed body (its next chunk is not there yet) keeps its permits, and the answer does not wait for the rest of
    /// the body: the peer can send it much later, or never.
    ///
    /// Mutation: the answer waits until the buffer is full or the body ends → the test hangs.
    #[tokio::test(flavor = "current_thread")]
    async fn a_streamed_body_answers_before_its_rest_comes() {
        let (semaphore, permits) = taken();
        let incoming = answer_body(whole(1).chain(stream::pending()).boxed(), permits).await;
        assert_eq!(semaphore.available_permits(), 0, "the permit of a body that is not at its end is taken at the answer");
        drop(incoming);
        assert_eq!(semaphore.available_permits(), 1, "the drop of the stream frees the permit");
    }
}
