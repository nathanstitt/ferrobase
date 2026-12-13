//! The SMTP sender: required TLS, checked certificates, and a bound on the open connections.
//!
//! No line of this module holds the host, an address, a subject or the password. The `Display` and `Debug` of a
//! `lettre` error are never used: their text can hold an address or the reply of the server (fact F8). Only the kind
//! of the error and the SMTP code are used.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use lettre::transport::smtp::PoolConfig;
use lettre::transport::smtp::authentication::Credentials as SmtpCredentials;
use lettre::transport::smtp::client::{Certificate, CertificateStore, Tls, TlsParameters, TlsVersion};
use lettre::transport::smtp::extension::ClientId;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use rustls_pki_types::CertificateDer;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{Semaphore, watch};
use tracing::instrument::WithSubscriber;
use zeroize::Zeroizing;

type Transport = AsyncSmtpTransport<Tokio1Executor>;

const MAX_POOL: usize = 64;
/// How long the pool of `lettre` keeps an idle connection.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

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
    /// The bound of each command, and of the wait for the permits and the send together.
    pub timeout: Duration,
    /// The most open connections.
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
    /// control character.
    ///
    /// # Errors
    /// A text that names the key; it holds no value.
    pub fn check(&self) -> Result<(), String> {
        let plain = |text: &str| !text.is_empty() && !text.chars().any(char::is_control);
        if !plain(&self.host) {
            return Err("mail.smtp.host is empty or holds a control character".to_owned());
        }
        if !plain(&self.hello) {
            return Err("the EHLO name is empty or holds a control character".to_owned());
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
        });
        Ok(SmtpSender { inner, runtime: Some(runtime), handle })
    }

    /// Sends one message and waits for the reply of the server.
    ///
    /// # Errors
    /// See `SendError`.
    pub async fn send(&self, lane: Lane, message: lettre::Message) -> Result<Delivered, SendError> {
        let work = run(self.inner.clone(), lane, message).with_current_subscriber();
        self.handle.spawn(work).await.map_err(|_| SendError::Closed)?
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
        self.handle.spawn(work.with_current_subscriber());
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
    let delivered = tokio::time::timeout(inner.config.timeout, inner.deliver(lane, message)).await.unwrap_or(Err(SendError::Timeout))?;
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
        let sent = transport.send(message).await;
        // `lettre` gives a connection back to its pool in a task that it spawns when the send ends. One yield on our
        // one worker runs that task first (it takes a lock that is never held across a wait), so the connection is
        // idle before the permit goes and the next send reuses it: no connection is open beyond the permits.
        tokio::task::yield_now().await;
        let reply = sent.map_err(|error| map_error(&error, self.config.security))?;
        // A positive reply has three digits; 250 is the code of the end of `DATA` (RFC 5321).
        Ok(Delivered { code: reply.code().to_string().parse().unwrap_or(250) })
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
                let read = tokio::task::spawn_blocking(move || credentials.password()).await.map_err(|_| SendError::Closed)??;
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
    let pool = PoolConfig::new().max_size(u32::try_from(config.pool).unwrap_or(u32::MAX)).min_idle(0).idle_timeout(IDLE_TIMEOUT);
    let mut builder = Transport::builder_dangerous(config.host.clone())
        .port(config.port)
        .timeout(Some(config.timeout))
        .hello_name(client_id(&config.hello))
        .pool_config(pool);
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
    // A client error while `STARTTLS` is required: the server did not offer it.
    if error.is_tls() || is_handshake_failure(error) || (security == Security::StartTls && error.is_client()) {
        return SendError::Tls;
    }
    SendError::Network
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
