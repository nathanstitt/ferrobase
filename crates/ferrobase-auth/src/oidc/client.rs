//! The HTTPS client of the requests to a provider (spec 20.3): HTTPS only, no redirect, a time limit of 10 s on the
//! timer of the server (so a test moves it), and a body limit of 1 MiB. Plain HTTP is allowed only for the one origin
//! that the client was made with: the test provider of the tests.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use ferrobase_client_tls::{Alpn, Roots, ring_tls};
use ferrobase_sync::time::Timer;
use serde_json::Value;
use url::Url;

use super::{JwkSet, discovery::Metadata, github::GithubEndpoints, provider_failed};
use crate::{AuthError, AuthResult};

/// The time limit of one request to a provider, from the start to the last byte of the body.
pub const REQUEST_LIMIT: Duration = Duration::from_secs(10);

/// The most bytes of the body of an answer of a provider.
pub const BODY_LIMIT: usize = 1024 * 1024;

/// The `User-Agent` of each request to a provider.
const USER_AGENT: &str = "ferrobase";

/// A discovery document and when it was read (spec 20.3: kept 1 hour).
pub(crate) struct CachedMetadata {
    pub(crate) at: i64,
    pub(crate) metadata: Arc<Metadata>,
}

/// A key set, when it was read, and when it was last read again for an unknown `kid` (at most one time in 5 minutes).
pub(crate) struct CachedKeys {
    pub(crate) at: i64,
    pub(crate) refetched_at: Option<i64>,
    pub(crate) keys: Arc<JwkSet>,
}

/// The client of the provider requests, with the caches of the documents and the keys of each provider.
pub struct ProviderHttp {
    client: reqwest::Client,
    http_origin: Option<url::Origin>,
    timer: Arc<dyn Timer>,
    pub(crate) documents: Mutex<HashMap<String, CachedMetadata>>,
    pub(crate) keys: Mutex<HashMap<String, CachedKeys>>,
    /// One lock for each key set: one read of it at a time; the others wait and take its result (review 32, item 3).
    pub(crate) key_reads: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The endpoints of a `github` provider: the fixed ones of spec 20.1, except in the tests.
    github: GithubEndpoints,
}

impl std::fmt::Debug for ProviderHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderHttp").field("http_origin", &self.http_origin).finish_non_exhaustive()
    }
}

/// The text of the fault when the client cannot be made. It holds no text of the reqwest error.
const CLIENT_FAILED: &str = "the HTTPS client of the providers cannot be made";

impl ProviderHttp {
    /// A client whose time limit runs on `timer`. `http_origin` is the one origin that plain HTTP may reach: the test
    /// provider's, in tests; `None` in a server.
    ///
    /// # Errors
    ///
    /// `storage` when the TLS client cannot be made, or `http_origin` is not a URL.
    pub fn new(timer: Arc<dyn Timer>, http_origin: Option<&str>) -> AuthResult<ProviderHttp> {
        let failed = || {
            // The text of a reqwest error can name a URL or a path: only the static call site and this text go out.
            tracing::warn!(event = "provider_client_failed", "the HTTPS client of the providers cannot be made");
            AuthError::storage(CLIENT_FAILED)
        };
        let builder = reqwest::Client::builder()
            // A proxy of the environment would get each request of a provider and bypass the check of the URL.
            .no_proxy()
            // HTTP/1.1 only: the workspace turns on `http2` for push (1e-7 ruling 2).
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            // GitHub's API refuses a request with no User-Agent.
            .user_agent(USER_AGENT);
        let client = ring_tls(builder, &Roots::System, Alpn::Http1).map_err(|_| failed())?.build().map_err(|_| failed())?;
        let http_origin = match http_origin {
            Some(text) => Some(
                Url::parse(text).map_err(|_| AuthError::storage("the plain HTTP origin of the provider client is not a URL"))?.origin(),
            ),
            None => None,
        };
        Ok(ProviderHttp {
            client,
            http_origin,
            timer,
            documents: Mutex::default(),
            keys: Mutex::default(),
            key_reads: Mutex::default(),
            github: GithubEndpoints::default(),
        })
    }

    /// The tests: this client sends the requests of a `github` provider to `endpoints` (the test provider's).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_github(mut self, endpoints: GithubEndpoints) -> ProviderHttp {
        self.github = endpoints;
        self
    }

    /// The endpoints of a `github` provider.
    #[must_use]
    pub fn github(&self) -> &GithubEndpoints {
        &self.github
    }

    /// True when a request may go to `url`: HTTPS with a host, or plain HTTP of the one allowed origin.
    #[must_use]
    pub fn allows(&self, url: &Url) -> bool {
        let plain = url.username().is_empty() && url.password().is_none() && url.host_str().is_some();
        match url.scheme() {
            "https" => plain,
            "http" => plain && self.http_origin.as_ref().is_some_and(|origin| *origin == url.origin()),
            _ => false,
        }
    }

    /// `url` parsed and allowed by [`ProviderHttp::allows`].
    ///
    /// # Errors
    ///
    /// `provider_error` (the log names the URL).
    pub fn checked_url(&self, text: &str) -> AuthResult<Url> {
        let url = Url::parse(text).map_err(|error| provider_failed(format!("{text:?} is not a URL: {error}")))?;
        if !self.allows(&url) {
            return Err(provider_failed(format!("{url} is not an https URL: a request to a provider is HTTPS only")));
        }
        Ok(url)
    }

    /// GET of `url`: the body as JSON. No redirect is followed; a body of more than [`BODY_LIMIT`] bytes, an answer
    /// that is not 2xx, and no whole answer in [`REQUEST_LIMIT`] on the timer each fail.
    ///
    /// # Errors
    ///
    /// `provider_error` (the log has the detail).
    pub async fn get_json(&self, url: &str) -> AuthResult<Value> {
        let url = self.checked_url(url)?;
        let request = self.client.get(url.clone()).header(reqwest::header::ACCEPT, "application/json");
        self.json_of(request, &url).await
    }

    /// GET of `url` with the access token `token` as the bearer (a user-info call, such as GitHub's): the body as JSON,
    /// with the rules of [`ProviderHttp::get_json`]. The token is in no log line.
    ///
    /// # Errors
    ///
    /// `provider_error` (the log has the detail, never the token).
    pub async fn get_json_bearer(&self, url: &Url, token: &str) -> AuthResult<Value> {
        if !self.allows(url) {
            return Err(provider_failed(format!("{url} is not an https URL: a request to a provider is HTTPS only")));
        }
        let request = self.client.get(url.clone()).header(reqwest::header::ACCEPT, "application/json").bearer_auth(token);
        self.json_of(request, url).await
    }

    /// POST of the form `form` to `url` (a token request, RFC 6749 section 4.1.3): the body as JSON, with the rules of
    /// [`ProviderHttp::get_json`]. With `basic`, the client id and secret go in `Authorization: Basic`, each
    /// form-encoded first (RFC 6749 section 2.3.1).
    ///
    /// # Errors
    ///
    /// `provider_error` (the log has the detail, never the secret).
    pub async fn post_form(&self, url: &Url, form: &[(&str, &str)], basic: Option<(&str, &str)>) -> AuthResult<Value> {
        if !self.allows(url) {
            return Err(provider_failed(format!("{url} is not an https URL: a request to a provider is HTTPS only")));
        }
        let mut request = self.client.post(url.clone()).header(reqwest::header::ACCEPT, "application/json").form(form);
        if let Some((id, secret)) = basic {
            let encode = |text: &str| url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
            let secret = zeroize::Zeroizing::new(encode(secret));
            request = request.basic_auth(encode(id), Some(secret.as_str()));
        }
        self.json_of(request, url).await
    }

    /// Sends `request` to `url` within the time limit, and reads its body as JSON within the body limit.
    pub(crate) async fn json_of(&self, request: reqwest::RequestBuilder, url: &Url) -> AuthResult<Value> {
        let work = async {
            let mut response = request.send().await.map_err(|error| format!("no answer: {error}"))?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("the answer is {status}; a redirect is not followed"));
            }
            if response.content_length().is_some_and(|length| length > BODY_LIMIT as u64) {
                return Err(format!("the body is longer than {BODY_LIMIT} bytes"));
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|error| format!("the body broke off: {error}"))? {
                if body.len() + chunk.len() > BODY_LIMIT {
                    return Err(format!("the body is longer than {BODY_LIMIT} bytes"));
                }
                body.extend_from_slice(&chunk);
            }
            ferrobase_json::from_slice::<Value>(&body).map_err(|error| format!("the body is not JSON: {error}"))
        };
        // A relative wait of the timer (the ruling of the Task 2 review): a test moves it, and a change of the wall
        // clock does not stretch it.
        let limit = self.timer.sleep(REQUEST_LIMIT);
        let result = tokio::select! {
            biased;
            result = work => result,
            () = limit => Err(format!("no whole answer in {} s", REQUEST_LIMIT.as_secs())),
        };
        result.map_err(|detail| provider_failed(format!("{url}: {detail}")))
    }
}
