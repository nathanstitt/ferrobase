//! The HTTP fetcher of git: the ref advertisement and the archive of one commit of a repo, through the TLS and the DNS
//! guard of the npm client (`registry.rs`). **\[hard\]**
//!
//! Each hop (the first request and each redirect, at most 5) has one rule: `https`, or `http` only to a loopback origin
//! that `packages.gitHosts` names (else `git_not_tls`), and no user. A trusted hop to an origin of `packages.gitHosts`
//! goes through the client whose guard opens those hosts; every other hop goes through the client whose guard opens no
//! host, so an address that is not public is refused. An untrusted fetch (a git edge below a registry package, R6)
//! never reaches a host of `packages.gitHosts` (on no port) and never sends a token. Its client has a guard with no
//! `fetch.allowCidr` range: that setting is no consent for a registry package. Its refusal of such a host or of an
//! address that is not public is `git_host_unknown`. A hop host with an empty label or a `.` at the end is refused
//! before each origin compare. The token of each hop is chosen again by the URL of that hop
//! (`GitRepo::token_for_hop`).
//!
//! No error and no log line holds a hop URL, a query or a header value: a redirect URL can hold a signed query.

use std::sync::Arc;

use ferrobase_js::{EgressGuard, EgressLookupError, EgressRefused};
use futures_util::future::BoxFuture;
use reqwest::header::{CONTENT_TYPE, HeaderValue, LOCATION, USER_AGENT};
use tokio::sync::Semaphore;
use url::{Host, Url};

use super::super::NpmError;
use super::super::registry::{FetchError, MAX_REDIRECTS, http_client, is_loopback, read_body, transport};
use super::forge::auth_header;
use super::{Advertisement, GitRepo, GitRequest, GitSettings, MAX_REFS_BYTES, Sha40, Trust, parse_advertisement};

/// The refs fetches of one forge client that run at one time.
const REFS_PERMITS: usize = 4;
/// The `User-Agent` of each request: the API of GitHub refuses a request with none.
const AGENT: HeaderValue = HeaderValue::from_static("ferrobase-git");

/// Where the refs and the archives of git repos come from.
pub trait Forge: Send + Sync {
    /// The ref advertisement of `repo`.
    fn refs<'a>(&'a self, repo: &'a GitRepo, trust: Trust) -> BoxFuture<'a, Result<Advertisement, FetchError>>;
    /// The archive bytes of the commit `sha` of `repo` (at most `packages.maxUnpackedMb`).
    fn archive<'a>(&'a self, repo: &'a GitRepo, sha: &'a Sha40, trust: Trust) -> BoxFuture<'a, Result<Vec<u8>, FetchError>>;
}

/// The HTTP forge: 4 refs permits of its own; the archives take the tarball permits of the npm client.
pub struct HttpForge {
    /// The client of every hop that is not a trusted hop to an origin of `packages.gitHosts`: no open host.
    client: reqwest::Client,
    /// The client of the trusted hops to an origin of `packages.gitHosts`: those hosts are open.
    open_client: reqwest::Client,
    /// The client of the untrusted hops: no open host and no `fetch.allowCidr` range (R6: that setting is no consent
    /// for a registry package).
    untrusted_client: reqwest::Client,
    settings: GitSettings,
    guard: EgressGuard,
    untrusted_guard: EgressGuard,
    refs_permits: Semaphore,
    archive_permits: Arc<Semaphore>,
}

impl std::fmt::Debug for HttpForge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("HttpForge").field("settings", &self.settings).finish_non_exhaustive()
    }
}

impl HttpForge {
    /// The clients of `settings`; `archive_permits` are the tarball permits of the npm client
    /// ([`super::super::HttpRegistry::tarball_permits`]). Each client reads no proxy from the environment, speaks
    /// HTTP/1.1 only, follows no redirect of its own (each hop is checked here), and resolves names through a DNS guard.
    ///
    /// # Errors
    /// `git_fetch_failed` when a client does not start.
    pub fn new(settings: GitSettings, archive_permits: Arc<Semaphore>) -> Result<HttpForge, NpmError> {
        let guard = EgressGuard::new(settings.allow().to_vec(), std::collections::BTreeSet::new());
        let open_guard = EgressGuard::new(settings.allow().to_vec(), settings.open_hosts());
        let untrusted_guard = EgressGuard::new(Vec::new(), std::collections::BTreeSet::new());
        #[cfg(feature = "test-support")]
        let (guard, open_guard, untrusted_guard) = (
            guard.with_hosts(settings.test_hosts().to_vec()),
            open_guard.with_hosts(settings.test_hosts().to_vec()),
            untrusted_guard.with_hosts(settings.test_hosts().to_vec()),
        );
        // No idle connection: no descriptor stays open past a fetch.
        Ok(HttpForge {
            client: http_client("git", guard.clone(), "git_fetch_failed", 0)?,
            open_client: http_client("git", open_guard, "git_fetch_failed", 0)?,
            untrusted_client: http_client("git", untrusted_guard.clone(), "git_fetch_failed", 0)?,
            settings,
            guard,
            untrusted_guard,
            refs_permits: Semaphore::new(REFS_PERMITS),
            archive_permits,
        })
    }

    /// The settings.
    #[must_use]
    pub fn settings(&self) -> &GitSettings {
        &self.settings
    }

    /// The refs permits that no fetch holds now. Feature `test-support`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn refs_permits_available(&self) -> usize {
        self.refs_permits.available_permits()
    }

    /// The hop rule for a fetch of `repo` to `url`. `Ok(true)`: the hop uses the open client.
    async fn check_hop(&self, repo: &GitRepo, url: &Url, trust: Trust, what: &str) -> Result<bool, FetchError> {
        // `h.` is the host `h` in DNS, but no origin compare sees that: such a host is refused before each compare.
        if let Some(Host::Domain(domain)) = url.host()
            && domain.split('.').any(str::is_empty)
        {
            let code = if trust == Trust::Trusted { "git_fetch_failed" } else { "git_host_unknown" };
            return Err(FetchError::new(code, format!("{what}: a hop host with an empty label or a '.' at the end is refused")));
        }
        let open = repo.is_open_origin(&self.settings, url);
        let tls = match url.scheme() {
            "https" => true,
            "http" => open && is_loopback(url),
            _ => false,
        };
        if !tls {
            return Err(FetchError::new(
                "git_not_tls",
                format!("{what}: a hop must use https, or http to a loopback host of packages.gitHosts"),
            ));
        }
        if url.host().is_none() {
            return Err(FetchError::new("git_fetch_failed", format!("{what}: a hop with no host is refused")));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(FetchError::new("git_url_credentials", format!("{what}: a hop with a user or a password is refused")));
        }
        let host = url.host_str().unwrap_or_default();
        // R6/D7: a host of `packages.gitHosts` is never reached by an untrusted fetch, on no port and also when
        // `fetch.allowCidr` covers its address.
        if trust == Trust::Untrusted && (open || self.settings.open_hosts().contains(host)) {
            return Err(not_public(trust, what));
        }
        if open {
            return Ok(true);
        }
        let not_public = || not_public(trust, what);
        // The guard of the client of the hop: an untrusted hop has no `fetch.allowCidr` range.
        let guard = if trust == Trust::Trusted { &self.guard } else { &self.untrusted_guard };
        // The resolver does not see an IP literal: it is checked here.
        let literal = match url.host() {
            Some(Host::Ipv4(ip)) => Some(std::net::IpAddr::V4(ip)),
            Some(Host::Ipv6(ip)) => Some(std::net::IpAddr::V6(ip)),
            Some(Host::Domain(_)) | None => None,
        };
        match literal {
            Some(ip) if guard.allows(host, ip) => Ok(false),
            Some(_) => Err(not_public()),
            None => match guard.lookup(host).await {
                Ok(_) => Ok(false),
                Err(EgressLookupError::NotPublic(_)) => Err(not_public()),
                Err(EgressLookupError::Lookup { .. }) => {
                    Err(FetchError::new("git_fetch_failed", format!("{what}: a host of the fetch was not found")))
                }
            },
        }
    }

    /// Reads `start` and its redirects for `repo`, each hop checked and with its own token. Gives the body and its
    /// content type.
    async fn fetch(
        &self,
        repo: &GitRepo,
        start: Url,
        request: GitRequest,
        trust: Trust,
        limit: u64,
    ) -> Result<(Vec<u8>, Option<String>), FetchError> {
        let kind = match request {
            GitRequest::Refs => "refs",
            GitRequest::Archive => "archive",
        };
        let label = repo.label();
        let what = format!("the {kind} of {label}");
        let mut url = start;
        let mut redirects = 0;
        loop {
            let open = self.check_hop(repo, &url, trust, &what).await?;
            let client = match (open, trust) {
                (true, _) => &self.open_client,
                (false, Trust::Trusted) => &self.client,
                (false, Trust::Untrusted) => &self.untrusted_client,
            };
            // No `Git-Protocol` header: the advertisement is of protocol v0.
            let mut builder = client.get(url.clone()).header(USER_AGENT, AGENT);
            if let Some(token) = repo.token_for_hop(&self.settings, &url, trust) {
                let (name, value) = auth_header(repo.kind(), request, token)
                    .map_err(|error| FetchError::new(error.code, format!("{what}: {}", error.message)))?;
                builder = builder.header(name, value);
            }
            let response = builder.send().await.map_err(|error| git_transport(trust, &what, &error))?;
            let status = response.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if redirects == MAX_REDIRECTS {
                    return Err(FetchError::new("git_fetch_failed", format!("{what}: too many redirects (more than {MAX_REDIRECTS})")));
                }
                let location = response.headers().get(LOCATION).and_then(|value| value.to_str().ok());
                let Some(next) = location.and_then(|location| url.join(location).ok()) else {
                    return Err(FetchError::new("git_fetch_failed", format!("{what}: a redirect with no valid Location")));
                };
                url = next;
                redirects += 1;
                continue;
            }
            return match status {
                200..=299 => {
                    let content_type = response.headers().get(CONTENT_TYPE).and_then(|value| value.to_str().ok()).map(str::to_owned);
                    let body = read_body(response, limit, &what, "git_fetch_failed", "git_too_large").await?;
                    tracing::debug!(repo = label.as_str(), kind, bytes = body.len(), "git_fetch");
                    Ok((body, content_type))
                }
                401 | 403 => {
                    Err(FetchError::new("git_auth", format!("{what}: the forge refused the request ({status}); check packages.gitTokens")))
                }
                404 => Err(FetchError::new(
                    "git_not_found",
                    format!("{what}: no such repo or commit, or it is private: set packages.gitTokens"),
                )),
                other => Err(FetchError::new("git_fetch_failed", format!("{what}: the forge answered {other}"))),
            };
        }
    }
}

/// The refusal of an address that is not public. It names no hop host: a hop can be a redirect host. An untrusted fetch
/// gets the code and the text of R6.
fn not_public(trust: Trust, what: &str) -> FetchError {
    match trust {
        Trust::Untrusted => {
            FetchError::new("git_host_unknown", format!("{what}: a git dependency of a registry package may not reach a private host"))
        }
        Trust::Trusted => FetchError::new("git_fetch_failed", format!("{what}: an address of the fetch is not public")),
    }
}

/// The error of a request that did not get an answer. A refusal of the client's resolver (an address that turned
/// private after `check_hop`) is [`not_public`]; each other error is a reason with no URL and no host.
fn git_transport(trust: Trust, what: &str, error: &reqwest::Error) -> FetchError {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = source {
        if cause.is::<EgressRefused>() {
            return not_public(trust, what);
        }
        source = cause.source();
    }
    transport("git_fetch_failed", what, error)
}

/// The client is closed: its permits are gone.
fn closed() -> FetchError {
    FetchError::new("git_fetch_failed", "the git client is closed")
}

impl Forge for HttpForge {
    fn refs<'a>(&'a self, repo: &'a GitRepo, trust: Trust) -> BoxFuture<'a, Result<Advertisement, FetchError>> {
        Box::pin(async move {
            let _permit = self.refs_permits.acquire().await.map_err(|_| closed())?;
            let (body, content_type) = self.fetch(repo, repo.refs_url(), GitRequest::Refs, trust, MAX_REFS_BYTES).await?;
            parse_advertisement(&body, content_type.as_deref())
                .map_err(|error| FetchError::new(error.code, format!("the refs of {}: {}", repo.label(), error.message)))
        })
    }

    fn archive<'a>(&'a self, repo: &'a GitRepo, sha: &'a Sha40, trust: Trust) -> BoxFuture<'a, Result<Vec<u8>, FetchError>> {
        Box::pin(async move {
            let _permit = self.archive_permits.acquire().await.map_err(|_| closed())?;
            // The archive URL of a request with a token is another one on `github.com` (its API).
            let with_token = repo.token_for_hop(&self.settings, &repo.archive_url(sha, true), trust).is_some();
            let start = repo.archive_url(sha, with_token);
            let (body, _) = self.fetch(repo, start, GitRequest::Archive, trust, self.settings.max_archive_bytes()).await?;
            Ok(body)
        })
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;

    /// A refusal of the client's resolver (a host that turned private after `check_hop`, DNS rebinding) names no hop
    /// host, and an untrusted fetch gets the code and the text of R6. The resolver refuses before any connection.
    #[tokio::test]
    async fn a_refusal_of_the_resolver_names_no_hop_host() {
        let private: std::net::IpAddr = "10.0.0.1".parse().unwrap();
        let settings = GitSettings::new(1).with_test_hosts(vec![("rebind.example.test".to_string(), private)]);
        let forge = HttpForge::new(settings, Arc::new(Semaphore::new(1))).unwrap();
        let error = forge.client.get("https://rebind.example.test/codeload/x").send().await.unwrap_err();
        let what = "the archive of git.example/acme/crm";
        let trusted = git_transport(Trust::Trusted, what, &error);
        assert_eq!(trusted.code, "git_fetch_failed");
        assert_eq!(trusted.message, format!("{what}: an address of the fetch is not public"));
        let untrusted = git_transport(Trust::Untrusted, what, &error);
        assert_eq!(untrusted.code, "git_host_unknown");
        assert_eq!(untrusted.message, format!("{what}: a git dependency of a registry package may not reach a private host"));
    }

    /// R6 on each hop (a redirect hop is checked by this rule, as the first one): an untrusted fetch reaches no host of
    /// `packages.gitHosts` (spelt with a `.` at the end, or on any port) and no address that only `fetch.allowCidr`
    /// opens. A host with an empty label is refused for each fetch. No hop of this test sends a request.
    #[tokio::test]
    async fn an_untrusted_hop_reaches_no_git_host_and_no_allowed_range() {
        let private: std::net::IpAddr = "10.0.0.1".parse().unwrap();
        let other: std::net::IpAddr = "10.0.0.2".parse().unwrap();
        let hosts = vec![("git.test".to_string(), private), ("git.test.".to_string(), private), ("other.test".to_string(), other)];
        let settings = GitSettings::new(1)
            .with_host("git.test:8443", "gitea")
            .unwrap()
            .with_allow(vec!["10.0.0.0/8".parse().unwrap()])
            .with_test_hosts(hosts);
        let forge = HttpForge::new(settings, Arc::new(Semaphore::new(1))).unwrap();
        let spec = super::super::GitSpec::parse_top("git+https://git.test:8443/acme/crm").unwrap().unwrap();
        let repo = GitRepo::of_spec(&spec, forge.settings()).unwrap();
        let what = "the archive of git.test:8443/acme/crm";
        let hop = |to: &str, trust: Trust| {
            let url = Url::parse(to).unwrap();
            let forge = &forge;
            let repo = &repo;
            async move { forge.check_hop(repo, &url, trust, what).await.map_err(|error| (error.code, error.message)) }
        };
        let untrusted = Err(("git_host_unknown", format!("{what}: a git dependency of a registry package may not reach a private host")));
        for to in [
            "https://git.test:8443/x",
            "https://GIT.test:8443/x",
            "https://git.test:9443/x",
            "https://git.test/x",
            "https://other.test/x",
            "https://10.0.0.3/x",
        ] {
            assert_eq!(hop(to, Trust::Untrusted).await, untrusted, "{to}");
        }
        assert_eq!(hop("https://git.test:8443/x", Trust::Trusted).await, Ok(true));
        assert_eq!(hop("https://other.test/x", Trust::Trusted).await, Ok(false));
        assert_eq!(hop("https://10.0.0.3/x", Trust::Trusted).await, Ok(false));
        let empty_label = |trust| {
            let code = if trust == Trust::Trusted { "git_fetch_failed" } else { "git_host_unknown" };
            Err((code, format!("{what}: a hop host with an empty label or a '.' at the end is refused")))
        };
        for to in ["https://git.test.:8443/x", "https://GIT.test.:8443/x", "https://git..test/x", "https://other.test./x"] {
            for trust in [Trust::Trusted, Trust::Untrusted] {
                assert_eq!(hop(to, trust).await, empty_label(trust), "{to} {trust:?}");
            }
        }
    }
}
