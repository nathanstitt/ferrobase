//! The TLS service of `serve` (plan 1e-8 rulings 7, 9, 11, 21 and 22): the certificate store over the sealed tables of
//! auth, and the start of the service and its listeners. `serve_until` serves the listeners and ends the service.
use std::future::{Future, IntoFuture as _};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Weak};

use axum::{
    Router,
    serve::{Listener, TapIo},
};
use ferrobase_auth::{http::PlainHttpPeers, service::Auth};
use ferrobase_data::{Clock, PackageName};
use ferrobase_tls::{
    TlsError,
    acme::AcmeConfig,
    acme_http::{OwnedClient, Roots},
    conn_cap::{CappedListener, ConnCap, MAX_PER_PEER, PORT_80_MAX_OPEN},
    listener::{ListenerLimits, TlsListener, bind_all, server_config},
    service::{MAX_DYNAMIC_NAMES, Mode, Tls, TlsConfig, TlsGuard},
    store::{CertRow, CertStore, NameRow},
};
use tokio::net::TcpListener;
use zeroize::Zeroizing;

use crate::{
    tls_http::{http01_router, tls_router},
    tls_settings::{TlsModeSetting, TlsSettings, file_source},
};

/// The `CertStore` of `serve`: the sealed tables of auth. It holds the auth service weakly, as the pool does, so a store
/// that outlives the service does not keep the database open; a store with no service gives `TlsError::Store`.
pub struct AuthCertStore {
    auth: Weak<Auth>,
}

impl AuthCertStore {
    /// A store over `auth`.
    #[must_use]
    pub fn of(auth: &Arc<Auth>) -> AuthCertStore {
        AuthCertStore { auth: Arc::downgrade(auth) }
    }

    fn auth(&self) -> Result<Arc<Auth>, TlsError> {
        self.auth.upgrade().ok_or(TlsError::Store)
    }
}

impl std::fmt::Debug for AuthCertStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthCertStore").finish_non_exhaustive()
    }
}

/// An auth error is `TlsError::Store`; its text is not kept (it can hold a table name or a path, and the service logs the
/// code only).
fn stored<T>(result: ferrobase_auth::error::AuthResult<T>) -> Result<T, TlsError> {
    result.map_err(|_| TlsError::Store)
}

impl CertStore for AuthCertStore {
    fn load(&self) -> Result<(Vec<CertRow>, Vec<String>), TlsError> {
        let auth = self.auth()?;
        let (rows, unopened) = stored(ferrobase_auth::tls_store::load_certs(&auth))?;
        let rows = rows
            .into_iter()
            .map(|row| CertRow {
                name: row.name,
                directory: row.directory,
                chain_pem: row.chain_pem,
                key_der: row.key_der,
                not_after_ms: row.not_after_ms,
            })
            .collect();
        Ok((rows, unopened))
    }

    fn save(&self, row: &CertRow) -> Result<(), TlsError> {
        let auth = self.auth()?;
        stored(ferrobase_auth::tls_store::save_cert(&auth, &row.name, &row.directory, &row.chain_pem, &row.key_der, row.not_after_ms))
    }

    fn account(&self, directory: &str) -> Result<Option<Zeroizing<String>>, TlsError> {
        let auth = self.auth()?;
        stored(ferrobase_auth::tls_store::load_account(&auth, directory))
    }

    fn save_account(&self, directory: &str, credentials: &str) -> Result<(), TlsError> {
        let auth = self.auth()?;
        stored(ferrobase_auth::tls_store::save_account(&auth, directory, credentials))
    }

    fn names(&self) -> Result<Vec<NameRow>, TlsError> {
        let auth = self.auth()?;
        let rows = stored(ferrobase_auth::tls_store::load_names(&auth))?;
        Ok(rows.into_iter().map(|row| NameRow { name: row.name, package: row.package, added_at_ms: row.added_at_ms }).collect())
    }

    fn name_row(&self, name: &str) -> Result<Option<NameRow>, TlsError> {
        let auth = self.auth()?;
        let row = stored(ferrobase_auth::tls_store::load_name(&auth, name))?;
        Ok(row.map(|row| NameRow { name: row.name, package: row.package, added_at_ms: row.added_at_ms }))
    }

    fn add_name(&self, row: &NameRow) -> Result<(), TlsError> {
        let auth = self.auth()?;
        stored(ferrobase_auth::tls_store::save_name(&auth, &row.name, &row.package, row.added_at_ms))
    }

    fn remove_name(&self, name: &str) -> Result<(), TlsError> {
        let auth = self.auth()?;
        stored(ferrobase_auth::tls_store::delete_name(&auth, name))
    }

    fn remove_cert(&self, name: &str) -> Result<(), TlsError> {
        let auth = self.auth()?;
        stored(ferrobase_auth::tls_store::delete_cert(&auth, name))
    }
}

/// What `start` gives when TLS is on.
pub struct TlsStarted {
    /// The service: the SIGHUP reload and the challenges of the port 80 router.
    pub tls: Arc<Tls>,
    /// Ends the service at the stop (before the control socket).
    pub guard: TlsGuard,
    /// The TLS listener, with its accept tasks already running.
    pub listener: TlsListener,
    /// The bound port of the first address of `tls.bind`.
    pub tls_port: u16,
    /// The listeners of `tls.httpPort` (HTTP-01 only), and their port.
    pub http01: Option<(Vec<TcpListener>, u16)>,
}

impl std::fmt::Debug for TlsStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsStarted").field("tls_port", &self.tls_port).finish_non_exhaustive()
    }
}

/// One listener, served until it ends.
pub type Serving = Pin<Box<dyn Future<Output = std::io::Result<()>> + Send>>;

/// Serves `router` on `listener`. Each request gets the peer address (`ConnectInfo`), which the plain HTTP rule and the
/// throttles read. A request body that a route did not read is read after the answer, as on a public listener
/// ([`ferrobase_tls::linger`]).
pub fn serving<L, F>(listener: TapIo<L, F>, router: Router) -> Serving
where
    L: Listener<Addr = SocketAddr>,
    L::Io: Send + Unpin + 'static,
    F: FnMut(&mut L::Io) + Send + 'static,
{
    let router = ferrobase_tls::linger::lingering(router);
    Box::pin(axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).into_future())
}

/// The time with no progress on a public connection: no byte of an answer that the peer takes, no byte of a request body
/// that comes.
pub const PROGRESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Serves `router` on a public listener (TLS or port 80): as [`serving`], with a limit for each request head and for an
/// idle keep-alive connection (`head`), and the progress limit of an answer and of a request body, which `axum::serve`
/// cannot give. The loopback listener keeps [`serving`]: its peers are a reverse proxy that holds idle connections open
/// and speaks for many clients from one address.
pub fn serving_public<L>(listener: L, router: Router, head: std::time::Duration) -> Serving
where
    L: Listener<Addr = SocketAddr>,
    L::Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let limits = ferrobase_tls::public_serve::Limits { head, progress: PROGRESS_TIMEOUT, linger: ferrobase_tls::linger::Linger::DEFAULT };
    Box::pin(ferrobase_tls::public_serve::serve_public(listener, router, limits))
}

/// The listeners of TLS, and the service that `serve_until` ends at the stop.
pub struct TlsServing {
    /// The service (SIGHUP reloads the files through it).
    pub tls: Arc<Tls>,
    /// Ends the service at the stop.
    pub guard: TlsGuard,
    /// The TLS listener, then the listeners of `tls.httpPort` (HTTP-01 only).
    pub servers: Vec<Serving>,
}

impl TlsStarted {
    /// Serves the TLS listener with `app` behind the `TlsTransport` marker and HSTS (ruling 10), and each listener of
    /// `tls.httpPort` with the router of port 80 (ruling 11), which never serves the app.
    #[must_use]
    pub fn serve(self, settings: &TlsSettings, plain_http: &PlainHttpPeers, app: Router) -> TlsServing {
        let TlsStarted { tls, guard, listener, tls_port, http01 } = self;
        let head = listener.head_limit();
        let mut servers = vec![serving_public(listener, tls_router(app), head)];
        // One cap for the listeners of port 80 together, as the TLS listener has one for its addresses.
        let cap = ConnCap::logged("port80", Arc::new(ferrobase_data::SystemClock), PORT_80_MAX_OPEN, MAX_PER_PEER);
        for socket in http01.into_iter().flat_map(|(sockets, _)| sockets) {
            let router = http01_router(tls.challenges(), plain_http.clone(), settings.domains.clone(), tls_port);
            let capped = CappedListener::new(ferrobase_sync::server::listener(socket), cap.clone());
            servers.push(serving_public(capped, router, ferrobase_sync::head_timeout::HEAD_TIMEOUT));
        }
        TlsServing { tls, guard, servers }
    }
}

/// The port that the first listener of `listeners` is bound to.
fn port_of(listeners: &[TcpListener]) -> anyhow::Result<u16> {
    let first = listeners.first().ok_or_else(|| anyhow::anyhow!("no TLS listener is bound"))?;
    Ok(first.local_addr().map(|address: SocketAddr| address.port())?)
}

/// The names of the TLS service (mail-1a, ruling 14): the names of `tls.domains` (the operator's), then each static name
/// of a package that the list does not hold yet, in lower case. A static name must be a DNS name by the rule of
/// `tls.domains`: a package cannot make the service order or check a name of another form.
///
/// # Errors
/// `tls_name_invalid` with the package and the name.
pub fn merged_domains(operator: &[String], extra: &[(PackageName, Vec<String>)]) -> anyhow::Result<Vec<String>> {
    let mut domains = operator.to_vec();
    for (package, names) in extra {
        for name in names {
            let name = name.to_ascii_lowercase();
            if !crate::tls_settings::is_domain(&name) {
                anyhow::bail!(
                    "tls_name_invalid: the package {package} gives the TLS name {name:?}, which is not a DNS name (lower case, 1 to 253 bytes, at least two labels of a-z, 0-9 and -, no `*` and no IP address)"
                );
            }
            if !domains.contains(&name) {
                domains.push(name);
            }
        }
    }
    Ok(domains)
}

/// Starts the service and binds the listeners (rulings 7, 9 and 11). Called in `start` after the auth service opened,
/// before the listeners of the packages bind and before the packages start (mail-1a, ruling 14). The sockets are bound
/// before the service starts, so a validation of the first order finds a listening port. `None` when `tls.mode` is off.
///
/// The service serves the names of `tls.domains` and the static names of the active packages (`extra_names`), merged by
/// [`merged_domains`]; `settings` keeps the operator's list (the redirect of port 80 reads it). In files mode the files
/// must cover each name (`NotNamed`). A stored name (`_tls_names`) of a package that is not in `active` (removed or
/// inactive) is not served and gets no order: one `warn` line `tls_name_not_served` each.
///
/// # Errors
/// A bad static name, a bind failure (the address), the checks of the files (the path and the rule), the store.
pub async fn start_tls(
    settings: &TlsSettings,
    extra_names: &[(PackageName, Vec<String>)],
    active: &[String],
    auth: &Arc<Auth>,
    clock: Arc<dyn Clock>,
    roots: Roots,
) -> anyhow::Result<Option<TlsStarted>> {
    let domains = merged_domains(&settings.domains, extra_names)?;
    let (mode, http_port) = match &settings.mode {
        TlsModeSetting::Off => return Ok(None),
        TlsModeSetting::Acme { directory, email, challenge, http_port } => {
            let config = AcmeConfig { directory: directory.clone(), email: email.clone(), challenge: *challenge };
            let client = Arc::new(OwnedClient::new(&roots, clock.clone())?);
            let store: Arc<dyn CertStore> = Arc::new(AuthCertStore::of(auth));
            let http_port = (*challenge == ferrobase_tls::acme::ChallengeKind::Http01).then_some(*http_port);
            (Mode::Acme { config, client, store }, http_port)
        }
        TlsModeSetting::Files { cert, key } => {
            // The files mode reads `_tls_names` only, to tell which names it does not serve.
            let store: Arc<dyn CertStore> = Arc::new(AuthCertStore::of(auth));
            (Mode::Files { source: file_source(cert.clone(), key.clone()), store }, None)
        }
    };
    let tcp = bind_all(&settings.bind, settings.port, settings.default_bind)
        .await
        .map_err(|error| anyhow::anyhow!("{error}: the settings tls.bind and tls.port choose this address"))?;
    let tls_port = port_of(&tcp)?;
    let http01 = match http_port {
        Some(port) => {
            let sockets = bind_all(&settings.bind, port, settings.default_bind)
                .await
                .map_err(|error| anyhow::anyhow!("{error}: the settings tls.bind and tls.httpPort choose this address"))?;
            let bound = port_of(&sockets)?;
            Some((sockets, bound))
        }
        None => None,
    };
    let config = TlsConfig { domains, mode, clock, packages: active.to_vec(), max_names: MAX_DYNAMIC_NAMES };
    let (tls, guard) = Tls::start(config).await?;
    let config = server_config(tls.resolver())?;
    let listener = TlsListener::new(tcp, config, ListenerLimits::serve());
    Ok(Some(TlsStarted { tls, guard, listener, tls_port, http01 }))
}

#[cfg(test)]
mod tests {
    //! The in-process twins of V1, V2 and V4 (plan 1e-8, Task 8): a test listener gives each connection the fixed peer
    //! `192.0.2.9`, so the marker and the 403 path are proved on a host that has no address that is not loopback. The head
    //! limit of the listener is a value of the test (zero, or an hour), never a short real time.
    //!
    //! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input (a key is random by
    //! design). `HANG_GUARD` is a failure path only.
    use std::io;
    use std::time::Duration;

    use ferrobase_client_tls::{Alpn, Roots as ClientRoots};
    use ferrobase_sync::server::Hub;
    use ferrobase_sync::test_support::HANG_GUARD;
    use ferrobase_tls::acme::Challenges;
    use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose};
    use rustls_pki_types::{CertificateDer, ServerName};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpStream;
    use tokio_rustls::TlsConnector;

    use super::*;
    use crate::static_files::{Site, StaticSite};

    const OUTSIDE: &str = "192.0.2.9:40000";

    /// A listener that gives each connection of `inner` the same peer address.
    struct FixedPeer<L> {
        inner: L,
        peer: SocketAddr,
    }

    impl<L: Listener<Addr = SocketAddr>> Listener for FixedPeer<L> {
        type Io = L::Io;
        type Addr = SocketAddr;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            let (io, _) = self.inner.accept().await;
            (io, self.peer)
        }

        fn local_addr(&self) -> io::Result<Self::Addr> {
            self.inner.local_addr()
        }
    }

    fn outside<L: Listener<Addr = SocketAddr>>(inner: L) -> FixedPeer<L> {
        FixedPeer { inner, peer: OUTSIDE.parse().unwrap() }
    }

    const HOUR: Duration = Duration::from_secs(3600);

    async fn guard<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(HANG_GUARD, future).await.expect("the step ended within HANG_GUARD")
    }

    /// The app of `serve` with the plain HTTP rule of a deployment with no trusted proxy, and no file.
    fn app() -> Router {
        let rule = PlainHttpPeers::LoopbackAndProxies(Vec::new());
        let site = Arc::new(Site::new(Arc::new(StaticSite::empty())));
        let sync = crate::http::SyncSocket { hub: Hub::new(), caller: Arc::new(crate::routes_http::NoCallers) };
        let pages = crate::page_frames::WebPages::new(site, None);
        crate::http::app_router(sync, rule, Router::new(), Router::new(), pages, None, crate::rust_runtime::TopLevel::none())
    }

    fn rule() -> PlainHttpPeers {
        PlainHttpPeers::LoopbackAndProxies(Vec::new())
    }

    struct Pki {
        root: CertificateDer<'static>,
        chain: String,
        key: String,
    }

    /// Fixed keys of the tests, made once with `openssl genpkey`; they guard nothing.
    const CA_KEY_PEM: &str = include_str!("../tests/fixtures/tls/test-only-ca.pem");
    const LEAF_KEY_PEM: &str = include_str!("../tests/fixtures/tls/test-only-leaf.pem");

    /// A CA and a leaf of `a.test`.
    fn pki() -> Pki {
        let ca_key = KeyPair::from_pem(CA_KEY_PEM).unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let root = params.self_signed(&ca_key).unwrap().der().clone();
        let issuer = Issuer::from_ca_cert_der(&root, ca_key).unwrap();
        let key = KeyPair::from_pem(LEAF_KEY_PEM).unwrap();
        let mut leaf = CertificateParams::new(vec!["a.test".to_owned()]).unwrap();
        leaf.is_ca = IsCa::ExplicitNoCa;
        leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let chain = leaf.signed_by(&key, &issuer).unwrap().pem();
        Pki { root, chain, key: key.serialize_pem() }
    }

    /// The service in files mode, and a TLS listener on loopback with the head limit `head`.
    async fn tls_on_loopback(pki: &Pki, head: Duration) -> (TlsListener, SocketAddr, TlsGuard) {
        let (chain, key) = (pki.chain.clone().into_bytes(), pki.key.clone().into_bytes());
        let source = Box::new(move || Ok((Zeroizing::new(chain.clone()), Zeroizing::new(key.clone()))));
        let store = Arc::new(ferrobase_tls::store::MemoryStore::default());
        let config = TlsConfig {
            domains: vec!["a.test".to_owned()],
            mode: Mode::Files { source, store },
            clock: Arc::new(ferrobase_data::SystemClock),
            packages: Vec::new(),
            max_names: MAX_DYNAMIC_NAMES,
        };
        let (tls, guard) = Tls::start(config).await.unwrap();
        let tcp = bind_all(&["127.0.0.1".parse().unwrap()], 0, false).await.unwrap();
        let address = tcp[0].local_addr().unwrap();
        let limits = ListenerLimits { handshake: Duration::from_secs(3600), head, pending: 16, ..ListenerLimits::serve() };
        (TlsListener::new(tcp, server_config(tls.resolver()).unwrap(), limits), address, guard)
    }

    fn client(pki: &Pki, address: SocketAddr) -> reqwest::Client {
        let builder = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).resolve("a.test", address);
        ferrobase_client_tls::ring_tls(builder, &ClientRoots::Only(vec![pki.root.clone()]), Alpn::Any).unwrap().build().unwrap()
    }

    fn plain_client() -> reqwest::Client {
        let builder = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none());
        ferrobase_client_tls::ring_tls(builder, &ClientRoots::System, Alpn::Http1).unwrap().build().unwrap()
    }

    /// The headers of the upgrade of the sync socket.
    fn upgrade(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request
            .header("connection", "upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
    }

    /// V1, in process: a peer that is not loopback reaches the sync route over TLS (the marker), with HSTS; the same
    /// router with no marker (a plain listener, the same peer) refuses it with 403 `insecure_transport`.
    #[tokio::test]
    async fn the_marker_passes_a_peer_that_is_not_loopback() {
        let pki = pki();
        let (listener, address, guard_of_tls) = tls_on_loopback(&pki, Duration::from_secs(3600)).await;
        let secure = ferrobase_log::spawn(serving_public(outside(listener), tls_router(app()), HOUR));
        let answer = guard(upgrade(client(&pki, address).get(format!("https://a.test:{}/ws", address.port()))).send()).await.unwrap();
        // The rule passed, so the hub took the upgrade.
        assert_eq!(answer.status(), 101);
        assert_eq!(answer.version(), reqwest::Version::HTTP_11);
        assert_eq!(answer.headers().get("strict-transport-security").and_then(|value| value.to_str().ok()), Some("max-age=31536000"));
        drop(answer);
        secure.abort();
        guard_of_tls.end().await;

        let plain = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = plain.local_addr().unwrap().port();
        let open = ferrobase_log::spawn(serving_public(outside(plain), app(), HOUR));
        let refused = guard(upgrade(plain_client().get(format!("http://127.0.0.1:{port}/ws"))).send()).await.unwrap();
        assert_eq!(refused.status(), 403);
        let body: serde_json::Value = refused.json().await.unwrap();
        assert_eq!(body["error"]["code"], "insecure_transport", "{body}");
        open.abort();
    }

    /// V2, in process: port 80 never serves the app. From a peer that is not loopback a session route is 403 with no
    /// `Location`, any other path is a 308 to HTTPS, and the challenge path of a token that is not live is 404.
    #[tokio::test]
    async fn port_80_answers_a_peer_that_is_not_loopback() {
        let plain = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = plain.local_addr().unwrap().port();
        let router = http01_router(Challenges::default(), rule(), vec!["a.test".to_owned()], 8443);
        let served = ferrobase_log::spawn(serving_public(outside(plain), router, HOUR));
        let client = plain_client();
        let base = format!("http://127.0.0.1:{port}");
        let refused = guard(client.get(format!("{base}/api/auth/config")).send()).await.unwrap();
        assert_eq!(refused.status(), 403);
        assert!(refused.headers().get("location").is_none());
        let redirect = guard(client.get(format!("{base}/x?y=1")).header("host", "a.test").send()).await.unwrap();
        assert_eq!(redirect.status(), 308);
        assert_eq!(redirect.headers().get("location").and_then(|value| value.to_str().ok()), Some("https://a.test:8443/x?y=1"));
        let unknown = guard(client.get(format!("{base}/.well-known/acme-challenge/not-live")).send()).await.unwrap();
        assert_eq!(unknown.status(), 404);
        served.abort();
    }

    /// The cap of port 80: a connection over it is closed with no byte, and counted; the one under it is served.
    #[tokio::test]
    async fn port_80_refuses_a_connection_over_the_cap() {
        let plain = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = plain.local_addr().unwrap();
        let cap = ConnCap::new(1, MAX_PER_PEER);
        let router = http01_router(Challenges::default(), rule(), vec!["a.test".to_owned()], 8443);
        let capped = CappedListener::new(ferrobase_sync::server::listener(plain), cap.clone());
        let served = ferrobase_log::spawn(serving_public(capped, router, HOUR));

        let mut first = TcpStream::connect(address).await.unwrap();
        let mut second = TcpStream::connect(address).await.unwrap();
        let mut bytes = Vec::new();
        guard(second.read_to_end(&mut bytes)).await.unwrap();
        assert!(bytes.is_empty(), "the second gets no byte");
        assert_eq!(cap.refused(), 1);

        first.write_all(b"GET /.well-known/acme-challenge/not-live HTTP/1.1\r\nHost: a.test\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut answer = Vec::new();
        guard(first.read_to_end(&mut answer)).await.unwrap();
        assert!(answer.starts_with(b"HTTP/1.1 404"), "the first is served: {}", String::from_utf8_lossy(&answer));
        served.abort();
    }

    /// V4, in process: the head guard cuts a head that is not complete when the head limit is reached. The limit is zero
    /// here, so this proves the cut and not the length of the limit (the limit of `serve` is `HEAD_TIMEOUT`, which the
    /// test of `ferrobase_tls` covers). The twin with a limit of an hour sends the same request at once and gets its answer.
    #[tokio::test]
    async fn a_head_that_is_not_complete_at_the_limit_is_cut() {
        let pki = pki();
        let request = b"GET /nothing HTTP/1.1\r\nHost: a.test\r\nConnection: close\r\n\r\n";
        let root = pki.root.clone();
        let connect = |address: SocketAddr| {
            let root = root.clone();
            async move {
                let config = Arc::new(ferrobase_client_tls::config(&ClientRoots::Only(vec![root]), Alpn::Http1).unwrap());
                let tcp = TcpStream::connect(address).await.unwrap();
                guard(TlsConnector::from(config).connect(ServerName::try_from("a.test").unwrap(), tcp)).await.unwrap()
            }
        };
        let read_all = |mut stream: tokio_rustls::client::TlsStream<TcpStream>| async move {
            let mut bytes = Vec::new();
            let mut buffer = [0_u8; 512];
            loop {
                match guard(stream.read(&mut buffer)).await {
                    Ok(0) | Err(_) => return bytes,
                    Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                }
            }
        };

        let (listener, address, cut_guard) = tls_on_loopback(&pki, Duration::ZERO).await;
        let cut = ferrobase_log::spawn(serving_public(outside(listener), tls_router(app()), Duration::ZERO));
        let mut stream = connect(address).await;
        for byte in &request[..8] {
            // A write after the cut fails: that is the cut, not a fault of the test.
            if stream.write_all(&[*byte]).await.is_err() {
                break;
            }
        }
        let answer = read_all(stream).await;
        assert!(answer.is_empty(), "a head that is not complete at the limit gets no answer: {answer:?}");
        cut.abort();
        cut_guard.end().await;

        let (listener, address, open_guard) = tls_on_loopback(&pki, Duration::from_secs(3600)).await;
        let open = ferrobase_log::spawn(serving_public(outside(listener), tls_router(app()), HOUR));
        let mut stream = connect(address).await;
        stream.write_all(request).await.unwrap();
        let answer = String::from_utf8_lossy(&read_all(stream).await).into_owned();
        assert!(answer.starts_with("HTTP/1.1 404"), "the twin gets its answer: {answer}");
        open.abort();
        open_guard.end().await;
    }

    /// Ruling 14: the static names come after the operator's names, in lower case, each one time. A name that is not a
    /// DNS name is `tls_name_invalid` with the package; the twin, a good name, passes.
    #[test]
    fn the_static_names_follow_the_operator_names() {
        let operator = vec!["a.test".to_owned(), "b.test".to_owned()];
        let mail = PackageName::parse("mail").unwrap();
        let dav = PackageName::parse("dav").unwrap();
        let extra = vec![
            (mail.clone(), vec!["Mail.A.Test".to_owned(), "b.test".to_owned()]),
            (dav, vec!["mail.a.test".to_owned(), "dav.a.test".to_owned()]),
        ];
        assert_eq!(merged_domains(&operator, &extra).unwrap(), ["a.test", "b.test", "mail.a.test", "dav.a.test"]);
        assert_eq!(merged_domains(&operator, &[]).unwrap(), operator, "no static name keeps the operator's list");
        for bad in ["127.0.0.1", "*.a.test", "single", "bad name.test", ""] {
            let error = merged_domains(&operator, &[(mail.clone(), vec![bad.to_owned()])]).unwrap_err().to_string();
            assert!(error.contains("tls_name_invalid") && error.contains("mail"), "{bad}: {error}");
        }
    }
}
