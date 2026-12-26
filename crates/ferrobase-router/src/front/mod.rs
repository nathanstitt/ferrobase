//! The HTTP front of the router (plan 9-2, Task 7; rulings 12, 13, 14; checklist 10-14, 19-21, 26, 28, 29).
//!
//! The front serves HTTP/1.1 on `router.http.bind`: plain behind a TLS proxy, or TLS that the router ends
//! ([`Front::serve_tls`], plan 9-3 rulings 7 and 8). For each connection, in order:
//!
//! 1. The caps of checklist 26 ([`caps`]): over a cap, the connection is closed at its accept. On TLS the listener
//!    counts them, before the handshake ([`crate::tls::RouterTls::listener`]).
//! 2. A plain peer that is not loopback and not in `router.http.trustedProxy` gets 403 `insecure_transport` for each
//!    request, before any other step (ruling 13). On TLS the transport is the truth: the client is the TCP peer, the
//!    scheme is `https`, and each answer with no `Strict-Transport-Security` gets [`crate::tls::HSTS`].
//! 3. Each request head is read a second time below hyper ([`scan`]): `Content-Length` with `Transfer-Encoding` is 400.
//!    `CONNECT` is 405: the front never tunnels.
//! 4. The org comes only from `Host` ([`host`]): a bad, double or missing host is 400; a host outside the base domain is
//!    the org of its `verified` custom host name (plan 9-3, Task 5), else 421; `www` redirects to the apex with 308;
//!    the apex follows `router.apexRedirect` (307) or gets a fixed page; a reserved name gets the one 404.
//! 5. [`Lifecycle::get_within`] gives the open org: an org that is not routable gets the one 404, with no open; a
//!    browser request (an `Accept` with `text/html`) that waits 3 s gets the starting page, any other request 503 after
//!    30 s; the open goes on (ruling 12).
//! 6. The proxy sends the request to the HTTP socket of the org's shard over a pooled connection ([`pool`]), with the
//!    headers of ruling 14 ([`headers`]) and a body that streams ([`body`]). An upgrade is joined both ways with a fixed
//!    buffer. A 421 `misdirected` or a 503 `closing` that the shard marks as its own (ruling R-7-1) makes one more
//!    lookup when the request can be sent again; else the answer is 503. An unmarked 421 or 503 is the app's: it
//!    passes on.
use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{body::Body, extract::Request, response::Response};
use bytes::{Bytes, BytesMut};
use ferrobase_sync::time::Timer;
use ferrobase_tls::{linger::Linger, public_serve::Limits};
use hyper::{
    StatusCode, Uri, Version,
    body::{Body as _, Incoming},
    header::{ACCEPT, HeaderValue, STRICT_TRANSPORT_SECURITY},
    upgrade::OnUpgrade,
};
use hyper_util::rt::TokioIo;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt as _},
    sync::watch,
};

use crate::{
    hostnames::HostTable,
    lifecycle::{GetError, Lifecycle, RETRY_AFTER},
    settings::{RouterSettings, Scheme},
};

pub mod body;
pub mod caps;
pub mod headers;
pub mod host;
pub mod pages;
pub mod pool;
pub mod scan;

pub use host::HostRoute;
pub use pages::NOT_FOUND_PAGE;

use body::{Held, Inbound, Shared};
use caps::{Caps, Counted};
pub use headers::Transport;
use headers::{Forwarding, answer_headers, canonical, client_of, proto_of, request_headers, shard_answer, trusted, wants_upgrade};
use host::{request_host, route};
use pool::{Pool, PoolKey, Pooled};
use scan::{Scan, ScanIo, Verdict};

/// The longest wait of a browser request for the open of its org, before the starting page (ruling 12).
pub const BROWSER_WAIT: Duration = Duration::from_secs(3);

/// The longest wait of any other request for the open of its org, before 503 (ruling 12).
pub const API_WAIT: Duration = Duration::from_secs(30);

/// The most bytes of a 421 or a 503 of a shard that the router reads to find its code (ruling 14).
pub const PEEK_BYTES: usize = 4096;

/// The time with no progress of a connection of the front (the shard's own value, `tls_service.rs`).
const PROGRESS: Duration = Duration::from_secs(30);

/// The limits of a connection of the front (checklist 26): the head limit (30 s), the progress limit and the linger
/// of a public listener.
const LIMITS: Limits = Limits { head: ferrobase_sync::head_timeout::HEAD_TIMEOUT, progress: PROGRESS, linger: Linger::DEFAULT };

/// The wait after an accept that failed (for example: no free descriptor), so the loop does not spin.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// The code of a 421 of a shard that does not serve the org (`shard/http.rs`).
const MISDIRECTED: &str = "misdirected";

/// The code of a 503 of a shard whose org closes (`shard/http.rs`).
const CLOSING: &str = "closing";

/// The result of [`Front::drain`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drained {
    /// The requests in flight when the drain began.
    pub waited: usize,
    /// The requests still in flight when the grace ended: the stop cuts them.
    pub cut: usize,
}

/// What the front shares.
struct FrontInner {
    lifecycle: Lifecycle,
    settings: Arc<RouterSettings>,
    timer: Arc<dyn Timer>,
    pool: Pool,
    caps: Caps,
    stop: watch::Sender<bool>,
    /// The requests in flight to the shards: from the lookup to the end of the answer (or of a joined socket).
    in_flight: Arc<watch::Sender<usize>>,
    /// The verified custom host names (plan 9-3, Task 5).
    hosts: HostTable,
}

/// One request in flight ([`FrontInner::in_flight`]): its drop counts it down.
struct InFlight(Arc<watch::Sender<usize>>);

impl InFlight {
    /// Counts one more request in flight in `count`.
    fn new(count: &Arc<watch::Sender<usize>>) -> InFlight {
        count.send_modify(|count| *count += 1);
        InFlight(Arc::clone(count))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count = count.saturating_sub(1));
    }
}

/// The HTTP front. A clone shares it.
#[derive(Clone)]
pub struct Front {
    inner: Arc<FrontInner>,
}

impl std::fmt::Debug for Front {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Front").finish_non_exhaustive()
    }
}

/// One connection of the front.
struct Conn {
    front: Front,
    peer: std::net::IpAddr,
    transport: Transport,
    /// TLS, loopback or a trusted proxy (ruling 13).
    allowed: bool,
    /// A trusted proxy: its requests count for the client address that it gives.
    proxy: bool,
    scan: Scan,
    /// The place of the connection in the caps of the front; `None` on TLS, where the listener holds it in the socket.
    counted: Option<Arc<Counted>>,
}

impl Front {
    /// The front of the orgs of `lifecycle`, with the settings `settings` (the base domain, the trusted proxies, the
    /// caps, the pool) and the timer `timer` of the idle close of the pool.
    #[must_use]
    pub fn new(lifecycle: Lifecycle, settings: Arc<RouterSettings>, timer: Arc<dyn Timer>) -> Front {
        Front::with_hosts(lifecycle, settings, timer, HostTable::default())
    }

    /// [`Front::new`] with the table `hosts` of the verified custom host names (plan 9-3, Task 5): a host outside the
    /// base domain routes to the org of its verified row, and gets the 421 when it has none.
    #[must_use]
    pub fn with_hosts(lifecycle: Lifecycle, settings: Arc<RouterSettings>, timer: Arc<dyn Timer>, hosts: HostTable) -> Front {
        let pool = Pool::new(settings.shards.pool_per_shard, Arc::clone(&timer));
        let caps = Caps::new(settings.http_max_connections, settings.http_max_per_address);
        let stop = watch::channel(false).0;
        let in_flight = Arc::new(watch::channel(0).0);
        Front { inner: Arc::new(FrontInner { lifecycle, settings, timer, pool, caps, stop, in_flight, hosts }) }
    }

    /// The pool of the connections to the shards.
    #[must_use]
    pub fn pool(&self) -> &Pool {
        &self.inner.pool
    }

    /// Accepts on `listener` until [`Front::stop`], and serves each connection on its own task.
    pub async fn serve(&self, listener: tokio::net::TcpListener) {
        let mut stop = self.inner.stop.subscribe();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, peer)) => {
                        ferrobase_spawn::spawn(self.clone().connection(stream, peer));
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "the front cannot accept a connection");
                        self.inner.timer.sleep(ACCEPT_PAUSE).await;
                    }
                },
                () = stopped(&mut stop) => return,
            }
        }
    }

    /// Stops the accept and ends each joined socket (checklist 29). A request that comes after it on a kept connection
    /// gets 503 with `Retry-After`. The requests in flight go on: [`Front::drain`] waits for them (ruling 19).
    pub fn stop(&self) {
        self.inner.stop.send_replace(true);
    }

    /// The drain of the stop of the router (ruling 19): waits until no request is in flight, at most `grace` on the
    /// timer. Gives the count of requests in flight at the start, and the count still in flight at the end (cut).
    pub async fn drain(&self, grace: Duration) -> Drained {
        let mut count = self.inner.in_flight.subscribe();
        let waited = *count.borrow_and_update();
        let wait = self.inner.timer.sleep(grace);
        tokio::select! {
            // The sender lives in `self`.
            _ = count.wait_for(|count| *count == 0) => {}
            () = wait => {}
        }
        let cut = *self.inner.in_flight.borrow();
        if cut > 0 {
            tracing::warn!(cut, grace_ms = grace.as_millis(), "requests are in flight after the grace of the stop; the stop cuts them");
        }
        Drained { waited, cut }
    }

    /// Accepts the TLS connections of `listener` until [`Front::stop`], and serves each one on its own task (9-3 rulings
    /// 7 and 8). The listener ends each handshake in its time and counts the caps before it.
    pub async fn serve_tls(&self, mut listener: ferrobase_tls::listener::TlsListener) {
        let mut stop = self.inner.stop.subscribe();
        loop {
            tokio::select! {
                (io, peer) = axum::serve::Listener::accept(&mut listener) => {
                    ferrobase_spawn::spawn(self.clone().serve_on(io, peer, Transport::Tls));
                }
                () = stopped(&mut stop) => return,
            }
        }
    }

    /// Serves one plain connection of `peer` until it ends. Over a cap of checklist 26 it ends at once, with no byte read.
    pub async fn connection<I>(self, io: I, peer: SocketAddr)
    where
        I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        self.serve_on(io, peer, Transport::Plain).await;
    }

    /// Serves one connection of `peer` on `transport` until it ends.
    async fn serve_on<I>(self, io: I, peer: SocketAddr, transport: Transport)
    where
        I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let ip = canonical(peer.ip());
        let (allowed, proxy, counted) = match transport {
            // The TLS listener counted the connection before its handshake, and its place lives in `io`.
            Transport::Tls => (true, false, None),
            Transport::Plain => {
                let proxy = trusted(ip, &self.inner.settings.trusted_proxy);
                let Some(counted) = self.inner.caps.connection(ip, !proxy) else { return };
                (ip.is_loopback() || proxy, proxy, Some(Arc::new(counted)))
            }
        };
        let scan = Scan::default();
        let io = ScanIo::new(io, scan.clone());
        let conn = Arc::new(Conn { front: self, peer: ip, transport, allowed, proxy, scan, counted });
        let router = axum::Router::new().fallback(move |request: Request| {
            let conn = Arc::clone(&conn);
            async move {
                let mut response = conn.handle(request).await;
                if transport == Transport::Tls && !response.headers().contains_key(STRICT_TRANSPORT_SECURITY) {
                    response.headers_mut().insert(STRICT_TRANSPORT_SECURITY, HeaderValue::from_static(crate::tls::HSTS));
                }
                response
            }
        });
        ferrobase_tls::public_serve::serve_connection(io, peer, router, LIMITS).await;
    }
}

/// True for a browser request: an `Accept` header with `text/html` (ruling 12).
fn browser(request: &Request) -> bool {
    request.headers().get_all(ACCEPT).iter().filter_map(|value| value.to_str().ok()).any(|text| text.contains("text/html"))
}

/// The origin form of `uri`: its path and query.
fn origin_form(uri: &Uri) -> Uri {
    uri.path_and_query().map_or_else(|| Uri::from_static("/"), |path| Uri::from(path.clone()))
}

/// The scheme text of `scheme`.
fn scheme_text(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Http => "http",
        Scheme::Https => "https",
    }
}

/// Reads frames of `body` until it ends or [`PEEK_BYTES`] came, whichever is first: the reads stop there. Gives the
/// bytes (the last frame whole, so they can be more than [`PEEK_BYTES`]; the client gets them all first, as the prefix)
/// and true when the body ended.
async fn peek(body: &mut Incoming) -> Result<(Bytes, bool), hyper::Error> {
    let mut bytes = BytesMut::new();
    while bytes.len() < PEEK_BYTES {
        let Some(frame) = http_body_util::BodyExt::frame(body).await else { return Ok((bytes.freeze(), true)) };
        if let Ok(data) = frame?.into_data() {
            bytes.extend_from_slice(&data);
        }
    }
    Ok((bytes.freeze(), body.is_end_stream()))
}

/// The code of an error answer of a shard: only a whole body of at most [`PEEK_BYTES`] can be one.
fn code_of(bytes: &[u8], ended: bool) -> Option<String> {
    if !ended || bytes.len() > PEEK_BYTES {
        return None;
    }
    let answer: ferrobase_shard_protocol::ErrorAnswer = ferrobase_json::from_slice(bytes).ok()?;
    Some(answer.error.code)
}

/// The answer to the client of an answer of a shard: its status and the headers of ruling 14, and `body`.
fn pass_on(parts: hyper::http::response::Parts, body: Inbound) -> Response {
    let mut response = Response::new(Body::new(body));
    *response.status_mut() = parts.status;
    *response.headers_mut() = answer_headers(parts.headers, false);
    response
}

impl Conn {
    /// The answer to one request.
    async fn handle(self: Arc<Self>, request: Request) -> Response {
        // After the stop no request starts: the drain waits only for the ones in flight (ruling 19).
        if *self.front.inner.stop.borrow() {
            return pages::unavailable(RETRY_AFTER);
        }
        if !self.allowed {
            return pages::insecure_transport();
        }
        if self.scan.next() != Verdict::Clean {
            return pages::bad_request();
        }
        if request.method() == hyper::Method::CONNECT {
            return pages::method_not_allowed();
        }
        let Ok(host) = request_host(request.headers(), request.uri()) else { return pages::bad_request() };
        let settings = &self.front.inner.settings;
        match route(&host, &settings.base_domain) {
            // Only a verified row routes a custom name (checklist 7); a pending name stays a foreign host.
            HostRoute::Foreign => match self.front.inner.hosts.slug_of(&host) {
                Some(slug) => self.proxy(&slug, &host, request).await,
                None => pages::unknown_host(),
            },
            HostRoute::Reserved => pages::not_found(),
            HostRoute::Www => {
                let port = settings.public_port.map_or_default(|port| format!(":{port}"));
                let path = request.uri().path_and_query().map_or("/", |path| path.as_str());
                let location = format!("{}://{}{port}{path}", scheme_text(settings.public_scheme), settings.base_domain);
                pages::redirect(StatusCode::PERMANENT_REDIRECT, &location).unwrap_or_else(pages::bad_request)
            }
            HostRoute::Apex => match &settings.apex_redirect {
                Some(url) => pages::redirect(StatusCode::TEMPORARY_REDIRECT, url).unwrap_or_else(pages::apex),
                None => pages::apex(),
            },
            HostRoute::Org(slug) => self.proxy(&slug, &host, request).await,
        }
    }

    /// Sends `request` to the shard of the org `slug` and gives its answer (ruling 14).
    async fn proxy(self: Arc<Self>, slug: &str, host: &str, request: Request) -> Response {
        let inner = &self.front.inner;
        let client = client_of(self.transport, self.peer, request.headers(), &inner.settings.trusted_proxy);
        // The count of the drain lives with the answer: each path that passes an answer on passes `held` with it.
        let mut held: Vec<Held> = vec![Box::new(InFlight::new(&inner.in_flight))];
        if self.proxy {
            let Some(counted) = inner.caps.client(client) else { return pages::too_many_connections() };
            held.push(Box::new(counted));
        }
        let browser = browser(&request);
        let wait = if browser { BROWSER_WAIT } else { API_WAIT };
        let (mut parts, body) = request.into_parts();
        let upgrade = wants_upgrade(&parts.headers).then(|| parts.extensions.remove::<OnUpgrade>()).flatten();
        let proto = proto_of(self.transport, scheme_text(inner.settings.public_scheme));
        let forwarding = Forwarding { org: slug, client, proto, host };
        let headers = request_headers(std::mem::take(&mut parts.headers), &forwarding);
        let mut shared = Shared::new(body);
        let mut retried = false;
        loop {
            let org = match inner.lifecycle.get_within(slug, wait).await {
                Ok(org) => org,
                Err(GetError::Unknown) => return pages::not_found(),
                Err(GetError::Unavailable { retry_after }) => return pages::unavailable(retry_after),
                Err(GetError::Starting) if browser => return pages::starting(),
                Err(GetError::Starting) => return pages::unavailable(RETRY_AFTER),
            };
            let key: PoolKey = (org.shard().name.clone(), org.shard().generation);
            let mut pooled = match inner.pool.checkout(&key, &org.shard().http).await {
                Ok(pooled) => pooled,
                Err(error) => {
                    tracing::warn!(org = %slug, error = %error, "the front cannot connect to the shard of the org");
                    return pages::bad_gateway();
                }
            };
            let mut out = hyper::Request::new(shared.outbound());
            *out.method_mut() = parts.method.clone();
            *out.uri_mut() = origin_form(&parts.uri);
            *out.version_mut() = Version::HTTP_11;
            *out.headers_mut() = headers.clone();
            let mut response = match pooled.sender().send_request(out).await {
                Ok(response) => response,
                Err(error) => {
                    tracing::warn!(org = %slug, error = %error, "the shard of the org gave no answer");
                    return pages::bad_gateway();
                }
            };
            let status = response.status();
            // Only an answer that the shard marks as its own can make one more lookup: an app could send the same
            // status and code (ruling R-7-1).
            let expected = match status {
                _ if !shard_answer(response.headers()) => None,
                StatusCode::MISDIRECTED_REQUEST => Some(MISDIRECTED),
                StatusCode::SERVICE_UNAVAILABLE => Some(CLOSING),
                _ => None,
            };
            if let Some(expected) = expected {
                let (answer, mut body) = response.into_parts();
                let Ok((prefix, ended)) = peek(&mut body).await else { return pages::bad_gateway() };
                if code_of(&prefix, ended).as_deref() != Some(expected) {
                    held.push(Box::new(org));
                    return pass_on(
                        answer,
                        Inbound::new(Some(prefix), body, ended, Some((inner.pool.clone(), pooled)), held, shared.sent()),
                    );
                }
                // The org is not (or no longer) in that shard: wait for the end of its close and look it up again once.
                drop((org, pooled, body));
                match (retried, shared.again()) {
                    (false, Some(again)) => {
                        shared = again;
                        retried = true;
                        continue;
                    }
                    _ => return pages::unavailable(RETRY_AFTER),
                }
            }
            if status == StatusCode::SWITCHING_PROTOCOLS
                && let Some(client_side) = upgrade
            {
                let shard_side = hyper::upgrade::on(&mut response);
                self.scan.stop();
                let (answer, _) = response.into_parts();
                held.push(Box::new(org));
                if let Some(counted) = &self.counted {
                    held.push(Box::new(Arc::clone(counted)));
                }
                ferrobase_spawn::spawn(join(client_side, shard_side, pooled, held, inner.stop.subscribe()));
                let mut switched = Response::new(Body::empty());
                *switched.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
                *switched.headers_mut() = answer_headers(answer.headers, true);
                return switched;
            }
            held.push(Box::new(org));
            let (answer, body) = response.into_parts();
            return pass_on(answer, Inbound::new(None, body, false, Some((inner.pool.clone(), pooled)), held, shared.sent()));
        }
    }
}

/// Joins the client side and the shard side of an upgraded socket (checklist 29): a fixed buffer each way; when one
/// side ends, the other ends; [`Front::stop`] ends both. The connection to the shard never goes back to the pool.
async fn join(client: OnUpgrade, shard: OnUpgrade, pooled: Pooled, held: Vec<Held>, mut stop: watch::Receiver<bool>) {
    let (client, shard) = match (client.await, shard.await) {
        (Ok(client), Ok(shard)) => (client, shard),
        (client, shard) => {
            tracing::debug!(client = client.is_ok(), shard = shard.is_ok(), "an upgrade did not complete");
            return;
        }
    };
    let (mut client_read, mut client_write) = tokio::io::split(TokioIo::new(client));
    let (mut shard_read, mut shard_write) = tokio::io::split(TokioIo::new(shard));
    tokio::select! {
        _ = tokio::io::copy(&mut client_read, &mut shard_write) => {}
        _ = tokio::io::copy(&mut shard_read, &mut client_write) => {}
        () = stopped(&mut stop) => {}
    }
    let _ = shard_write.shutdown().await;
    let _ = client_write.shutdown().await;
    drop((pooled, held));
}

/// Ends when `stop` is true (or its sender is gone).
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopped| *stopped).await;
}
