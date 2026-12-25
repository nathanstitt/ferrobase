//! The TLS of the web front of the router (plan 9-3, rulings 3 to 8): [`RouterTls`] starts the TLS service of the core
//! (`ferrobase_tls::service::Tls`) over the router's [`RouterCertStore`], gives the server config of the front, keeps
//! the names of ruling 4, and serves `router.tls.httpBind`.
//!
//! - `files`: one pair of files that the operator renews, a `*.<base>` wildcard and the apex. The service has the
//!   static names `<base>` and `x.<base>`, so its start check refuses a pair that does not cover both (`NotNamed`). The
//!   resolver of the core serves exact names only, so [`FrontResolver`] maps the server name of a hello: `<base>` and
//!   `www.<base>` get the certificate of `<base>`, a name of one label below `<base>` gets the one of `x.<base>`, and no
//!   other name gets one. The files are read with the rules of the core ([`file_source`]) and again each 5 minutes.
//! - `acme`: one certificate for each name (no wildcard, no DNS-01). `<base>` and `www.<base>` are static names (the
//!   first is the certificate of a hello with no server name); the router asks for `<slug>.<base>` of each org that is
//!   `active` or `suspended` and not hidden, and for `router.mail.mxHostname`, with the one owner [`OWNER`]. The service
//!   orders only for names that it was asked for: a hello for another name starts no order (checklist 13).
//!
//! The names change at the start ([`RouterTls::start`]), at the move of an org to `active`, at a hide or an unhide and
//! at its purge ([`TlsHooks`]). If the TLS service refuses the name of a new org, the create keeps the org `active`
//! with no certificate (its hello fails: fail-closed) and writes one `error` line; the next router start asks for the
//! name again. There is no admin op for this: restart the router.
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    body::Body,
    extract::{Request, State},
    response::Response,
};
use ferrobase_config::{FileRule, MAX_CONFIG_BYTES, read_checked_file};
use ferrobase_data::Clock;
use ferrobase_tls::{
    TlsError,
    acme::{AcmeConfig, Challenges},
    acme_http::{OwnedClient, Roots},
    conn_cap::{CappedListener, ConnCap, MAX_PER_PEER, PORT_80_MAX_OPEN},
    linger::Linger,
    listener::{ListenerLimits, TlsListener},
    public_serve::Limits,
    resolver::{ACME_TLS_ALPN, CertResolver},
    service::{FileSource, Mode, Tls, TlsConfig, TlsGuard},
    store::CertStore,
};
use hyper::{
    Method, StatusCode,
    header::{CONTENT_TYPE, HeaderValue},
};
use rustls::{
    ServerConfig,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use tokio::net::TcpListener;

use crate::{
    admin::{AdminHooks, HookError, HookFuture, OpFuture, PackageOp},
    front::{
        HostRoute,
        host::{request_host, route},
        pages,
    },
    hostnames::HostTable,
    settings::{RouterSettings, TlsMode},
    store::{NameRow, OperationRow, OrgRow, OrgStatus, Store, StoreError},
    tls_store::RouterCertStore,
};

/// The one owner of each name that the router asks the TLS service for (9-3 ruling 4).
pub const OWNER: &str = "router";

/// The `Strict-Transport-Security` value of each TLS answer that has none: the value of the core
/// (`crates/ferrobase/src/tls_http.rs`, `HSTS`), copied because the router does not depend on the crate `ferrobase`.
pub const HSTS: &str = "max-age=31536000";

/// The longest TLS handshake of the web front (9-3 ruling 8).
pub const WEB_HANDSHAKE: Duration = Duration::from_secs(10);

/// The label of the static name whose certificate a name of one label below the base domain gets in files mode.
const WILDCARD_LABEL: &str = "x";

/// The path below which a validator asks for the answer of an HTTP-01 challenge (RFC 8555 section 8.3).
const CHALLENGE_PREFIX: &str = "/.well-known/acme-challenge/";

/// The most bytes of a token (the base64url tokens of the services are far shorter).
const MAX_TOKEN_BYTES: usize = 128;

/// The limits of a connection of `router.tls.httpBind`: those of the front.
const HTTP01_LIMITS: Limits =
    Limits { head: ferrobase_sync::head_timeout::HEAD_TIMEOUT, progress: Duration::from_secs(30), linger: Linger::DEFAULT };

/// A start error of the TLS of the router.
#[derive(Debug, thiserror::Error)]
pub enum RouterTlsError {
    /// The service: the files (the path and the rule, never content), the ACME client, the store.
    #[error("router.tls: {0}")]
    Tls(#[from] TlsError),
    /// The control store.
    #[error("router.tls: {0}")]
    Store(#[from] StoreError),
}

/// The TLS of the router: the service of the core, the server config of the front, and the names of ruling 4.
pub struct RouterTls {
    /// The TLS service.
    pub tls: Arc<Tls>,
    guard: Mutex<Option<TlsGuard>>,
    config: Arc<ServerConfig>,
    /// The resolver of the web front: the one of the service (ACME), or [`FrontResolver`] over it (files).
    resolver: Arc<dyn ResolvesServerCert>,
    store: Arc<RouterCertStore>,
    base: String,
    acme: bool,
}

impl std::fmt::Debug for RouterTls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouterTls").field("base", &self.base).field("acme", &self.acme).finish_non_exhaustive()
    }
}

/// The TLS names of the router (9-3 ruling 4) now, from the settings and the store: the one rule of the start and of
/// each change of a custom host name (fix round 2 F4).
pub(crate) struct RouterNames {
    /// The names that the router asks for: `<slug>.<base>` of each org with a TLS name ([`has_name`]),
    /// `router.mail.mxHostname`, each verified custom host name of an org with a TLS name, and `mail.<domain>` of each
    /// verified mail domain of such an org.
    pub(crate) wanted: BTreeSet<String>,
    /// The names that the router keeps but does not ask for: `<slug>.<base>` of a deleted org that is not hidden, until
    /// its purge (the purge path releases it). A hidden org has no name in each status (Task 4 ruling R-T4a).
    pub(crate) waiting: BTreeSet<String>,
}

impl RouterNames {
    /// True when the router releases `name`: it is neither wanted nor waiting.
    pub(crate) fn releases(&self, name: &str) -> bool {
        !self.wanted.contains(name) && !self.waiting.contains(name)
    }
}

/// The lists of the store that the names of the router come from: one change reads each of them one time.
pub(crate) struct NameLists {
    /// Each org, by its id.
    pub(crate) orgs: HashMap<String, OrgRow>,
    /// Each custom host name.
    pub(crate) hostnames: Vec<NameRow>,
    /// Each mail domain.
    pub(crate) mail_domains: Vec<NameRow>,
}

/// Each org of `store`, by its id.
///
/// # Errors
/// A failure of the store.
pub(crate) async fn orgs_by_id(store: &Store) -> Result<HashMap<String, OrgRow>, StoreError> {
    Ok(store.orgs().await?.into_iter().map(|org| (org.id.clone(), org)).collect())
}

/// The [`RouterNames`] of `settings` and `lists`.
pub(crate) fn router_names(settings: &RouterSettings, lists: &NameLists) -> RouterNames {
    let orgs = &lists.orgs;
    let slug_name = |org: &OrgRow| format!("{}.{}", org.slug, settings.base_domain);
    let mut wanted: BTreeSet<String> = orgs.values().filter(|org| has_name(org)).map(slug_name).collect();
    let waiting = orgs
        .values()
        .filter(|org| !org.purged && !org.hidden && matches!(org.status, OrgStatus::Archived | OrgStatus::Purging))
        .map(slug_name)
        .collect();
    wanted.extend(settings.mail.mx_hostname.iter().cloned());
    wanted.extend(crate::hostnames::tls_names(orgs, &lists.hostnames));
    wanted.extend(crate::mail_domains::tls_names(orgs, &lists.mail_domains));
    RouterNames { wanted, waiting }
}

/// True when the org `org` has a TLS name (9-3 ruling 4): `active` or `suspended`, not hidden and not purged. The
/// verified custom host names of the org follow the same rule (ruling 11).
pub(crate) fn has_name(org: &OrgRow) -> bool {
    !org.purged && !org.hidden && matches!(org.status, OrgStatus::Active | OrgStatus::Suspended)
}

impl RouterTls {
    /// Starts the TLS service of `settings` over `store`, on `clock`; the ACME client trusts `roots`. `None` when
    /// `router.tls.mode` is `none`. ACME mode then asks for the names of ruling 4 (each shown org that is active or
    /// suspended, `router.mail.mxHostname`, and each verified custom host name of such an org) and releases each other
    /// stored name of the router: an org that is hidden, purged or gone (a hide or a purge that a stop cut), a custom
    /// name that is not verified, an old MX host. The name of a deleted org stays until its purge. Bind the TCP socket of
    /// the front before: a validation of the first order then finds a port that listens.
    ///
    /// # Errors
    /// Files: the checks of the files (`NotNamed` for a pair that does not cover `<base>` and `x.<base>`). Both modes: the
    /// store; ACME: the client.
    pub async fn start(
        settings: &RouterSettings,
        store: &Store,
        clock: Arc<dyn Clock>,
        roots: &Roots,
    ) -> Result<Option<RouterTls>, RouterTlsError> {
        RouterTls::start_with(settings, store, clock, roots, false).await
    }

    /// As [`RouterTls::start`], for the start of the router: no certificate is ordered until [`RouterTls::end_start`], so
    /// a name that the work of the start hides or releases is never ordered. The router accepts no connection before that,
    /// so no validation could end earlier.
    ///
    /// # Errors
    /// As [`RouterTls::start`].
    pub async fn start_held(
        settings: &RouterSettings,
        store: &Store,
        clock: Arc<dyn Clock>,
        roots: &Roots,
    ) -> Result<Option<RouterTls>, RouterTlsError> {
        RouterTls::start_with(settings, store, clock, roots, true).await
    }

    /// [`RouterTls::start`], or [`RouterTls::start_held`] when `held`. A start that is not held never holds a renewal
    /// task, so no task of it counts a wait of a held order.
    async fn start_with(
        settings: &RouterSettings,
        store: &Store,
        clock: Arc<dyn Clock>,
        roots: &Roots,
        held: bool,
    ) -> Result<Option<RouterTls>, RouterTlsError> {
        let base = settings.base_domain.clone();
        let cert_store = Arc::new(RouterCertStore::new(store.clone()));
        let shared: Arc<dyn CertStore> = cert_store.clone();
        let (mode, domains, acme) = match &settings.tls.mode {
            TlsMode::None => return Ok(None),
            TlsMode::Files { cert, key } => {
                let mode = Mode::Files { source: file_source(cert.clone(), key.clone()), store: shared };
                (mode, vec![base.clone(), format!("{WILDCARD_LABEL}.{base}")], false)
            }
            TlsMode::Acme { directory, email, challenge } => {
                let client = Arc::new(OwnedClient::new(roots, Arc::clone(&clock))?);
                let config = AcmeConfig { directory: directory.clone(), email: email.clone(), challenge: *challenge };
                (Mode::Acme { config, client, store: shared }, vec![base.clone(), format!("www.{base}")], true)
            }
        };
        let config = TlsConfig { domains, mode, clock, packages: vec![OWNER.to_owned()], max_names: settings.tls.max_names };
        let (tls, guard) = if held { Tls::start_held(config).await? } else { Tls::start(config).await? };
        let resolver: Arc<dyn ResolvesServerCert> =
            if acme { Arc::new(tls.resolver()) } else { Arc::new(FrontResolver::new(tls.resolver(), &base)) };
        let config = server_config_of(Arc::clone(&resolver), vec![b"http/1.1".to_vec(), ACME_TLS_ALPN.to_vec()])?;
        let started = RouterTls { tls, guard: Mutex::new(Some(guard)), config, resolver, store: cert_store, base, acme };
        if acme {
            started.start_names(settings, store).await?;
        }
        Ok(Some(started))
    }

    /// The end of the work of the start: releases the TLS name of each org of `purged` (a purge that a stop cut), then
    /// lets the service order.
    pub async fn end_start(&self, purged: &[String]) {
        for slug in purged {
            if let Err(error) = self.release(&self.org_name(slug)).await {
                tracing::error!(org = %slug, code = error.code(), "the TLS name of a purged org cannot be released");
            }
        }
        self.tls.allow_orders();
    }

    /// The names of ruling 4 at the start (ACME mode).
    async fn start_names(&self, settings: &RouterSettings, store: &Store) -> Result<(), RouterTlsError> {
        let lists =
            NameLists { orgs: orgs_by_id(store).await?, hostnames: store.hostnames().await?, mail_domains: store.mail_domains().await? };
        let names = router_names(settings, &lists);
        for name in &names.wanted {
            self.request_logged(name).await;
        }
        let rows = Arc::clone(&self.store);
        let stored = ferrobase_spawn::spawn_blocking(move || rows.names()).await.map_err(|_| TlsError::Store)??;
        // Each other name of the router goes: an org without a name, a custom host name that is not verified or whose org
        // has no name, an old MX host. The name of a deleted org stays until its purge.
        let stale = stored.iter().filter(|row| row.package == OWNER);
        for row in stale.filter(|row| names.releases(&row.name)) {
            if let Err(error) = self.release(&row.name).await {
                tracing::error!(name = row.name.as_str(), code = error.code(), "the TLS name of an org without a name cannot be released");
            }
        }
        Ok(())
    }

    /// Asks for `name` and writes one `error` line when the service refuses it (a start goes on with the other names).
    async fn request_logged(&self, name: &str) {
        if let Err(error) = self.request(name).await {
            tracing::error!(name, code = error.code(), "the TLS service does not take a name of the router");
        }
    }

    /// True in ACME mode: only then does the service take names after its start.
    #[must_use]
    pub fn is_acme(&self) -> bool {
        self.acme
    }

    /// The TLS name of the org `slug`: `<slug>.<base>`.
    #[must_use]
    pub fn org_name(&self, slug: &str) -> String {
        format!("{slug}.{}", self.base)
    }

    /// Asks the service for `name` with the owner [`OWNER`]: ACME mode stores it and starts its order; a name that is
    /// served already changes nothing. It does not wait for the certificate.
    ///
    /// # Errors
    /// The error of the service: `NamesFixed` in files mode, `TooManyNames` past `router.tls.maxNames`, `BadName`,
    /// `Store`, `Stopped`.
    pub async fn request(&self, name: &str) -> Result<(), TlsError> {
        self.tls.request_name(name, OWNER).await.map(|_| ())
    }

    /// Releases `name`: its order, its certificate and its row. A name that the router does not hold is no error.
    ///
    /// # Errors
    /// `BadName`, `Store`.
    pub async fn release(&self, name: &str) -> Result<(), TlsError> {
        match self.tls.release_name(name, OWNER).await {
            Err(TlsError::NotOwned) => Ok(()),
            other => other,
        }
    }

    /// The move of `org` to `active` (ruling 4): ACME mode asks for its name. Files mode serves the wildcard.
    ///
    /// # Errors
    /// As [`RouterTls::request`].
    pub async fn activate(&self, org: &OrgRow) -> Result<(), TlsError> {
        if !self.acme || !has_name(org) {
            return Ok(());
        }
        self.request(&self.org_name(&org.slug)).await
    }

    /// The purge of `org` (ruling 4): ACME mode releases its name.
    ///
    /// # Errors
    /// As [`RouterTls::release`].
    pub async fn purge(&self, org: &OrgRow) -> Result<(), TlsError> {
        if !self.acme {
            return Ok(());
        }
        self.release(&self.org_name(&org.slug)).await
    }

    /// The new flag `hidden` of `org` (ruling 4): ACME mode releases the name of a hidden org, so no certificate names
    /// it, and asks again for the name of an org that is shown and active or suspended.
    ///
    /// # Errors
    /// As [`RouterTls::request`] and [`RouterTls::release`].
    pub async fn hidden(&self, org: &OrgRow) -> Result<(), TlsError> {
        if !self.acme {
            return Ok(());
        }
        if org.hidden {
            return self.release(&self.org_name(&org.slug)).await;
        }
        self.activate(org).await
    }

    /// The server config of the web front: TLS 1.2 and 1.3 of the provider of the core, no client certificate, ALPN
    /// `http/1.1` and `acme-tls/1` (ruling 8).
    #[must_use]
    pub fn server_config(&self) -> Arc<ServerConfig> {
        Arc::clone(&self.config)
    }

    /// The server config of the mail ports (plan 9-3, ruling 18): no ALPN and no validation certificate. ACME mode:
    /// `ferrobase_tls::mail::mail_server_config` over the resolver of the service, with `default_name` for a hello with
    /// no server name; an unknown name has no certificate. Files mode: [`FrontResolver`]. There a hello with no server
    /// name gets the certificate of `<base>`, not one of `default_name` (ruling 18 names `mxHostname`): the files mode
    /// has one chain, chosen by the operator. The difference does not open a path: the front refuses each connection
    /// with no server name after the handshake.
    ///
    /// # Errors
    /// The provider refuses the protocol versions.
    pub fn mail_server_config(&self, default_name: &str) -> Result<Arc<ServerConfig>, TlsError> {
        if self.acme {
            return ferrobase_tls::mail::mail_server_config(self.tls.resolver(), default_name);
        }
        server_config_of(Arc::clone(&self.resolver), Vec::new())
    }

    /// The HTTP-01 answers.
    #[must_use]
    pub fn challenges(&self) -> Challenges {
        self.tls.challenges()
    }

    /// The TLS listener of the front on `tcp` (ruling 8): the handshake has [`WEB_HANDSHAKE`], and the caps
    /// `router.http.maxConnections` and `maxConnectionsPerAddress` count each connection at its accept, before the
    /// handshake. The handshake limit runs on `timer`, the timer of the router.
    #[must_use]
    pub fn listener(&self, tcp: TcpListener, settings: &RouterSettings, timer: Arc<dyn ferrobase_sync::time::Timer>) -> TlsListener {
        let limits = ListenerLimits {
            handshake: WEB_HANDSHAKE,
            max_open: settings.http_max_connections,
            max_per_peer: settings.http_max_per_address,
            ..ListenerLimits::serve()
        };
        TlsListener::with_timer(vec![tcp], self.server_config(), limits, timer)
    }

    /// Ends the service: its tasks stop, and no write of the store comes after this returns. A second call does nothing.
    pub async fn end(&self) {
        let guard = self.guard.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(guard) = guard {
            guard.end().await;
        }
    }
}

/// A server config with `resolver` and the ALPN list `alpn`: TLS 1.2 and 1.3 of the provider of the core, no client
/// certificate.
fn server_config_of(resolver: Arc<dyn ResolvesServerCert>, alpn: Vec<Vec<u8>>) -> Result<Arc<ServerConfig>, TlsError> {
    let mut config = ServerConfig::builder_with_provider(ferrobase_tls::provider())
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
        .map_err(|_| TlsError::Config)?
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    config.alpn_protocols = alpn;
    Ok(Arc::new(config))
}

/// The two files of the files mode, read with the rules of the core (ruling 3): the certificate file must not be
/// writable by the group or others, the key file must have no access for the group or others, each file is at most
/// [`MAX_CONFIG_BYTES`] (1 MiB), a link is followed one time, and a FIFO, a directory or a file of another owner is
/// refused. A refusal is the text of the check, with the path and the rule, never file content.
pub fn file_source(cert: PathBuf, key: PathBuf) -> FileSource {
    Box::new(move || {
        let chain = read_checked_file(&cert, "TLS certificate file", FileRule { max_bytes: MAX_CONFIG_BYTES, private: false })
            .map_err(|error| TlsError::File(error.message))?;
        let key = read_checked_file(&key, "TLS key file", FileRule { max_bytes: MAX_CONFIG_BYTES, private: true })
            .map_err(|error| TlsError::File(error.message))?;
        Ok((chain, key))
    })
}

/// The resolver of the files mode (ruling 3): `<base>` and `www.<base>` (and a hello with no server name) get the
/// certificate of `<base>`; a name of one label below `<base>` gets the certificate of `x.<base>`; no other name, and no
/// TLS-ALPN-01 validation, gets one.
pub struct FrontResolver {
    inner: CertResolver,
    base: String,
    www: String,
    wildcard: String,
    suffix: String,
}

impl FrontResolver {
    /// The resolver over `inner` (the resolver of the service) for the base domain `base`.
    #[must_use]
    pub fn new(inner: CertResolver, base: &str) -> FrontResolver {
        FrontResolver {
            inner,
            base: base.to_owned(),
            www: format!("www.{base}"),
            wildcard: format!("{WILDCARD_LABEL}.{base}"),
            suffix: format!(".{base}"),
        }
    }

    /// The static name whose certificate `name` gets; `None` for a name that gets none.
    fn served_as(&self, name: &str) -> Option<&str> {
        if name == self.base || name == self.www {
            return Some(&self.base);
        }
        let label = name.strip_suffix(self.suffix.as_str())?;
        (!label.is_empty() && !label.contains('.')).then_some(self.wildcard.as_str())
    }
}

impl ResolvesServerCert for FrontResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let alpn: Vec<&[u8]> = client_hello.alpn().map_or_default(Iterator::collect);
        // The files mode has no validation: a hello that offers only `acme-tls/1` gets nothing.
        if alpn == [ACME_TLS_ALPN] {
            return None;
        }
        let name = client_hello
            .server_name()
            .map_or_else(|| self.base.clone(), |name| name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase());
        Some(self.inner.current(self.served_as(&name)?)?.key)
    }
}

impl std::fmt::Debug for FrontResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrontResolver").field("base", &self.base).finish_non_exhaustive()
    }
}

/// What the router of `router.tls.httpBind` needs.
struct Http01 {
    challenges: Challenges,
    settings: Arc<RouterSettings>,
    hosts: HostTable,
}

/// The router of `router.tls.httpBind` (ruling 3): `GET /.well-known/acme-challenge/<token>` answers from `challenges`
/// for any host; each other request of a host of the base domain, or of a verified custom host name of `hosts` (plan
/// 9-3, Task 5), gets 308 to `https://<host>[:<publicPort>]<path>`; each other host gets the 421 of the front. It never
/// serves an org.
pub fn http01_router(challenges: Challenges, settings: Arc<RouterSettings>, hosts: HostTable) -> axum::Router {
    axum::Router::new().fallback(http01).with_state(Arc::new(Http01 { challenges, settings, hosts }))
}

async fn http01(State(state): State<Arc<Http01>>, request: Request) -> Response {
    if request.method() == Method::GET
        && let Some(token) = request.uri().path().strip_prefix(CHALLENGE_PREFIX)
    {
        return challenge_answer(&state.challenges, token);
    }
    let Ok(host) = request_host(request.headers(), request.uri()) else { return pages::bad_request() };
    // A verified custom host name of an org with a TLS name redirects as a host of the base does; a pending or unknown
    // name, and a name of a hidden, archived or purging org, is foreign (hidden means no name).
    if route(&host, &state.settings.base_domain) == HostRoute::Foreign && !state.hosts.redirects(&host) {
        return pages::unknown_host();
    }
    let port = state.settings.public_port.map_or_default(|port| format!(":{port}"));
    let path = request.uri().path_and_query().map_or("/", |path| path.as_str());
    let path = if path.starts_with('/') { path } else { "/" };
    pages::redirect(StatusCode::PERMANENT_REDIRECT, &format!("https://{host}{port}{path}")).unwrap_or_else(pages::bad_request)
}

/// `200` with the key authorization of a live challenge, else the one 404.
fn challenge_answer(challenges: &Challenges, token: &str) -> Response {
    let valid = !token.is_empty()
        && token.len() <= MAX_TOKEN_BYTES
        && token.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    let Some(answer) = valid.then(|| challenges.answer(token)).flatten() else { return pages::not_found() };
    let mut response = Response::new(Body::from(answer));
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    response
}

/// Serves `listener` (`router.tls.httpBind`) with [`http01_router`] until the task is dropped; at most
/// [`PORT_80_MAX_OPEN`] connections, [`MAX_PER_PEER`] of one address.
pub async fn serve_http01(listener: TcpListener, challenges: Challenges, settings: Arc<RouterSettings>, hosts: HostTable) {
    let capped = CappedListener::new(listener, ConnCap::new(PORT_80_MAX_OPEN, MAX_PER_PEER));
    // `serve_public` gives no error: it accepts for ever.
    let _ = ferrobase_tls::public_serve::serve_public(capped, http01_router(challenges, settings, hosts), HTTP01_LIMITS).await;
}

/// The admin hooks of `inner` with the TLS names of ruling 4: the move to `active` asks for the name of the org, the
/// purge releases it before the purge of `inner` (a release that fails leaves the org `purging`, and a second `org
/// purge` tries again). Each other hook is the one of `inner`.
pub struct TlsHooks {
    inner: Arc<dyn AdminHooks>,
    tls: Arc<RouterTls>,
}

impl TlsHooks {
    /// The hooks of `inner` with the names of `tls`.
    #[must_use]
    pub fn new(inner: Arc<dyn AdminHooks>, tls: Arc<RouterTls>) -> TlsHooks {
        TlsHooks { inner, tls }
    }
}

impl std::fmt::Debug for TlsHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsHooks").field("tls", &self.tls).finish_non_exhaustive()
    }
}

impl AdminHooks for TlsHooks {
    fn on_suspend<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.inner.on_suspend(org)
    }

    fn on_delete<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.inner.on_delete(org)
    }

    fn on_purge<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(async move {
            self.tls
                .purge(org)
                .await
                .map_err(|error| HookError(format!("the TLS name of the org cannot be released: {}", error.code())))?;
            self.inner.on_purge(org).await
        })
    }

    fn on_plan_now<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.inner.on_plan_now(org)
    }

    fn on_create<'a>(&'a self, org: &'a OrgRow, owner_email: &'a str) -> OpFuture<'a> {
        self.inner.on_create(org, owner_email)
    }

    fn on_activate<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(async move {
            self.inner.on_activate(org).await?;
            self.tls.activate(org).await.map_err(|error| HookError(format!("the TLS name of the org is not taken: {}", error.code())))
        })
    }

    fn on_hidden<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(async move {
            self.inner.on_hidden(org).await?;
            self.tls.hidden(org).await.map_err(|error| HookError(format!("the TLS name of the org is not changed: {}", error.code())))
        })
    }

    fn on_package<'a>(&'a self, org: &'a OrgRow, op: &'a PackageOp) -> OpFuture<'a> {
        self.inner.on_package(org, op)
    }

    fn on_shard_list(&self) -> OpFuture<'_> {
        self.inner.on_shard_list()
    }

    fn on_org_move<'a>(&'a self, org: &'a OrgRow, shard: Option<&'a str>) -> OpFuture<'a> {
        self.inner.on_org_move(org, shard)
    }

    fn on_shard_drain<'a>(&'a self, name: &'a str) -> OpFuture<'a> {
        self.inner.on_shard_drain(name)
    }

    fn on_retry_restore<'a>(&'a self, org: &'a OrgRow, operation: &'a OperationRow) -> HookFuture<'a> {
        self.inner.on_retry_restore(org, operation)
    }
}
