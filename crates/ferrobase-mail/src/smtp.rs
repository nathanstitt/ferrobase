//! The SMTP sender: required TLS, checked certificates, and a bound on the open connections.
//!
//! Each send opens its own connection, sends and closes it (`lettre` has no `pool` feature here), all inside one
//! permit: a permit is an open socket. A send that times out or is dropped drops its connection with it, so no
//! connection is reused after a cut in the middle of a command. The cost is one TCP and TLS handshake and one `AUTH`
//! for each mail. `lettre` 0.11.26 has no timeout for a read or a write on the async transport (its `timeout` bounds
//! only the TCP connect), so the bound of `SmtpConfig::timeout` on the permits and the send together is the only one.
//! A mail that times out after `DATA` can still be taken by the server (it may answer late): `Timeout` does not mean
//! "not sent".
//!
//! No line of this module holds the host, an address, a subject or the password. The `Display` and `Debug` of a
//! `lettre` error are never used: their text can hold an address or the reply of the server (fact F8). Only the kind
//! of the error and the SMTP code are used.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use lettre::transport::smtp::authentication::Credentials as SmtpCredentials;
use lettre::transport::smtp::client::{Certificate, CertificateStore, Tls, TlsParameters, TlsVersion};
use lettre::transport::smtp::extension::ClientId;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use rustls_pki_types::CertificateDer;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{Semaphore, watch};
use zeroize::Zeroizing;

type Transport = AsyncSmtpTransport<Tokio1Executor>;

const MAX_POOL: usize = 64;

/// How the connection is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    /// Plain connection, then `STARTTLS` (required: no fall back to plain text).
    StartTls,
    /// TLS from the first byte.
    Tls,
    /// No TLS; only for a loopback host.
    None,
}

/// The roots that a server certificate must chain to.
#[derive(Clone)]
pub enum Roots {
    /// The Mozilla roots.
    Webpki,
    /// Only these certificates (a private CA).
    Only(Vec<CertificateDer<'static>>),
}

/// The settings of the sender.
#[derive(Clone)]
pub struct SmtpConfig {
    /// The server host; also the name that its certificate must hold.
    pub host: String,
    /// The server port.
    pub port: u16,
    /// How the connection is protected.
    pub security: Security,
    /// The user name; `None`: no `AUTH`.
    pub username: Option<String>,
    /// The bound of the wait for the permits and the send together (not zero).
    pub timeout: Duration,
    /// The most SMTP connections open at once (1 to 64). The mail of server code gets at most `max(1, pool - 1)` of them.
    pub pool: usize,
    /// The name or the address literal for `EHLO`.
    pub hello: String,
    /// The roots of the certificate check.
    pub roots: Roots,
}

impl std::fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpConfig")
            .field("security", &self.security)
            .field("port", &self.port)
            .field("pool", &self.pool)
            .finish_non_exhaustive()
    }
}

impl SmtpConfig {
    /// Checks the settings: `none` only for a loopback host; `pool` 1 to 64; `host` and `hello` not empty and with no
    /// control character (see [`host_fault`]).
    ///
    /// # Errors
    /// A text that names the key; it holds no value.
    pub fn check(&self) -> Result<(), String> {
        if let Some(rule) = host_fault(&self.host) {
            return Err(format!("mail.smtp.host {rule}"));
        }
        let plain = |text: &str| !text.is_empty() && !text.chars().any(char::is_control);
        if !plain(&self.hello) {
            return Err("the EHLO name is empty or holds a control character".to_owned());
        }
        if self.timeout.is_zero() {
            return Err("mail.smtp.timeoutSeconds must be above zero".to_owned());
        }
        if matches!(&self.roots, Roots::Only(roots) if roots.is_empty()) {
            return Err("the list of root certificates is empty".to_owned());
        }
        if !(1..=MAX_POOL).contains(&self.pool) {
            return Err("mail.smtp.pool must be from 1 to 64".to_owned());
        }
        if self.security == Security::None && !is_loopback_host(&self.host) {
            return Err("mail.smtp.security none is only for a loopback host (localhost, 127.0.0.0/8 or ::1)".to_owned());
        }
        Ok(())
    }
}

/// The rule that `host` breaks, or `None`: 1 to 253 bytes of ASCII letters, digits, `.` and `-`, or an IPv6 literal
/// without brackets (`lettre` cannot connect to a host in brackets). `mail.smtp.host` and [`SmtpConfig::check`] both use
/// it, so they always agree. The text holds no value.
#[must_use]
pub fn host_fault(host: &str) -> Option<&'static str> {
    if host.is_empty() || host.len() > 253 {
        return Some("must be 1 to 253 bytes");
    }
    if host.starts_with('[') {
        return Some("must be an IPv6 address without brackets");
    }
    let name = host.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-');
    if name || host.parse::<Ipv6Addr>().is_ok() {
        return None;
    }
    Some("must be ASCII letters, digits, dots and hyphens, or an IPv6 address")
}

/// `localhost`, an IPv4 literal in 127.0.0.0/8, or `::1` (also `[::1]`). No DNS lookup.
pub fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(address) = host.parse::<Ipv4Addr>() {
        return address.is_loopback();
    }
    let inner = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(host);
    inner.parse::<Ipv6Addr>().is_ok_and(|address| address == Ipv6Addr::LOCALHOST)
}

/// Where the password comes from.
pub trait Credentials: Send + Sync {
    /// A number that changes when the password may have changed.
    fn generation(&self) -> u64;
    /// The password; blocking work (a read of the database). `Ok(None)`: no password is set.
    ///
    /// # Errors
    /// The read failed.
    fn password(&self) -> Result<Option<Zeroizing<String>>, SendError>;
}

/// Who sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// The mail of auth: it always finds a connection.
    Auth,
    /// The mail of server code: it leaves one connection for auth.
    App,
}

/// A mail that the server took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delivered {
    /// The reply code.
    pub code: u16,
}

/// Why a mail was not sent. The text holds no address, no subject and no reply text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// A 5xx reply.
    #[error("the SMTP server refused the mail ({code})")]
    Refused {
        /// The reply code.
        code: u16,
    },
    /// A 4xx reply.
    #[error("the SMTP server deferred the mail ({code})")]
    Deferred {
        /// The reply code.
        code: u16,
    },
    /// The TLS connection failed.
    #[error("the TLS connection to the SMTP server failed")]
    Tls,
    /// The server cannot be reached.
    #[error("the SMTP server cannot be reached")]
    Network,
    /// No answer in time.
    #[error("the SMTP server did not answer in time")]
    Timeout,
    /// No password, or the server refused it.
    #[error("the SMTP credentials are not set or were refused")]
    Credentials,
    /// The sender is stopped.
    #[error("the mail sender is stopped")]
    Closed,
}

impl SendError {
    /// A short stable name.
    pub fn code(&self) -> &'static str {
        match self {
            SendError::Refused { .. } => "refused",
            SendError::Deferred { .. } => "deferred",
            SendError::Tls => "tls",
            SendError::Network => "network",
            SendError::Timeout => "timeout",
            SendError::Credentials => "credentials",
            SendError::Closed => "closed",
        }
    }

    /// The SMTP reply code, for a refusal or a deferral.
    pub fn smtp_code(&self) -> Option<u16> {
        match self {
            SendError::Refused { code } | SendError::Deferred { code } => Some(*code),
            _ => None,
        }
    }
}

/// A spawned send that ends when the guard is dropped.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The count of the sends that wait for a permit; the drop of the guard takes the send out of it.
struct Waiting<'a>(&'a watch::Sender<usize>);

impl<'a> Waiting<'a> {
    fn enter(count: &'a watch::Sender<usize>) -> Waiting<'a> {
        count.send_modify(|waiting| *waiting += 1);
        Waiting(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|waiting| *waiting = waiting.saturating_sub(1));
    }
}

/// What the tasks of the sender share.
struct Inner {
    config: SmtpConfig,
    credentials: Arc<dyn Credentials>,
    /// `pool` permits: the connections that are open or opening.
    connections: Arc<Semaphore>,
    /// `max(1, pool - 1)` permits: the mail of server code, so that one connection is left for auth.
    app: Arc<Semaphore>,
    /// The transport and the generation of the password that it was built with.
    cache: tokio::sync::Mutex<Option<(u64, Arc<Transport>)>>,
    waiting: watch::Sender<usize>,
    /// A test fires this to end the waiting send with `Timeout` (see `start_with_cut`).
    #[cfg(feature = "test-support")]
    cut: Option<Arc<tokio::sync::Notify>>,
}

/// The SMTP sender. It owns a runtime of its own (one worker thread), so it works from any thread.
pub struct SmtpSender {
    inner: Arc<Inner>,
    runtime: Option<Runtime>,
    handle: Handle,
}

impl SmtpSender {
    /// Checks `config` and starts the runtime of the sender. No connection is made.
    ///
    /// # Errors
    /// The error of `check`, or a runtime that cannot start.
    pub fn start(config: SmtpConfig, credentials: Arc<dyn Credentials>) -> Result<SmtpSender, String> {
        Self::start_inner(
            config,
            credentials,
            #[cfg(feature = "test-support")]
            None,
        )
    }

    /// As `start`, for a test: `cut.notify_one()` ends the send that waits for it with `Timeout`, as the deadline would.
    /// The configured timeout stays in force too.
    ///
    /// # Errors
    /// The error of `start`.
    #[cfg(feature = "test-support")]
    pub fn start_with_cut(
        config: SmtpConfig,
        credentials: Arc<dyn Credentials>,
        cut: Arc<tokio::sync::Notify>,
    ) -> Result<SmtpSender, String> {
        Self::start_inner(config, credentials, Some(cut))
    }

    fn start_inner(
        config: SmtpConfig,
        credentials: Arc<dyn Credentials>,
        #[cfg(feature = "test-support")] cut: Option<Arc<tokio::sync::Notify>>,
    ) -> Result<SmtpSender, String> {
        config.check()?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("ferrobase-smtp")
            .enable_all()
            .build()
            .map_err(|_| "the runtime of the mail sender cannot start".to_owned())?;
        let handle = runtime.handle().clone();
        let inner = Arc::new(Inner {
            connections: Arc::new(Semaphore::new(config.pool)),
            app: Arc::new(Semaphore::new(config.pool.saturating_sub(1).max(1))),
            config,
            credentials,
            cache: tokio::sync::Mutex::new(None),
            waiting: watch::channel(0).0,
            #[cfg(feature = "test-support")]
            cut,
        });
        Ok(SmtpSender { inner, runtime: Some(runtime), handle })
    }

    /// Sends one message and waits for the reply of the server.
    ///
    /// # Errors
    /// See `SendError`.
    pub async fn send(&self, lane: Lane, message: lettre::Message) -> Result<Delivered, SendError> {
        let work = run(self.inner.clone(), lane, message);
        // A caller that is dropped (a cancelled call) ends its send: the task and its connection go with it, so the
        // permit of the caller is never free while its send still runs. The task keeps the span and the dispatch of
        // the caller.
        let mut task = AbortOnDrop(ferrobase_spawn::spawn_on(&self.handle, work));
        (&mut task.0).await.map_err(|_| SendError::Closed)?
    }

    /// As `send`, for a thread that is not an async worker (a worker of the mail queue). It never calls `block_on`.
    ///
    /// # Errors
    /// See `SendError`.
    pub fn send_blocking(&self, lane: Lane, message: lettre::Message) -> Result<Delivered, SendError> {
        let (answer, receive) = std::sync::mpsc::channel();
        let inner = self.inner.clone();
        let work = async move {
            let _ = answer.send(run(inner, lane, message).await);
        };
        ferrobase_spawn::spawn_on(&self.handle, work);
        // A task that the runtime dropped drops the sender too: the channel closes.
        receive.recv().map_err(|_| SendError::Closed)?
    }

    /// The count of the sends that wait for a permit now; a test waits on it with `wait_for`.
    pub fn waiting(&self) -> watch::Receiver<usize> {
        self.inner.waiting.subscribe()
    }
}

impl std::fmt::Debug for SmtpSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpSender").field("config", &self.inner.config).finish_non_exhaustive()
    }
}

impl Drop for SmtpSender {
    fn drop(&mut self) {
        // The start can run off a runtime, and a drop on a worker of another runtime must not block.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

async fn run(inner: Arc<Inner>, lane: Lane, message: lettre::Message) -> Result<Delivered, SendError> {
    let deadline =
        async { tokio::time::timeout(inner.config.timeout, inner.deliver(lane, message)).await.unwrap_or(Err(SendError::Timeout)) };
    #[cfg(feature = "test-support")]
    let outcome = match &inner.cut {
        Some(cut) => tokio::select! {
            outcome = deadline => outcome,
            () = cut.notified() => Err(SendError::Timeout),
        },
        None => deadline.await,
    };
    #[cfg(not(feature = "test-support"))]
    let outcome = deadline.await;
    let delivered = outcome?;
    tracing::debug!(lane = ?lane, code = delivered.code, "a mail was sent");
    Ok(delivered)
}

impl Inner {
    async fn deliver(&self, lane: Lane, message: lettre::Message) -> Result<Delivered, SendError> {
        let waiting = Waiting::enter(&self.waiting);
        let _app = match lane {
            Lane::App => Some(self.app.clone().acquire_owned().await.map_err(|_| SendError::Closed)?),
            Lane::Auth => None,
        };
        let _connection = self.connections.clone().acquire_owned().await.map_err(|_| SendError::Closed)?;
        drop(waiting);
        let transport = self.transport().await?;
        // Without a pool, `send` closes its connection (QUIT) before it returns, and a cut send drops it: the socket is
        // gone before the permit is.
        let reply = transport.send(message).await.map_err(|error| map_error(&error, self.config.security))?;
        // The three digits of a reply always parse; if they do not, nothing is invented.
        let code = reply.code().to_string().parse().map_err(|_| SendError::Network)?;
        Ok(Delivered { code })
    }

    /// The transport of the current password: read once for each generation.
    async fn transport(&self) -> Result<Arc<Transport>, SendError> {
        let generation = self.credentials.generation();
        let mut cache = self.cache.lock().await;
        if let Some((cached, transport)) = cache.as_ref()
            && *cached == generation
        {
            return Ok(transport.clone());
        }
        let password = match &self.config.username {
            Some(_) => {
                let credentials = self.credentials.clone();
                let read = ferrobase_spawn::spawn_blocking(move || credentials.password()).await.map_err(|_| SendError::Closed)??;
                Some(read.ok_or(SendError::Credentials)?)
            }
            None => None,
        };
        let transport = Arc::new(build_transport(&self.config, password.as_deref().map(String::as_str))?);
        *cache = Some((generation, transport.clone()));
        Ok(transport)
    }
}

fn client_id(hello: &str) -> ClientId {
    match hello.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => ClientId::Ipv4(address),
        Ok(IpAddr::V6(address)) => ClientId::Ipv6(address),
        Err(_) => ClientId::Domain(hello.to_owned()),
    }
}

fn tls_parameters(config: &SmtpConfig) -> Result<TlsParameters, SendError> {
    let mut builder = TlsParameters::builder(config.host.clone()).set_min_tls_version(TlsVersion::Tlsv12);
    match &config.roots {
        Roots::Webpki => builder = builder.certificate_store(CertificateStore::Default),
        Roots::Only(roots) => {
            builder = builder.certificate_store(CertificateStore::None);
            for root in roots {
                let certificate = Certificate::from_der(root.as_ref().to_vec()).map_err(|_| SendError::Tls)?;
                builder = builder.add_root_certificate(certificate);
            }
        }
    }
    // No `dangerous_*` call: the certificate and the host name are always checked.
    builder.build_rustls().map_err(|_| SendError::Tls)
}

fn build_transport(config: &SmtpConfig, password: Option<&str>) -> Result<Transport, SendError> {
    let mut builder = Transport::builder_dangerous(config.host.clone())
        .port(config.port)
        .timeout(Some(config.timeout))
        .hello_name(client_id(&config.hello));
    builder = match config.security {
        Security::StartTls => builder.tls(Tls::Required(tls_parameters(config)?)),
        Security::Tls => builder.tls(Tls::Wrapper(tls_parameters(config)?)),
        Security::None => builder.tls(Tls::None),
    };
    if let (Some(username), Some(password)) = (&config.username, password) {
        builder = builder.credentials(SmtpCredentials::new(username.clone(), password.to_owned()));
    }
    Ok(builder.build())
}

/// The kind and the SMTP code of a `lettre` error, and nothing of its text.
fn map_error(error: &lettre::transport::smtp::Error, security: Security) -> SendError {
    let code = || error.status().and_then(|code| code.to_string().parse::<u16>().ok());
    if error.is_permanent()
        && let Some(code) = code()
    {
        // 535: the server refused the user name or the password.
        return if code == 535 { SendError::Credentials } else { SendError::Refused { code } };
    }
    if error.is_transient()
        && let Some(code) = code()
    {
        return SendError::Deferred { code };
    }
    if error.is_timeout() {
        return SendError::Timeout;
    }
    if error.is_tls() || is_handshake_failure(error) {
        return SendError::Tls;
    }
    if error.is_client() {
        return match client_fault(error) {
            ClientFault::StartTlsNotOffered if security == Security::StartTls => SendError::Tls,
            ClientFault::NoAuthMechanism => SendError::Credentials,
            _ => SendError::Network,
        };
    }
    SendError::Network
}

/// The client errors of `lettre` that need their own answer.
enum ClientFault {
    StartTlsNotOffered,
    NoAuthMechanism,
    Other,
}

/// `lettre` gives these two client errors no type of their own, so the text of its fixed message is compared (never
/// logged or kept). `lettre` is pinned to one version, and the tests `no_starttls_is_refused` and
/// `no_auth_offered_is_a_credentials_error` fail when a message changes.
fn client_fault(error: &lettre::transport::smtp::Error) -> ClientFault {
    let Some(source) = std::error::Error::source(error) else {
        return ClientFault::Other;
    };
    match source.to_string().as_str() {
        "STARTTLS is not supported on this server" => ClientFault::StartTlsNotOffered,
        "No compatible authentication mechanism was found" => ClientFault::NoAuthMechanism,
        _ => ClientFault::Other,
    }
}

/// A failed TLS handshake: `lettre` files it as a connection error, with the `rustls` error inside an `io::Error`. Only
/// the type is looked at, never the text.
fn is_handshake_failure(error: &lettre::transport::smtp::Error) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(source) = current {
        if source.is::<rustls::Error>() {
            return true;
        }
        let inner = source.downcast_ref::<std::io::Error>().and_then(std::io::Error::get_ref);
        if inner.is_some_and(<dyn std::error::Error + Send + Sync>::is::<rustls::Error>) {
            return true;
        }
        current = source.source();
    }
    false
}
