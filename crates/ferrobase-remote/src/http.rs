//! The HTTP client of `ferrobase remote` (spec 2h "Transport", "One credential, one origin", "Secrets"; rulings 8
//! and 24).
//!
//! - [`Origin::parse`] refuses, before any connection, a URL that is not an origin (`usage`) and plain `http` to a
//!   host that is not `localhost` or a loopback IP (`insecure_url`).
//! - Each request goes to the origin of the client and a path; the client follows no redirect
//!   (`redirect_refused`), so the credential goes to that origin only. An `https` origin uses the proxy of the
//!   environment (a `CONNECT` tunnel: the credential is inside TLS); a loopback `http` origin uses no proxy.
//! - A read and a keyed write are tried again after a connect failure, a cut answer, 429 and 503, at most
//!   [`MAX_TRIES`] times; a request of [`RequestKind::Once`] is never sent again; a TLS failure (`tls_failed`) is never
//!   tried again, and neither is an answer with the code `hook_timeout` ([`is_hook_timeout`]). A keyed write that was
//!   cut once and does not succeed later is `unknown_outcome`. The decisions are the pure functions [`should_retry`],
//!   [`is_hook_timeout`] and [`wait_of`]; the wait itself is [`ClientOptions::pause`].
//! - The credential is in a [`Credential`] (erased on drop). `Debug` of [`Client`] and the `--verbose` line never show
//!   it, and no error holds it.

use std::{
    fmt,
    future::Future,
    io::Write,
    net::IpAddr,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use reqwest::{
    Method, Url,
    header::{self, HeaderMap, HeaderValue},
    redirect,
};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{error::RemoteError, exit::Exit, output::terminal_safe, store::Credential};

/// The most tries of one request (the first try included).
pub const MAX_TRIES: u32 = 3;

/// The longest wait before a new try, also when `Retry-After` asks for more.
pub const MAX_WAIT: Duration = Duration::from_secs(30);

/// The wait before a new try when the answer gives no `Retry-After` in seconds, or when there was no answer.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(1);

/// The largest body of an answer that the client reads into memory (16 MiB). A file download streams.
pub const MAX_TEXT_BODY: usize = 16 * 1024 * 1024;

/// The `User-Agent` of each request.
pub const USER_AGENT: &str = concat!("ferrobase-remote/", env!("CARGO_PKG_VERSION"));

/// The header of the request id of an answer.
pub const REQUEST_ID: &str = "x-request-id";

/// The longest time to open a connection (a production bound; no test waits for it).
const CONNECT_BOUND: Duration = Duration::from_secs(10);

/// The longest time with no bytes from the server while an answer is read (a production bound; no test waits for it).
const READ_BOUND: Duration = Duration::from_secs(120);

/// The origin of a server: `https://host[:port]`, or `http://` for a loopback host only. A credential goes only to the
/// origin of its context.
#[derive(Clone, PartialEq, Eq)]
pub struct Origin {
    /// The URL with the path `/` and no query, fragment or user info.
    url: Url,
    /// The text of the origin with no `/` at the end, such as `https://example.com:8443`.
    text: String,
}

/// The `usage` error of a URL that is not an origin. The message never repeats the URL: it can hold a password.
fn not_an_origin(what: &str) -> RemoteError {
    RemoteError::usage(format!("the server URL {what}")).with_hint("give the origin of the server only, such as https://example.com")
}

impl Origin {
    /// Parses the URL of a server and applies the transport rule.
    ///
    /// # Errors
    ///
    /// `usage` (exit 2) for a URL that does not parse, a scheme other than `http` and `https`, user info, a path other
    /// than `/`, a query or a fragment; `insecure_url` (exit 2) for `http` to a host that is not `localhost` or a
    /// literal loopback IP. No connection is made.
    pub fn parse(text: &str) -> Result<Origin, RemoteError> {
        let url = Url::parse(text).map_err(|_| not_an_origin("does not parse"))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(not_an_origin("has a user name or a password"));
        }
        if !matches!(url.path(), "" | "/") {
            return Err(not_an_origin("has a path"));
        }
        if url.query().is_some() {
            return Err(not_an_origin("has a query"));
        }
        if url.fragment().is_some() {
            return Err(not_an_origin("has a fragment"));
        }
        let Some(host) = url.host_str().filter(|host| !host.is_empty()) else {
            return Err(not_an_origin("has no host"));
        };
        match url.scheme() {
            "https" => {}
            "http" if is_loopback(host) => {}
            "http" => {
                return Err(RemoteError::new(
                    "insecure_url",
                    "the client sends a credential over plain http only to localhost or a loopback address",
                    Exit::Usage,
                )
                .with_hint("use https"));
            }
            _ => return Err(not_an_origin("is not http or https")),
        }
        let text = url.origin().ascii_serialization();
        Ok(Origin { url, text })
    }

    /// The text of the origin, such as `https://example.com:8443`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The URL of `path` on this origin.
    ///
    /// # Errors
    ///
    /// `usage` when `path` does not start with `/`, starts with `//`, or gives a URL of another origin.
    pub fn url_of(&self, path: &str) -> Result<Url, RemoteError> {
        let refused = || RemoteError::usage("a request path starts with one `/`, such as /api/my-route");
        if !path.starts_with('/') || path.starts_with("//") {
            return Err(refused());
        }
        let url = Url::parse(&format!("{}{path}", self.text)).map_err(|_| refused())?;
        if url.origin() != self.url.origin() {
            return Err(refused());
        }
        Ok(url)
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl fmt::Debug for Origin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Origin({})", self.text)
    }
}

/// `true` for the host `localhost` and a literal loopback IP (`host` as [`Url::host_str`] gives it: an IPv6 address in
/// brackets). An IPv4 address in an IPv6 form is not loopback here.
fn is_loopback(host: &str) -> bool {
    let bare = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(host);
    host.eq_ignore_ascii_case("localhost") || bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// What a second send of a request can do, which sets the retry rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    /// A read: sent again after a connect failure, a cut answer, 429 and 503. A cut on the last try is `network`.
    Read,
    /// A write with an `Idempotency-Key`: the server gives the stored answer for a repeat, so it is sent again as a
    /// read. When a try was cut after the send and no later try succeeds, the result is `unknown_outcome`, unless the
    /// last try got a decided write refusal (a JSON 400, 403, 404, 409 or 422 other than `key_reused`).
    Keyed,
    /// A call or a route other than `GET`/`HEAD`: never sent again. A cut is `unknown_outcome`.
    Once,
}

/// The result of one try of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// An answer with this HTTP status came.
    Status(u16),
    /// No connection was made, so the request was not sent.
    Connect,
    /// The TLS handshake failed (for example, the server certificate is not trusted), so the request was not sent. A
    /// new try gives the same result, so there is none.
    Tls,
    /// The request was sent and no full answer came.
    Cut,
}

impl Outcome {
    /// The error of a try with no answer for a request of `kind`: `tls_failed` (exit 1) for a failed handshake;
    /// `network` (exit 8) when the request was not sent or is a read; `unknown_outcome` (exit 9) when a write or a call
    /// was sent. `None` for an answer.
    #[must_use]
    pub fn error(&self, kind: RequestKind) -> Option<RemoteError> {
        match (self, kind) {
            (Outcome::Status(_), _) => None,
            (Outcome::Tls, _) => Some(
                RemoteError::new("tls_failed", "the TLS handshake with the server failed", Exit::Failure)
                    .with_hint("the server certificate must be valid for its name and signed by a root that the system trusts"),
            ),
            (Outcome::Connect, _) => Some(RemoteError::network("the client could not connect to the server")),
            (Outcome::Cut, RequestKind::Read) => Some(RemoteError::network("the connection ended before the full answer came")),
            (Outcome::Cut, RequestKind::Keyed | RequestKind::Once) => Some(
                RemoteError::unknown_outcome("the connection ended after the request was sent; the change may or may not be done")
                    .with_hint("read the data again to see if the change is done"),
            ),
        }
    }
}

/// `true` when a request of `kind` is sent again after the try number `tries` (1 for the first) gave `outcome`: a read
/// or a keyed write after a connect failure, a cut answer, 429 or 503, for at most [`MAX_TRIES`] tries in all.
#[must_use]
pub fn should_retry(kind: RequestKind, outcome: &Outcome, tries: u32) -> bool {
    if tries >= MAX_TRIES || kind == RequestKind::Once {
        return false;
    }
    matches!(outcome, Outcome::Connect | Outcome::Cut | Outcome::Status(429 | 503))
}

/// `true` when the error body `body` has the code `hook_timeout`. Such an answer is not tried again, also as a 503: the
/// hook limits of the server count CPU time, so a repeat passes the same limit again.
#[must_use]
pub fn is_hook_timeout(body: Option<&[u8]>) -> bool {
    body.and_then(|bytes| ferrobase_json::from_slice::<Value>(bytes).ok())
        .is_some_and(|body| body.get("error").and_then(|error| error.get("code")).and_then(Value::as_str) == Some("hook_timeout"))
}

/// The wait before the next try after an answer with `headers`: `Retry-After` in seconds, at most [`MAX_WAIT`]; else
/// (no header, an HTTP date, text that does not parse) [`DEFAULT_WAIT`].
#[must_use]
pub fn wait_of(headers: &HeaderMap) -> Duration {
    let seconds = headers.get(header::RETRY_AFTER).and_then(|value| value.to_str().ok()).and_then(|text| text.trim().parse::<u64>().ok());
    seconds.map_or(DEFAULT_WAIT, |seconds| Duration::from_secs(seconds).min(MAX_WAIT))
}

/// A shared writer for the `--verbose` lines (the stderr of the command).
pub type Verbose = Arc<Mutex<dyn Write + Send>>;

/// The wait between two tries. A test gives one that records the time and returns at once.
pub type Pause = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// `true` when the client of `origin` uses the proxy of the environment (`HTTPS_PROXY`, …): for `https` only. Through
/// a proxy, `https` is a `CONNECT` tunnel, so the credential goes inside TLS to the server. For a loopback `http`
/// origin, a proxy would get the credential as plain text, so the client uses no proxy.
#[must_use]
pub fn uses_system_proxy(origin: &Origin) -> bool {
    origin.url.scheme() == "https"
}

/// The settings of a [`Client`].
pub struct ClientOptions {
    /// The origin of each request.
    pub origin: Origin,
    /// The credential, sent as `Authorization: Bearer` on each request; `None` for a request that signs in.
    pub credential: Option<Credential>,
    /// Where `--verbose` writes one line for each try: method, path, status, request id and milliseconds.
    pub verbose: Option<Verbose>,
    /// The wait between two tries; `None` is the real wait (`tokio::time::sleep`).
    pub pause: Option<Pause>,
}

/// The HTTP client of one context: one origin and one credential.
pub struct Client {
    origin: Origin,
    credential: Option<Credential>,
    verbose: Option<Verbose>,
    pause: Option<Pause>,
    http: reqwest::Client,
}

impl fmt::Debug for Client {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Client")
            .field("origin", &self.origin.text)
            .field("signed_in", &self.credential.is_some())
            .field("verbose", &self.verbose.is_some())
            .finish_non_exhaustive()
    }
}

/// A full answer with a success status.
#[derive(Clone, Debug)]
pub struct Answer {
    /// The HTTP status (2xx).
    pub status: u16,
    /// The headers of the answer.
    pub headers: HeaderMap,
    /// The `X-Request-Id` of the answer.
    pub request_id: Option<String>,
    /// The JSON body; `Value::Null` for an empty body.
    pub body: Value,
}

/// The body of a request. `Debug` shows the length and the type only: a body can hold a password.
#[derive(Clone)]
pub enum RequestBody {
    /// These bytes, with this `Content-Type`.
    Bytes(Vec<u8>, &'static str),
    /// These bytes that hold a secret (a password, a code or a token), with this `Content-Type`; they are erased on
    /// drop.
    Secret(Zeroizing<Vec<u8>>, &'static str),
    /// The bytes of this file, streamed with its length, with this `Content-Type`; the file is opened again for each
    /// try.
    File(PathBuf, &'static str),
}

impl fmt::Debug for RequestBody {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RequestBody::Bytes(bytes, content_type) => write!(formatter, "Bytes({} bytes, {content_type})", bytes.len()),
            RequestBody::Secret(bytes, content_type) => write!(formatter, "Secret({} bytes, {content_type})", bytes.len()),
            RequestBody::File(path, content_type) => write!(formatter, "File({}, {content_type})", path.display()),
        }
    }
}

/// A full answer with a success status whose body the client did not read as JSON (`route` and `file`).
#[derive(Clone, Debug)]
pub struct RawAnswer {
    /// The HTTP status (2xx).
    pub status: u16,
    /// The headers of the answer.
    pub headers: HeaderMap,
    /// The `X-Request-Id` of the answer.
    pub request_id: Option<String>,
    /// The body (at most [`MAX_TEXT_BODY`]); `None` when it went to the [`BodySink`] of the request.
    pub body: Option<Vec<u8>>,
}

/// Where the body of a success answer goes, as it comes: a file or stdout. A body of an error answer is read as JSON,
/// never written here.
pub trait BodySink: Send {
    /// Makes the sink ready for the body of a new try: a file is made empty. `Ok(false)` when it cannot be, because bytes
    /// of an earlier try already went on (to stdout): the client then sends no new try.
    ///
    /// # Errors
    ///
    /// The error of the file.
    fn restart(&mut self) -> std::io::Result<bool>;

    /// Writes the next part of the body.
    ///
    /// # Errors
    ///
    /// The error of the write.
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<()>;
}

/// The end of the read of an answer body.
enum ReadFail {
    /// The connection ended before the full body came.
    Cut,
    /// The body is larger than [`MAX_TEXT_BODY`].
    TooLarge,
    /// The body could not go to the sink: a local fault, which ends the request with no new try.
    Local(RemoteError),
}

impl Client {
    /// A client for `options`: rustls with the roots of the system and HTTP/1.1 only, no redirect, the proxy of the
    /// environment for `https` only (see [`uses_system_proxy`]), no retry of `reqwest` (the client has its own), and
    /// the user agent [`USER_AGENT`].
    ///
    /// # Errors
    ///
    /// `usage` when the credential cannot be an HTTP header value; `network` when the TLS settings cannot be made.
    pub fn new(options: ClientOptions) -> Result<Client, RemoteError> {
        if let Some(credential) = &options.credential {
            bearer(credential)?;
        }
        let tls = ferrobase_client_tls::ring_tls(
            reqwest::Client::builder(),
            &ferrobase_client_tls::Roots::System,
            ferrobase_client_tls::Alpn::Http1,
        )
        .map_err(|_| RemoteError::network("the client could not make its TLS settings"))?;
        let tls = if uses_system_proxy(&options.origin) { tls } else { tls.no_proxy() };
        let http = tls
            .redirect(redirect::Policy::none())
            .retry(reqwest::retry::never())
            .http1_only()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_BOUND)
            .read_timeout(READ_BOUND)
            .build()
            .map_err(|_| RemoteError::network("the client could not make its HTTP client"))?;
        Ok(Client { origin: options.origin, credential: options.credential, verbose: options.verbose, pause: options.pause, http })
    }

    /// The origin of each request of this client.
    #[must_use]
    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// Sends `method` to `path` on the origin with the JSON `body` and the extra `headers`, tries again as `kind`
    /// allows, and reads the JSON answer (at most [`MAX_TEXT_BODY`]).
    ///
    /// # Errors
    ///
    /// `usage` for a path that is not a path; `redirect_refused` for a 3xx answer; the server's error for an error
    /// answer (`{"error": {code, message, field?, reason?}}`, `field` and `reason` in the hint), `invalid_answer` for an
    /// error answer with no error document and for a success answer that is not JSON; `network` and
    /// `unknown_outcome` when no answer came (see [`Outcome::error`]).
    pub async fn json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        kind: RequestKind,
        headers: HeaderMap,
    ) -> Result<Answer, RemoteError> {
        let body = match body {
            Some(value) => Some(RequestBody::Bytes(
                serde_json::to_vec(&value).map_err(|_| RemoteError::usage("the request body is not JSON"))?,
                "application/json",
            )),
            None => None,
        };
        let raw = self.send(method, path, body.as_ref(), kind, headers, None).await?;
        json_of(raw)
    }

    /// As [`Client::json`], with a body that can stream: the bytes of a file go to the server as they are read, with
    /// the length of the file.
    ///
    /// # Errors
    ///
    /// As [`Client::json`]; `usage` when the file cannot be opened.
    pub async fn stream_body(
        &self,
        method: Method,
        path: &str,
        body: &RequestBody,
        kind: RequestKind,
        headers: HeaderMap,
    ) -> Result<Answer, RemoteError> {
        let raw = self.send(method, path, Some(body), kind, headers, None).await?;
        json_of(raw)
    }

    /// As [`Client::stream_body`], with an answer body of any type: with `sink`, the body of a success answer goes to
    /// it as it comes (any size); with none, it is read into memory (at most [`MAX_TEXT_BODY`]). A `Content-Type` and
    /// an `Accept` of `headers` replace those of the client.
    ///
    /// # Errors
    ///
    /// As [`Client::json`], with no `invalid_answer` for a success body that is not JSON; `file_write` (exit 1) when
    /// the sink refuses the body; `network` when a try was cut after a part of its body went to a sink that cannot
    /// start again.
    pub async fn raw(
        &self,
        method: Method,
        path: &str,
        body: Option<&RequestBody>,
        (kind, headers): (RequestKind, HeaderMap),
        sink: Option<&mut dyn BodySink>,
    ) -> Result<RawAnswer, RemoteError> {
        self.send(method, path, body, kind, headers, sink).await
    }

    /// Sends the request until an answer comes or the retry rule stops, and makes the result.
    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&RequestBody>,
        kind: RequestKind,
        headers: HeaderMap,
        mut sink: Option<&mut dyn BodySink>,
    ) -> Result<RawAnswer, RemoteError> {
        let url = self.origin.url_of(path)?;
        let typed = headers.contains_key(header::CONTENT_TYPE);
        let mut tries = 0;
        // A try was sent and cut, so the server can have done the request.
        let mut sent = false;
        loop {
            tries += 1;
            let started = Instant::now();
            let mut request = self.http.request(method.clone(), url.clone()).headers(headers.clone());
            if !headers.contains_key(header::ACCEPT) {
                request = request.header(header::ACCEPT, "application/json");
            }
            if let Some(credential) = &self.credential {
                request = request.header(header::AUTHORIZATION, bearer(credential)?);
            }
            if let Some(body) = body {
                request = with_body(request, body, typed).await?;
            }
            let (outcome, answer) = match request.send().await {
                Ok(mut response) => {
                    let status = response.status().as_u16();
                    let headers = response.headers().clone();
                    let read = match sink.as_deref_mut() {
                        Some(sink) if (200..300).contains(&status) => write_body(&mut response, sink).await.map(|()| None),
                        _ => read_body(&mut response).await.map(Some),
                    };
                    match read {
                        Ok(bytes) => (Outcome::Status(status), Some((headers, Ok(bytes)))),
                        Err(ReadFail::Cut) => (Outcome::Cut, None),
                        Err(ReadFail::TooLarge) => (Outcome::Status(status), Some((headers, Err(status)))),
                        Err(ReadFail::Local(error)) => return Err(error),
                    }
                }
                Err(error) => (outcome_of_send_error(error.is_connect(), is_tls_failure(&error)), None),
            };
            sent |= outcome == Outcome::Cut;
            let request_id = answer.as_ref().and_then(|(headers, _)| request_id_of(headers));
            self.trace(&method, path, &outcome, request_id.as_deref(), started.elapsed());
            // The body is read for its code only when a retry is due (a 429 or a 503), not for each answer.
            let same_again = || answer.as_ref().is_some_and(|(_, body)| body.as_ref().is_ok_and(|bytes| is_hook_timeout(bytes.as_deref())));
            if should_retry(kind, &outcome, tries) && !same_again() {
                let wait = answer.as_ref().map_or(DEFAULT_WAIT, |(headers, _)| wait_of(headers));
                match &self.pause {
                    Some(pause) => pause(wait).await,
                    None => tokio::time::sleep(wait).await,
                }
                continue;
            }
            let result = match (answer, outcome.error(kind)) {
                (_, Some(error)) => Err(error),
                (Some((headers, Ok(bytes))), None) => finish(status_of(outcome), headers, request_id, bytes),
                (Some((headers, Err(status))), None) => Err(too_large(status, &headers, request_id)),
                (None, None) => Err(RemoteError::network("no answer came")),
            };
            // A keyed write whose earlier try was sent and cut can be done on the server: a later failure (no
            // connection, a 503) does not show that it is not, so the result stays unknown. A decided write refusal of
            // the repeat does show it, so it keeps its own code.
            return match (kind, sent, result) {
                (RequestKind::Keyed, true, Err(later)) if !is_decided_refusal(&later) => Err(unknown_after_cut(&later)),
                (_, _, result) => result,
            };
        }
    }

    /// Writes the `--verbose` line of one try. It never holds a header.
    fn trace(&self, method: &Method, path: &str, outcome: &Outcome, request_id: Option<&str>, elapsed: Duration) {
        let Some(verbose) = &self.verbose else {
            return;
        };
        let status = match outcome {
            Outcome::Status(status) => status.to_string(),
            Outcome::Connect => "no-connection".to_owned(),
            Outcome::Tls => "tls-failed".to_owned(),
            Outcome::Cut => "cut".to_owned(),
        };
        let line = format!("{method} {path} {status} {} {}ms", request_id.unwrap_or("-"), elapsed.as_millis());
        let mut writer = verbose.lock().unwrap_or_else(PoisonError::into_inner);
        // A stderr that refuses the line does not change the result of the request.
        let _ = writeln!(writer, "{}", terminal_safe(&line)).and_then(|()| writer.flush());
    }
}

/// The `Authorization` value of `credential`, marked sensitive so that no `Debug` of `reqwest` shows it.
fn bearer(credential: &Credential) -> Result<HeaderValue, RemoteError> {
    let text = Zeroizing::new(format!("Bearer {}", credential.expose()));
    let mut value =
        HeaderValue::from_str(&text).map_err(|_| RemoteError::usage("the credential has characters that an HTTP header cannot hold"))?;
    value.set_sensitive(true);
    Ok(value)
}

/// `request` with `body`, and the `Content-Type` of the body unless `typed` (the headers of the request have one).
async fn with_body(request: reqwest::RequestBuilder, body: &RequestBody, typed: bool) -> Result<reqwest::RequestBuilder, RemoteError> {
    let typed_as = |request: reqwest::RequestBuilder, content_type: &'static str| {
        if typed { request } else { request.header(header::CONTENT_TYPE, content_type) }
    };
    Ok(match body {
        RequestBody::Bytes(bytes, content_type) => typed_as(request, content_type).body(bytes.clone()),
        // The copy that `reqwest` sends is not erased: it is out of reach of the client.
        RequestBody::Secret(bytes, content_type) => typed_as(request, content_type).body(bytes.to_vec()),
        RequestBody::File(path, content_type) => {
            let opened = |_| RemoteError::usage(format!("the file {} cannot be read", terminal_safe(&path.display().to_string())));
            let file = tokio::fs::File::open(path).await.map_err(opened)?;
            let length = file.metadata().await.map_err(opened)?.len();
            typed_as(request.header(header::CONTENT_LENGTH, length), content_type).body(file)
        }
    })
}

/// Writes the body of `response` to `sink` as it comes, after [`BodySink::restart`].
async fn write_body(response: &mut reqwest::Response, sink: &mut dyn BodySink) -> Result<(), ReadFail> {
    let local = |error: std::io::Error| ReadFail::Local(file_write(&error));
    if !sink.restart().map_err(local)? {
        let error = RemoteError::network("the connection ended after a part of the answer was written; the answer is not whole")
            .with_hint("send the command again with --output <file>");
        return Err(ReadFail::Local(error));
    }
    while let Some(chunk) = response.chunk().await.map_err(|_| ReadFail::Cut)? {
        sink.write(&chunk).map_err(local)?;
    }
    Ok(())
}

/// The `file_write` error (exit 1) of a body that could not be written. The message has the kind of the fault, not a
/// path.
#[must_use]
pub fn file_write(error: &std::io::Error) -> RemoteError {
    RemoteError::new("file_write", format!("the answer could not be written: {}", error.kind()), Exit::Failure)
}

/// The body of `response`, at most [`MAX_TEXT_BODY`] bytes.
async fn read_body(response: &mut reqwest::Response) -> Result<Vec<u8>, ReadFail> {
    if response.content_length().is_some_and(|length| length > u64::try_from(MAX_TEXT_BODY).unwrap_or(u64::MAX)) {
        return Err(ReadFail::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ReadFail::Cut)? {
        if bytes.len() + chunk.len() > MAX_TEXT_BODY {
            return Err(ReadFail::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The outcome of a send that gave no answer: `connect` when the error is of the connection (`is_connect`), `tls` when
/// its chain holds a `rustls` error. A TLS failure counts only in the connection (the handshake): a `rustls` error
/// after the send is a cut. Each other error (a timeout, a file that fails to read while it streams, a cut) can come
/// after the server got the request, so it counts as a cut too: a write then ends as `unknown_outcome` (fail closed).
#[must_use]
pub fn outcome_of_send_error(connect: bool, tls: bool) -> Outcome {
    match (connect, tls) {
        (true, true) => Outcome::Tls,
        (true, false) => Outcome::Connect,
        (false, _) => Outcome::Cut,
    }
}

/// `true` when `later`, the error of a repeat of a keyed write after a cut, shows that the write is not done: a JSON
/// write refusal (400, 403, 404, 409, 422) other than `key_reused`. The server gives the stored refusal of the key, or
/// the repeat ran and was refused. A 401, 429, 5xx, `key_reused`, an answer with no error document, and no answer are
/// no proof.
fn is_decided_refusal(later: &RemoteError) -> bool {
    matches!(later.status, Some(400 | 403 | 404 | 409 | 422)) && !matches!(later.code.as_str(), "key_reused" | "invalid_answer")
}

/// `true` when the source chain of `error` holds a `rustls` error: the TLS handshake failed. A `rustls` error comes
/// wrapped in `std::io::Error`s (two of them with reqwest 0.13), whose `source` skips the wrapped error, so the walk
/// goes into the wrapped error of each `io::Error`.
fn is_tls_failure(error: &reqwest::Error) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = current {
        if error.is::<rustls::Error>() {
            return true;
        }
        let wrapped = error.downcast_ref::<std::io::Error>().and_then(std::io::Error::get_ref);
        current = match wrapped {
            Some(inner) => Some(inner as &(dyn std::error::Error + 'static)),
            None => error.source(),
        };
    }
    false
}

/// The `X-Request-Id` of `headers`, when it is text.
fn request_id_of(headers: &HeaderMap) -> Option<String> {
    headers.get(REQUEST_ID).and_then(|value| value.to_str().ok()).map(str::to_owned)
}

/// The `Ferrobase-Seq` of `headers`: the commit sequence of the last write of a route call, when it is a number.
#[must_use]
pub fn seq_of(headers: &HeaderMap) -> Option<u64> {
    headers.get("ferrobase-seq").and_then(|value| value.to_str().ok()).and_then(|text| text.parse().ok())
}

/// The status of an outcome with an answer.
fn status_of(outcome: Outcome) -> u16 {
    match outcome {
        Outcome::Status(status) => status,
        Outcome::Connect | Outcome::Tls | Outcome::Cut => 0,
    }
}

/// The `unknown_outcome` error of a keyed write whose earlier try was cut after the send and whose last try gave
/// `later`.
fn unknown_after_cut(later: &RemoteError) -> RemoteError {
    let message = format!(
        "an earlier try was cut after the request was sent, and the last try gave `{}`; the change may or may not be done",
        later.code
    );
    RemoteError::unknown_outcome(message).with_hint("read the data again to see if the change is done")
}

/// The `invalid_answer` error of a body larger than [`MAX_TEXT_BODY`].
fn too_large(status: u16, headers: &HeaderMap, request_id: Option<String>) -> RemoteError {
    let mut error = RemoteError::new("invalid_answer", "the answer is larger than 16 MiB", Exit::Failure);
    error.status = Some(status);
    error.request_id = request_id;
    // The body is not read, so only the header can name the commit of a route call.
    error.seq = seq_of(headers);
    error
}

/// The JSON answer of a success: the body of `raw` as JSON (`Value::Null` for an empty body).
fn json_of(raw: RawAnswer) -> Result<Answer, RemoteError> {
    let RawAnswer { status, headers, request_id, body } = raw;
    let bytes = body.unwrap_or_default();
    let parsed = if bytes.is_empty() { Ok(Value::Null) } else { ferrobase_json::from_slice::<Value>(&bytes) };
    match parsed {
        Ok(body) => Ok(Answer { status, headers, request_id, body }),
        Err(_) => {
            let mut error =
                RemoteError::new("invalid_answer", format!("the server answered {status} with a body that is not JSON"), Exit::Failure);
            error.status = Some(status);
            error.request_id = request_id;
            Err(error)
        }
    }
}

/// The result of a full answer: the answer of a success; else the error of the status and the body (`None` only for a
/// success whose body went to a sink).
fn finish(status: u16, headers: HeaderMap, request_id: Option<String>, body: Option<Vec<u8>>) -> Result<RawAnswer, RemoteError> {
    if (300..400).contains(&status) {
        let mut error = RemoteError::new("redirect_refused", format!("the server answered {status} with a redirect"), Exit::Failure)
            .with_hint("the client follows no redirect; give the URL of the server itself");
        error.status = Some(status);
        error.request_id = request_id;
        return Err(error);
    }
    if (200..300).contains(&status) {
        return Ok(RawAnswer { status, headers, request_id, body });
    }
    let bytes = body.unwrap_or_default();
    let body = ferrobase_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    let mut error = RemoteError::from_answer(status, &body, request_id);
    // A route's error answer can name its commit in the header only (owner decision D13).
    if error.seq.is_none() {
        error.seq = seq_of(&headers);
    }
    let detail =
        |key: &str| body.get("error").and_then(|error| error.get(key)).and_then(Value::as_str).map(|text| format!("{key}: {text}"));
    let hint: Vec<String> = ["field", "reason"].into_iter().filter_map(detail).collect();
    Err(if hint.is_empty() { error } else { error.with_hint(hint.join("; ")) })
}
