//! The npm registry client (plan 4g, rulings 13 and 14): the registries of one operation and their tokens, and the HTTP
//! client that reads packuments and tarballs from them.
//!
//! Each hop of a request (the first request and each redirect) has one rule: `https`, or `http` only on a loopback host
//! and only when the registry of the name is loopback. A hop that is not to the origin (scheme, host, port) of a
//! configured registry goes through the DNS guard of 3b (`ferrobase_js::EgressGuard`) with no open host: an address
//! that is not public is refused, so a registry or a package author cannot make the server probe its own network (also
//! not another port of a registry host). The token of each hop is chosen again by the URL of that hop, so a hop to
//! another host never carries the token of the first host.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "test-support")]
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_js::{EgressGuard, EgressLookupError, EgressRefused};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use ipnet::IpNet;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue, LOCATION};
use tokio::sync::Semaphore;
use url::{Host, Url};
use zeroize::Zeroizing;

use super::{NpmError, NpmName, clip, parse_scope};

/// The largest packument body, in bytes.
pub const MAX_PACKUMENT_BYTES: u64 = 64 * 1024 * 1024;

/// The most redirects that one request follows.
pub(crate) const MAX_REDIRECTS: usize = 5;
/// The packument fetches of one client that run at one time.
const PACKUMENT_PERMITS: usize = 8;
/// The tarball fetches of one client that run at one time: a tarball body is held whole (pre-flight F5).
const TARBALL_PERMITS: usize = 2;
/// The time limit of a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The time limit of one request, its body included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// The `Accept` header of a packument request: the abbreviated form, else the full one.
const PACKUMENT_ACCEPT: &str = "application/vnd.npm.install-v1+json; q=1.0, application/json; q=0.8";

/// The registries of one operation (rulings 13, 14). Its `Debug` text has the URLs, the scopes, and for each token only
/// its host (or `default`), never a token.
pub struct RegistrySettings {
    default: Url,
    scopes: BTreeMap<String, Url>,
    default_token: Option<Zeroizing<String>>,
    host_tokens: BTreeMap<String, Zeroizing<String>>,
    allow: Vec<IpNet>,
    max_tarball_bytes: u64,
    #[cfg(feature = "test-support")]
    test_hosts: Vec<(String, IpAddr)>,
}

impl std::fmt::Debug for RegistrySettings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let token_hosts: Vec<&str> =
            self.default_token.iter().map(|_| "default").chain(self.host_tokens.keys().map(String::as_str)).collect();
        formatter
            .debug_struct("RegistrySettings")
            .field("default", &self.default.as_str())
            .field("scopes", &self.scopes.iter().map(|(scope, url)| (scope.as_str(), url.as_str())).collect::<Vec<_>>())
            .field("token_hosts", &token_hosts)
            .field("allow", &self.allow)
            .field("max_tarball_bytes", &self.max_tarball_bytes)
            .finish_non_exhaustive()
    }
}

impl RegistrySettings {
    /// The settings with the default registry `default` (`packages.npmRegistry`), its token (`packages.npmToken`) and
    /// the tarball limit (`packages.maxUnpackedMb`, in bytes).
    ///
    /// # Errors
    /// `npm_registry_not_tls` (not https and not a loopback host), `npm_spec` (not a URL).
    pub fn new(default: &str, default_token: Option<Zeroizing<String>>, max_tarball_bytes: u64) -> Result<RegistrySettings, NpmError> {
        Ok(RegistrySettings {
            default: registry_url(default, "the default registry")?,
            scopes: BTreeMap::new(),
            default_token,
            host_tokens: BTreeMap::new(),
            allow: Vec::new(),
            max_tarball_bytes,
            #[cfg(feature = "test-support")]
            test_hosts: Vec::new(),
        })
    }

    /// Adds the registry of `@scope`.
    ///
    /// # Errors
    /// `npm_registry_not_tls`, `npm_spec`, `npm_name` (a bad scope), `invalid_config` (a scope given twice).
    pub fn with_scope(mut self, scope: &str, url: &str) -> Result<RegistrySettings, NpmError> {
        let scope = parse_scope(scope)?;
        let url = registry_url(url, &format!("the registry of {scope}"))?;
        if self.scopes.contains_key(&scope) {
            return Err(NpmError::new("invalid_config", format!("the scope {scope} is given twice in packages.npmScopes")));
        }
        self.scopes.insert(scope, url);
        Ok(self)
    }

    /// Adds the token of `host[:port]` (ruling 14's normalization: the host in lower case, an IPv6 host in brackets). An
    /// item with no port matches the default port of the URL's scheme; an item with a port matches that port only. An
    /// item with no port and an item of the same host with a default port (443, 80) are the same host.
    ///
    /// # Errors
    /// `invalid_config` (a host given twice, a host that is not a host).
    pub fn with_host_token(mut self, host: &str, token: Zeroizing<String>) -> Result<RegistrySettings, NpmError> {
        let Some((name, port)) = host_item(host) else {
            return Err(NpmError::new("invalid_config", format!("\"{}\" in packages.npmTokens is not a host or a host:port", clip(host))));
        };
        let key = host_key(&name, port);
        let twins: Vec<String> = match port {
            Some(port) if DEFAULT_PORTS.contains(&port) => vec![key.clone(), name.clone()],
            Some(_) => vec![key.clone()],
            None => std::iter::once(key.clone()).chain(DEFAULT_PORTS.iter().map(|port| host_key(&name, Some(*port)))).collect(),
        };
        if twins.iter().any(|twin| self.host_tokens.contains_key(twin)) {
            return Err(NpmError::new("invalid_config", format!("the host {} is given twice in packages.npmTokens", clip(&key))));
        }
        self.host_tokens.insert(key, token);
        Ok(self)
    }

    /// The `fetch.allowCidr` ranges of the guard (ruling 13).
    #[must_use]
    pub fn with_allow(mut self, allow: Vec<IpNet>) -> RegistrySettings {
        self.allow = allow;
        self
    }

    /// Host names that the guard answers with an address, with no lookup (the test map of `EgressGuard`). Feature
    /// `test-support`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_test_hosts(mut self, hosts: Vec<(String, IpAddr)>) -> RegistrySettings {
        self.test_hosts = hosts;
        self
    }

    /// The registry of `name`: its scope's, else the default.
    #[must_use]
    pub fn registry_of(&self, name: &NpmName) -> &Url {
        name.scope().and_then(|scope| self.scopes.get(scope)).unwrap_or(&self.default)
    }

    /// The token for a request to `url` (ruling 13); `None` when no token belongs to it.
    #[must_use]
    pub fn token_for(&self, url: &Url) -> Option<&Zeroizing<String>> {
        let host = url.host_str()?.to_ascii_lowercase();
        let port = url.port_or_known_default()?;
        if let Some(token) = self.host_tokens.get(&format!("{host}:{port}")) {
            return Some(token);
        }
        // An item with no port matches the default port of the URL's scheme (`url` drops a default port).
        if url.port().is_none()
            && let Some(token) = self.host_tokens.get(&host)
        {
            return Some(token);
        }
        if same_origin(url, &self.default) { self.default_token.as_ref() } else { None }
    }

    /// The URLs of the configured registries.
    fn registries(&self) -> impl Iterator<Item = &Url> {
        std::iter::once(&self.default).chain(self.scopes.values())
    }

    /// The hosts of the configured registries: the open hosts of the guard of the registry client.
    fn registry_hosts(&self) -> BTreeSet<String> {
        self.registries().filter_map(|url| url.host_str().map(str::to_ascii_lowercase)).collect()
    }

    /// True when `url` has the origin (scheme, host, port) of a configured registry.
    fn is_registry_origin(&self, url: &Url) -> bool {
        self.registries().any(|registry| same_origin(url, registry))
    }
}

/// `text` as a registry URL that ends with `/`.
fn registry_url(text: &str, what: &str) -> Result<Url, NpmError> {
    let not_url = || NpmError::new("npm_spec", format!("{what} is not a URL with a host, and no user, query or fragment"));
    let mut url = Url::parse(text).map_err(|_| not_url())?;
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(not_url());
    }
    let tls = url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url));
    if !tls {
        return Err(NpmError::new(
            "npm_registry_not_tls",
            format!("{what} must use https, or http on a loopback host (127.0.0.1, [::1], localhost)"),
        ));
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

/// True when the host of `url` is a loopback host.
pub(crate) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// The lower-case host (an IPv6 host in brackets) and the explicit port of a `packages.npmTokens` item. `None` when
/// `item` is not `host[:port]`.
pub(crate) fn host_item(item: &str) -> Option<(String, Option<u16>)> {
    if item.is_empty() || item.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '@' | '?' | '#')) {
        return None;
    }
    // A scheme with no default port, so that an explicit `:443` or `:80` stays.
    let url = Url::parse(&format!("ferrobase-host://{item}/")).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some((host, url.port()))
}

/// The key of `host_tokens`: `host` for an item with no port, else `host:port`.
pub(crate) fn host_key(host: &str, port: Option<u16>) -> String {
    match port {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

/// The default ports of the schemes of a request: an item with no port matches each of them.
const DEFAULT_PORTS: [u16; 2] = [443, 80];

/// The one key of a host of `packages.npmTokens` (ruling 14): the host in lower case, an IPv6 host in brackets, and a
/// default port (443, 80) dropped, so `h` and `h:443` are one host. `None` when `item` is not a `host[:port]`. The secret
/// store and the settings both compare hosts by this key.
#[must_use]
pub fn host_token_key(item: &str) -> Option<String> {
    let (host, port) = host_item(item.trim())?;
    Some(host_key(&host, port.filter(|port| !DEFAULT_PORTS.contains(port))))
}

/// True when `a` and `b` have the same scheme, the same host (in lower case) and the same port.
pub(crate) fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str().map(str::to_ascii_lowercase) == b.host_str().map(str::to_ascii_lowercase)
        && a.port_or_known_default() == b.port_or_known_default()
}

/// A failed fetch: the code (ruling 13) and a message with no token, no body and no query.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct FetchError {
    /// The public code, for example `npm_not_found`.
    pub code: &'static str,
    /// The text for the operator.
    pub message: String,
}

impl FetchError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> FetchError {
        FetchError { code, message: message.into() }
    }
}

/// Where metadata and tarballs come from.
pub trait Registry: Send + Sync {
    /// The packument bytes of `name` (at most `MAX_PACKUMENT_BYTES`).
    fn packument<'a>(&'a self, name: &'a NpmName) -> BoxFuture<'a, Result<Vec<u8>, FetchError>>;
    /// The tarball bytes of `name` at `url` (at most the tarball limit). The name gives the tarball rule (pre-flight F8).
    fn tarball<'a>(&'a self, name: &'a NpmName, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, FetchError>>;
}

/// What a request reads, for its limit and its messages.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Packument,
    Tarball,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Packument => "packument",
            Kind::Tarball => "tarball",
        }
    }
}

/// The HTTP registry (ruling 13): 8 packument permits, 2 tarball permits (per instance).
///
/// It has two clients. The resolver does not see a port, so the client whose guard opens the registry hosts is used only
/// for a hop to the origin (scheme, host, port) of a configured registry; each other hop (a tarball host, a redirect, a
/// registry host on another port) uses the client whose guard opens no host.
pub struct HttpRegistry {
    /// The client of every hop that is not a registry origin: no open host.
    client: reqwest::Client,
    /// The client of the registry origins: the registry hosts are open.
    registry_client: reqwest::Client,
    settings: RegistrySettings,
    guard: EgressGuard,
    packument_permits: Semaphore,
    /// Shared with the archive fetches of git ([`HttpRegistry::tarball_permits`]).
    tarball_permits: Arc<Semaphore>,
}

impl std::fmt::Debug for HttpRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("HttpRegistry").field("settings", &self.settings).finish_non_exhaustive()
    }
}

impl HttpRegistry {
    /// The clients of `settings`. Each reads no proxy from the environment, speaks HTTP/1.1 only, follows no redirect
    /// of its own (each hop is checked here), and resolves names through a DNS guard.
    ///
    /// # Errors
    /// `npm_fetch_failed` when a client does not start.
    pub fn new(settings: RegistrySettings) -> Result<HttpRegistry, NpmError> {
        let guard = EgressGuard::new(settings.allow.clone(), BTreeSet::new());
        let registry_guard = EgressGuard::new(settings.allow.clone(), settings.registry_hosts());
        #[cfg(feature = "test-support")]
        let (guard, registry_guard) =
            (guard.with_hosts(settings.test_hosts.clone()), registry_guard.with_hosts(settings.test_hosts.clone()));
        // `usize::MAX` is the default of reqwest: the registry client keeps its idle connections.
        let client = http_client("npm", guard.clone(), "npm_fetch_failed", usize::MAX)?;
        let registry_client = http_client("npm", registry_guard, "npm_fetch_failed", usize::MAX)?;
        Ok(HttpRegistry {
            client,
            registry_client,
            settings,
            guard,
            packument_permits: Semaphore::new(PACKUMENT_PERMITS),
            tarball_permits: Arc::new(Semaphore::new(TARBALL_PERMITS)),
        })
    }

    /// The permits of the tarball fetches. The archive fetches of git take the same permits, so that at most two whole
    /// bodies are held at one time.
    #[must_use]
    pub fn tarball_permits(&self) -> Arc<Semaphore> {
        self.tarball_permits.clone()
    }

    /// The hop rule of ruling 13 for a request of `name` to `url`, with the guard. Feature `test-support`.
    ///
    /// # Errors
    /// `npm_tarball_url`, `npm_fetch_failed`.
    #[cfg(feature = "test-support")]
    pub async fn check_hop_for_tests(&self, name: &NpmName, url: &str) -> Result<(), FetchError> {
        let parsed = Url::parse(url)
            .map_err(|_| FetchError::new("npm_tarball_url", format!("a URL of {name} is not a URL", name = name.as_str())))?;
        self.check_hop(name, &parsed).await
    }

    /// The hop rule of ruling 13 for a request of `name` to `url`: the scheme and the guard.
    pub(crate) async fn check_hop(&self, name: &NpmName, url: &Url) -> Result<(), FetchError> {
        let what = format!("a URL of {}", name.as_str());
        let host = url.host();
        let tls = match url.scheme() {
            "https" => true,
            "http" => is_loopback(url) && is_loopback(self.settings.registry_of(name)),
            _ => false,
        };
        if host.is_none() || !tls || !url.username().is_empty() || url.password().is_some() {
            return Err(FetchError::new(
                "npm_tarball_url",
                format!(
                    "{what} on {} is refused: it must use https, or http on a loopback host when the registry of the package is loopback, with no user",
                    host_of(url)
                ),
            ));
        }
        // A configured registry origin may be on a private network; `fetch` sends it through the registry client.
        if self.settings.is_registry_origin(url) {
            return Ok(());
        }
        let host_text = url.host_str().unwrap_or_default();
        // The resolver does not see an IP literal: it is checked here (fact F49 of 3b).
        let literal = match host {
            Some(Host::Ipv4(ip)) => Some(std::net::IpAddr::V4(ip)),
            Some(Host::Ipv6(ip)) => Some(std::net::IpAddr::V6(ip)),
            Some(Host::Domain(_)) | None => None,
        };
        match literal {
            Some(ip) if !self.guard.allows(host_text, ip) => {
                Err(FetchError::new("npm_fetch_failed", format!("{what}: the address of {} is not public", clip(host_text))))
            }
            Some(_) => Ok(()),
            None => self.guard.lookup(host_text).await.map(|_| ()).map_err(|error| lookup_refusal(&what, &error)),
        }
    }

    /// The client of a hop to `url`: the registry client only for a registry origin.
    fn client_for(&self, url: &Url) -> &reqwest::Client {
        if self.settings.is_registry_origin(url) { &self.registry_client } else { &self.client }
    }

    /// Reads `start` and its redirects for `name`, each hop checked and with its own token.
    async fn fetch(&self, name: &NpmName, start: Url, limit: u64, kind: Kind) -> Result<Vec<u8>, FetchError> {
        let what = format!("the {} of {}", kind.label(), name.as_str());
        let mut url = start;
        let mut redirects = 0;
        loop {
            self.check_hop(name, &url).await?;
            let mut request = self.client_for(&url).get(url.clone());
            if kind == Kind::Packument {
                request = request.header(ACCEPT, PACKUMENT_ACCEPT);
            }
            if let Some(token) = self.settings.token_for(&url) {
                let text = Zeroizing::new(format!("Bearer {}", token.as_str()));
                let Ok(mut value) = HeaderValue::from_str(&text) else {
                    return Err(FetchError::new("npm_auth", format!("{what}: the token of {} is not a valid header value", host_of(&url))));
                };
                value.set_sensitive(true);
                request = request.header(AUTHORIZATION, value);
            }
            let response = request.send().await.map_err(|error| transport("npm_fetch_failed", &what, &error))?;
            let status = response.status();
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                if redirects == MAX_REDIRECTS {
                    return Err(FetchError::new("npm_fetch_failed", format!("{what}: too many redirects (more than {MAX_REDIRECTS})")));
                }
                let location = response.headers().get(LOCATION).and_then(|value| value.to_str().ok());
                let Some(next) = location.and_then(|location| url.join(location).ok()) else {
                    return Err(FetchError::new("npm_fetch_failed", format!("{what}: a redirect with no valid Location")));
                };
                url = next;
                redirects += 1;
                continue;
            }
            return match status.as_u16() {
                200..=299 => {
                    let body = read_body(response, limit, &what, "npm_fetch_failed", "npm_too_large").await?;
                    tracing::debug!(name = name.as_str(), kind = kind.label(), bytes = body.len(), "npm_fetch");
                    Ok(body)
                }
                404 => Err(FetchError::new("npm_not_found", format!("{what}: the registry has no such package or file (404)"))),
                401 | 403 => Err(FetchError::new(
                    "npm_auth",
                    format!(
                        "{what}: the registry refused the request ({}); check packages.npmToken and packages.npmTokens",
                        status.as_u16()
                    ),
                )),
                other => Err(FetchError::new("npm_fetch_failed", format!("{what}: the registry answered {other}"))),
            };
        }
    }
}

/// The host of `url` with its port, for a message (never the path or the query).
fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    match url.port() {
        Some(port) => clip(&format!("{host}:{port}")),
        None => clip(host),
    }
}

/// The `npm` or `git` client with `guard` as its resolver that keeps at most `max_idle` idle connections of a host;
/// `code` is the code of its error.
pub(crate) fn http_client(name: &str, guard: EgressGuard, code: &'static str, max_idle: usize) -> Result<reqwest::Client, NpmError> {
    let builder = reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(max_idle)
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .dns_resolver(std::sync::Arc::new(guard));
    let failed = |error: &dyn std::fmt::Display| NpmError::new(code, format!("the {name} HTTP client did not start: {error}"));
    ferrobase_client_tls::ring_tls(builder, &ferrobase_client_tls::Roots::System, ferrobase_client_tls::Alpn::Http1)
        .map_err(|error| failed(&error))?
        .build()
        .map_err(|error| failed(&error))
}

/// The error of a request that did not get an answer: a reason with no URL. A refusal of the guard in the client's
/// resolver (an address that turned private after `check_hop`) names the host. `code` is the code of the error.
pub(crate) fn transport(code: &'static str, what: &str, error: &reqwest::Error) -> FetchError {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = source {
        if let Some(refused) = cause.downcast_ref::<EgressRefused>() {
            return FetchError::new(code, format!("{what}: the address of {} is not public", clip(refused.host())));
        }
        source = cause.source();
    }
    let reason = if error.is_timeout() {
        "the request timed out"
    } else if error.is_connect() {
        "the connection failed"
    } else {
        "the transfer failed"
    };
    FetchError::new(code, format!("{what}: {reason}"))
}

/// The body of `response`, read as a stream: more than `limit` bytes is `too_large`, a failed transfer is `failed`.
pub(crate) async fn read_body(
    response: reqwest::Response,
    limit: u64,
    what: &str,
    failed: &'static str,
    too_large: &'static str,
) -> Result<Vec<u8>, FetchError> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| transport(failed, what, &error))?;
        if append_capped(&mut body, &chunk, limit).is_err() {
            return Err(FetchError::new(too_large, format!("{what}: the body is larger than {limit} bytes")));
        }
    }
    Ok(body)
}

/// Appends `chunk` to `body`; `Err` when the result would be more than `limit` bytes. The capacity grows by doubling, but
/// never past `limit`.
fn append_capped(body: &mut Vec<u8>, chunk: &[u8], limit: u64) -> Result<(), ()> {
    let needed = (body.len() as u64).saturating_add(chunk.len() as u64);
    if needed > limit {
        return Err(());
    }
    if needed > body.capacity() as u64 {
        let target = needed.max((body.capacity() as u64).saturating_mul(2)).min(limit);
        // `target` is at most `limit`, and `needed <= target`, so it fits in `usize` (it is at least `body.len()`).
        let extra = usize::try_from(target).unwrap_or(usize::MAX).saturating_sub(body.len());
        body.reserve_exact(extra);
    }
    body.extend_from_slice(chunk);
    Ok(())
}

impl Registry for HttpRegistry {
    fn packument<'a>(&'a self, name: &'a NpmName) -> BoxFuture<'a, Result<Vec<u8>, FetchError>> {
        Box::pin(async move {
            let _permit =
                self.packument_permits.acquire().await.map_err(|_| FetchError::new("npm_fetch_failed", "the npm client is closed"))?;
            let text = format!("{}{}", self.settings.registry_of(name), name.url_part());
            let url = Url::parse(&text)
                .map_err(|_| FetchError::new("npm_fetch_failed", format!("the packument URL of {} is not valid", name.as_str())))?;
            self.fetch(name, url, MAX_PACKUMENT_BYTES, Kind::Packument).await
        })
    }

    fn tarball<'a>(&'a self, name: &'a NpmName, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, FetchError>> {
        Box::pin(async move {
            let _permit =
                self.tarball_permits.acquire().await.map_err(|_| FetchError::new("npm_fetch_failed", "the npm client is closed"))?;
            let url = Url::parse(url)
                .map_err(|_| FetchError::new("npm_tarball_url", format!("the tarball URL of {} is not a URL", name.as_str())))?;
            self.fetch(name, url, self.settings.max_tarball_bytes, Kind::Tarball).await
        })
    }
}

/// The message of a refused lookup.
fn lookup_refusal(what: &str, error: &EgressLookupError) -> FetchError {
    FetchError::new("npm_fetch_failed", format!("{what}: {}", clip(&error.to_string())))
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;

    /// A refusal of the client's resolver (a host that turned private after `check_hop`, DNS rebinding) says "not
    /// public". The resolver refuses before any connection.
    #[tokio::test]
    async fn a_refusal_of_the_resolver_says_not_public() {
        let private: IpAddr = "10.0.0.1".parse().unwrap();
        let settings = RegistrySettings::new("https://registry.example.test/", None, 1)
            .unwrap()
            .with_test_hosts(vec![("private.example.test".to_string(), private)]);
        let registry = HttpRegistry::new(settings).unwrap();
        let error = registry.client.get("https://private.example.test/x.tgz").send().await.unwrap_err();
        let refusal = transport("npm_fetch_failed", "the tarball of x", &error);
        assert_eq!(refusal.code, "npm_fetch_failed");
        assert!(refusal.message.contains("private.example.test is not public"), "{refusal}");
    }

    /// A body never reserves more than its limit.
    #[test]
    fn a_body_reserves_at_most_the_limit() {
        let mut body = Vec::new();
        for _ in 0..3 {
            assert!(append_capped(&mut body, &[7; 300], 1000).is_ok());
        }
        assert!(body.capacity() <= 1000, "{}", body.capacity());
        assert!(append_capped(&mut body, &[7; 100], 1000).is_ok());
        assert_eq!(body.len(), 1000);
        assert!(body.capacity() <= 1000, "{}", body.capacity());
        assert!(append_capped(&mut body, &[7; 1], 1000).is_err());
    }
}
