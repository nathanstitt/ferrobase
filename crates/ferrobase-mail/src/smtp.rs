//! The SMTP sender: required TLS, checked certificates, and a bound on the open connections.
//!
//! Each send opens its own connection, sends and closes it (`lettre` has no `pool` feature here), all inside one
//! permit: a permit is an open socket. A send that times out or is dropped drops its connection with it, so no
//! connection is reused after a cut in the middle of a command. The cost is one TCP and TLS handshake and one `AUTH`
//! for each mail. `lettre` 0.11.26 has no timeout for a read or a write on the async transport (its `timeout` bounds
//! only the TCP connect), so the bound of `SmtpConfig::timeout` on the permits and the send together is the only one.
//!
//! Where the send stood when it failed decides the error (ruling R12): each send has one flag "the dot is sent", set the
//! moment before the end-of-data dot is written. A failure with no 4xx or 5xx reply after that moment (a close, a fault,
//! the deadline) is `Unconfirmed`: the server may have taken the mail. Before it, the mail was certainly not sent.
//!
//! The send drives `lettre`'s `AsyncSmtpConnection` itself (ruling C20), so a refused recipient does not stop the send:
//! the mail goes to the recipients that the server took, and `Delivered::refused` names the others by their index.
//!
//! No line of this module holds the host, an address, a subject or the password. The `Display` and `Debug` of a
//! `lettre` error are never used: their text can hold an address or the reply of the server (fact F8). Only the kind
//! of the error and the SMTP code are used. The one exception is the reply text of a refused recipient (ruling C21):
//! it is logged in one `warn` line, with each word that holds an at sign replaced by `<address>` (see `logged_reply`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use lettre::address::Envelope;
use lettre::transport::smtp::authentication::{Credentials as SmtpCredentials, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Certificate, CertificateStore, TlsParameters, TlsVersion};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter, ServerInfo};
use lettre::transport::smtp::response::{Response, Severity};
use rustls_pki_types::CertificateDer;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{Semaphore, watch};
use zeroize::Zeroizing;

const MAX_POOL: usize = 64;

/// The version of `lettre` that the steps of `Connector::open` and `send_on` were copied from. A test compares it with
/// `Cargo.lock`; only that test reads it.
#[cfg(test)]
const COPIED_FROM_LETTRE: &str = "0.11.26";

/// The longest reply text of a refused recipient in the log, in bytes.
const MAX_LOGGED_REPLY: usize = 512;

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

/// A mail that the server took, for at least one recipient.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivered {
    /// The reply code.
    pub code: u16,
    /// The indexes into `message.envelope().to()` of the recipients that the server refused (4xx or 5xx), ascending.
    /// The mail went to the others. An index holds no address, so `Debug` holds none.
    pub refused: Vec<usize>,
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
    #[error("the SMTP credentials are not set or were refused: check mail.smtp.username and mail.smtp.password")]
    Credentials,
    /// The sender is stopped, or its task was lost. Where the send stood is in the dot flag of the caller.
    #[error("the mail sender is stopped")]
    Closed,
    /// The whole mail and the end-of-data dot were sent, and no 4xx or 5xx reply came: the connection closed or failed,
    /// the reply was of the wrong class, or the deadline fired. The server may have taken the mail.
    #[error("the SMTP server got the whole mail but gave no answer: the mail may be sent")]
    Unconfirmed,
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
            SendError::Unconfirmed => "unconfirmed",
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

/// A message in the form that goes on the wire: its envelope and its formatted bytes (`Message::formatted`). The caller
/// makes it once, checks its size and drops the `Message`, so a send holds one copy of the encoded mail (final fix S2).
/// `Debug` prints the length only: the envelope holds the addresses.
pub struct Formatted {
    envelope: Envelope,
    body: Vec<u8>,
}

impl Formatted {
    /// The envelope and the formatted bytes of `message`.
    #[must_use]
    pub fn new(message: &lettre::Message) -> Formatted {
        Formatted { envelope: message.envelope().clone(), body: message.formatted() }
    }

    /// The length of the formatted bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.body.len()
    }

    /// True when the formatted bytes are empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.body.is_empty()
    }
}

impl std::fmt::Debug for Formatted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Formatted").field("len", &self.body.len()).finish_non_exhaustive()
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
    /// The connector (the config and the password) and the generation of the password that it was made with.
    cache: tokio::sync::Mutex<Option<(u64, Arc<Connector>)>>,
    waiting: watch::Sender<usize>,
    /// A test fires this to end the waiting send as the deadline would (see `start_with_cut`).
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

    /// As `start`, for a test: `cut.notify_one()` ends the send that waits for it as the deadline would: `Timeout`
    /// before the dot, `Unconfirmed` after it.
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
        let formatted = Formatted::new(&message);
        drop(message);
        self.send_watched(lane, formatted, Arc::new(AtomicBool::new(false))).await
    }

    /// As `send`, for a message that the caller formatted, with the flag "the dot is sent" of this send (one new flag
    /// for each send). The caller keeps a clone, so it can tell where a send that ended `Closed` stood (ruling C28): with
    /// the flag unset the mail was certainly not sent.
    ///
    /// # Errors
    /// See `SendError`.
    pub async fn send_watched(&self, lane: Lane, message: Formatted, dot: Arc<AtomicBool>) -> Result<Delivered, SendError> {
        let work = run(self.inner.clone(), lane, message, dot);
        // A caller that is dropped (a cancelled call) ends its send: the task and its connection go with it, so the
        // permit of the caller is never free while its send still runs. The task keeps the span and the dispatch of
        // the caller.
        let mut task = AbortOnDrop(ferrobase_spawn::spawn_on(&self.handle, work));
        (&mut task.0).await.map_err(|_| SendError::Closed)?
    }

    /// Stops the sender for a test: each send after this ends `Closed` before it connects, as when the sender is stopped.
    #[cfg(feature = "test-support")]
    pub fn close(&self) {
        self.inner.app.close();
        self.inner.connections.close();
    }

    /// As `send`, for a thread that is not an async worker (a worker of the mail queue). It never calls `block_on`.
    ///
    /// # Errors
    /// See `SendError`.
    pub fn send_blocking(&self, lane: Lane, message: lettre::Message) -> Result<Delivered, SendError> {
        let (answer, receive) = std::sync::mpsc::channel();
        let inner = self.inner.clone();
        let formatted = Formatted::new(&message);
        // The formatted copy holds the bytes of the send; the `Message` is not needed after it (as in `send`).
        drop(message);
        let message = formatted;
        let work = async move {
            let _ = answer.send(run(inner, lane, message, Arc::new(AtomicBool::new(false))).await);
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

async fn run(inner: Arc<Inner>, lane: Lane, message: Formatted, dot: Arc<AtomicBool>) -> Result<Delivered, SendError> {
    // The deadline and the cut read the known outcome first: a server that stalls on `QUIT` cannot change it. Else they
    // read the flag: after the dot the server may have the mail.
    let known = Known::new();
    let expired = || {
        known.get().cloned().unwrap_or_else(|| Err(if dot.load(Ordering::SeqCst) { SendError::Unconfirmed } else { SendError::Timeout }))
    };
    let deadline = async {
        tokio::time::timeout(inner.config.timeout, inner.deliver(lane, message, &dot, &known)).await.unwrap_or_else(|_| expired())
    };
    #[cfg(feature = "test-support")]
    let outcome = match &inner.cut {
        Some(cut) => tokio::select! {
            outcome = deadline => outcome,
            () = cut.notified() => expired(),
        },
        None => deadline.await,
    };
    #[cfg(not(feature = "test-support"))]
    let outcome = deadline.await;
    let delivered = outcome?;
    tracing::debug!(lane = ?lane, code = delivered.code, refused = delivered.refused.len(), "a mail was sent");
    Ok(delivered)
}

impl Inner {
    async fn deliver(&self, lane: Lane, message: Formatted, dot: &AtomicBool, known: &Known) -> Result<Delivered, SendError> {
        let waiting = Waiting::enter(&self.waiting);
        let _app = match lane {
            Lane::App => Some(self.app.clone().acquire_owned().await.map_err(|_| SendError::Closed)?),
            Lane::Auth => None,
        };
        let _connection = self.connections.clone().acquire_owned().await.map_err(|_| SendError::Closed)?;
        drop(waiting);
        let connector = self.connector().await?;
        // The connection lives in this future: a send that ends, or is cut or dropped, drops it, so the socket is gone
        // before the permit is, and no connection is reused.
        let mut connection = connector.open().await?;
        send_on(&mut connection, lane, &message, dot, known).await
    }

    /// The connector of the current password: read once for each generation.
    async fn connector(&self) -> Result<Arc<Connector>, SendError> {
        let generation = self.credentials.generation();
        let mut cache = self.cache.lock().await;
        if let Some((cached, connector)) = cache.as_ref()
            && *cached == generation
        {
            return Ok(connector.clone());
        }
        let password = match &self.config.username {
            Some(_) => {
                let credentials = self.credentials.clone();
                let read = ferrobase_spawn::spawn_blocking(move || credentials.password()).await.map_err(|_| SendError::Closed)??;
                Some(read.ok_or(SendError::Credentials)?)
            }
            None => None,
        };
        let connector = Arc::new(Connector::new(&self.config, password.as_deref().map(String::as_str))?);
        *cache = Some((generation, connector.clone()));
        Ok(connector)
    }
}

// The steps of `Connector::open` and `send_on` are copied from lettre 0.11.26 (ruling C20; the version is
// `COPIED_FROM_LETTRE`): `Tokio1Executor::connect` (src/executor.rs) and `AsyncSmtpClient::connection`
// (src/transport/smtp/async_transport.rs) for the connect, and `AsyncSmtpConnection::send`
// (src/transport/smtp/client/async_connection.rs) for MAIL, RCPT, DATA and the message. They are changed so that a
// refused RCPT does not stop the send. lettre is under the MIT license:
//
//     Copyright (c) 2014-2024 Alexis Mousset <contact@amousset.me>
//     Copyright (c) 2019-2025 Paolo Barbolini <paolo@paolo565.org>
//     Copyright (c) 2018 K. <kayo@illumium.org>
//
//     Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
//     documentation files (the "Software"), to deal in the Software without restriction, including without limitation
//     the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and
//     to permit persons to whom the Software is furnished to do so, subject to the following conditions:
//
//     The above copyright notice and this permission notice shall be included in all copies or substantial portions
//     of the Software.
//
//     THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO
//     THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//     AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF
//     CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
//     IN THE SOFTWARE.
//
// When lettre changes version, re-check these steps against those files, then change `COPIED_FROM_LETTRE`.

/// What a connection needs: the config, the TLS parameters and the password of one generation.
struct Connector {
    host: String,
    port: u16,
    tls: ConnectTls,
    timeout: Duration,
    hello: ClientId,
    /// `None`: no `AUTH`.
    credentials: Option<SmtpCredentials>,
}

/// The TLS of a connection: each kind of `Security` with the parameters that it needs.
enum ConnectTls {
    None,
    /// TLS from the first byte (`Security::Tls`).
    Wrapper(TlsParameters),
    /// `STARTTLS` after the first `EHLO` (`Security::StartTls`).
    StartTls(TlsParameters),
}

impl Connector {
    fn new(config: &SmtpConfig, password: Option<&str>) -> Result<Connector, SendError> {
        let tls = match config.security {
            Security::Tls => ConnectTls::Wrapper(tls_parameters(config)?),
            Security::StartTls => ConnectTls::StartTls(tls_parameters(config)?),
            Security::None => ConnectTls::None,
        };
        let credentials = match (&config.username, password) {
            (Some(username), Some(password)) => Some(SmtpCredentials::new(username.clone(), password.to_owned())),
            _ => None,
        };
        Ok(Connector {
            host: config.host.clone(),
            port: config.port,
            tls,
            timeout: config.timeout,
            hello: client_id(&config.hello),
            credentials,
        })
    }

    /// Connects (TLS from the first byte for `Security::Tls`), sends `EHLO`, then `STARTTLS` and `EHLO` again for
    /// `Security::StartTls` (required: a server that does not offer it is a `Tls` error), then `AUTH` when a password is
    /// set. The `timeout` of `lettre` bounds only the TCP connect.
    async fn open(&self) -> Result<AsyncSmtpConnection, SendError> {
        let wrapper = match &self.tls {
            ConnectTls::Wrapper(tls) => Some(tls.clone()),
            ConnectTls::StartTls(_) | ConnectTls::None => None,
        };
        let mut connection =
            AsyncSmtpConnection::connect_tokio1((self.host.as_str(), self.port), Some(self.timeout), &self.hello, wrapper, None)
                .await
                .map_err(|error| connect_error(&error))?;
        if let ConnectTls::StartTls(tls) = &self.tls {
            connection.starttls(tls.clone(), &self.hello).await.map_err(|error| connect_error(&error))?;
        }
        if let Some(credentials) = &self.credentials {
            connection.auth(DEFAULT_MECHANISMS, credentials).await.map_err(|error| auth_error(&error))?;
        }
        Ok(connection)
    }
}

/// The body of the message, given to `message_iter` once. When the iterator ends, `lettre` writes the end-of-data dot
/// next: the flag is set at that moment. A failed write of the body ends the loop of `message_iter` before the end, so
/// the flag stays unset.
struct DotWatch<'a> {
    body: Option<&'a [u8]>,
    sent: &'a AtomicBool,
}

impl<'a> Iterator for DotWatch<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let body = self.body.take();
        if body.is_none() {
            self.sent.store(true, Ordering::SeqCst);
        }
        body
    }
}

/// The SMTP code of a 4xx or 5xx reply, or `None` for an error with no reply (a fault of the network, a cut).
fn reply_code(error: &lettre::transport::smtp::Error) -> Option<u16> {
    if !(error.is_permanent() || error.is_transient()) {
        return None;
    }
    error.status().and_then(|code| code.to_string().parse().ok())
}

/// The three digits of a positive reply.
fn positive_code(response: &Response) -> Option<u16> {
    response.code().to_string().parse().ok()
}

/// The parameters of `MAIL FROM`, as `lettre` sets them: `SMTPUTF8` for an address that is not ASCII, and
/// `BODY=8BITMIME` for a body that is not ASCII. A server that lacks the one that the mail needs refuses the send
/// before `MAIL` (as `lettre`'s client error, `Network`).
fn mail_parameters(info: &ServerInfo, envelope: &Envelope, body: &[u8]) -> Result<Vec<MailParameter>, SendError> {
    let mut parameters = Vec::new();
    let non_ascii = envelope.from().into_iter().chain(envelope.to()).any(|address| !AsRef::<str>::as_ref(address).is_ascii());
    if non_ascii {
        if !info.supports_feature(Extension::SmtpUtfEight) {
            return Err(SendError::Network);
        }
        parameters.push(MailParameter::SmtpUtfEight);
    }
    if !body.is_ascii() {
        if !info.supports_feature(Extension::EightBitMime) {
            return Err(SendError::Network);
        }
        parameters.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    Ok(parameters)
}

/// The outcome of a send once it is known, before `QUIT`: the deadline and the cut of `run` give it in place of their
/// own error, so a server that never answers `QUIT` cannot change it.
type Known = OnceLock<Result<Delivered, SendError>>;

/// Records `outcome` in `known`, then ends the connection with `QUIT` (`lettre`'s `abort` waits for the reply).
async fn quit(connection: &mut AsyncSmtpConnection, known: &Known, outcome: Result<Delivered, SendError>) -> Result<Delivered, SendError> {
    // Each send records one outcome: the slot is empty here, so the set cannot fail.
    let _ = known.set(outcome.clone());
    connection.abort().await;
    outcome
}

/// Ends a send that failed on `error`: after a 4xx or 5xx reply the connection is in step, so it ends with `QUIT`;
/// after an error with no reply it is dropped by the caller with no `QUIT`.
async fn failed(
    connection: &mut AsyncSmtpConnection,
    known: &Known,
    error: &lettre::transport::smtp::Error,
) -> Result<Delivered, SendError> {
    let fault = Err(map_error(error));
    if reply_code(error).is_some() {
        return quit(connection, known, fault).await;
    }
    fault
}

/// Sends `message` on an open connection: `MAIL`, one `RCPT` for each envelope address, and `DATA` and the message when
/// at least one `RCPT` was taken. A refused `RCPT` (4xx or 5xx) is kept in `Delivered::refused` and logged (ruling C21);
/// every `RCPT` refused is `Refused` when one of them is 5xx, else `Deferred` (ruling C19). `dot` is set the moment
/// before the end-of-data dot is written; after it, a failure with no 4xx or 5xx reply is `Unconfirmed`.
async fn send_on(
    connection: &mut AsyncSmtpConnection,
    lane: Lane,
    message: &Formatted,
    dot: &AtomicBool,
    known: &Known,
) -> Result<Delivered, SendError> {
    let Formatted { envelope, body } = message;
    let parameters = mail_parameters(connection.server_info(), envelope, body)?;
    if let Err(error) = connection.command(Mail::new(envelope.from().cloned(), parameters)).await {
        return failed(connection, known, &error).await;
    }

    let mut refused = Vec::new();
    let mut last_permanent = None;
    let mut last_transient = None;
    for (index, address) in envelope.to().iter().enumerate() {
        let Err(error) = connection.command(Rcpt::new(address.clone(), vec![])).await else { continue };
        let Some(code) = reply_code(&error) else {
            return failed(connection, known, &error).await;
        };
        refused.push(index);
        if error.is_permanent() {
            last_permanent = Some(code);
        } else {
            last_transient = Some(code);
        }
        // The source of a reply error is the text of the reply; only its cleaned form is logged, never the error itself.
        let reply = std::error::Error::source(&error).map_or_default(|text| logged_reply(&text.to_string()));
        tracing::warn!(kind = lane_kind(lane), index, smtp_code = code, reply, "the SMTP server refused a recipient");
    }
    if refused.len() == envelope.to().len() {
        let fault = match (last_permanent, last_transient) {
            (Some(code), _) => SendError::Refused { code },
            (None, Some(code)) => SendError::Deferred { code },
            // An envelope always has a recipient, so this is never reached; nothing was sent.
            (None, None) => SendError::Network,
        };
        return quit(connection, known, Err(fault)).await;
    }

    match connection.command(Data).await {
        Ok(response) if response.code().severity == Severity::PositiveIntermediate => {}
        // A positive reply of another class is the reply to another command: the connection is out of step, so it is
        // dropped with no `QUIT`. No byte of the message was sent.
        Ok(_) => return Err(SendError::Network),
        Err(error) => return failed(connection, known, &error).await,
    }
    let unconfirmed = |fallback: SendError| if dot.load(Ordering::SeqCst) { SendError::Unconfirmed } else { fallback };
    match connection.message_iter(DotWatch { body: Some(body.as_slice()), sent: dot }).await {
        Ok(response) if response.code().severity == Severity::PositiveCompletion => {
            let code = positive_code(&response).ok_or(SendError::Unconfirmed)?;
            quit(connection, known, Ok(Delivered { code, refused })).await
        }
        Ok(_) => Err(unconfirmed(SendError::Network)),
        Err(error) if reply_code(&error).is_some() => failed(connection, known, &error).await,
        Err(error) => Err(unconfirmed(map_error(&error))),
    }
}

fn lane_kind(lane: Lane) -> &'static str {
    match lane {
        Lane::Auth => "auth",
        Lane::App => "app",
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

/// A failure of the connect, the greeting, `EHLO` or `STARTTLS` (ruling R12): the mail was certainly not sent, so a 5xx
/// reply there is `Deferred` too, never `Refused` (`mail_refused` is for a refusal of the mail itself).
fn connect_error(error: &lettre::transport::smtp::Error) -> SendError {
    match map_error(error) {
        SendError::Refused { code } => SendError::Deferred { code },
        other => other,
    }
}

/// The reply to `AUTH`: 535 is the server refusing the user name or the password; any other 5xx is `Deferred`, as at the
/// connect (ruling R12: the mail was certainly not sent); the rest follows `map_error`.
fn auth_error(error: &lettre::transport::smtp::Error) -> SendError {
    match map_error(error) {
        SendError::Refused { code: 535 } => SendError::Credentials,
        SendError::Refused { code } => SendError::Deferred { code },
        other => other,
    }
}

/// The kind and the SMTP code of a `lettre` error, and nothing of its text. A 535 is `Refused` here like any 5xx: only
/// the reply to `AUTH` is a credentials fault (`auth_error`). The two client faults come only from the `STARTTLS` and
/// `AUTH` steps of `Connector::open`.
fn map_error(error: &lettre::transport::smtp::Error) -> SendError {
    let code = || error.status().and_then(|code| code.to_string().parse::<u16>().ok());
    if error.is_permanent()
        && let Some(code) = code()
    {
        return SendError::Refused { code };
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
            ClientFault::StartTlsNotOffered => SendError::Tls,
            ClientFault::NoAuthMechanism => SendError::Credentials,
            ClientFault::Other => SendError::Network,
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

/// True when `word` can be an address: it holds `@`, the fullwidth `＠` (U+FF20) or `%40` (final fix M3).
fn holds_an_at_sign(word: &str) -> bool {
    word.contains(['@', '\u{ff20}']) || word.contains("%40")
}

/// The reply text of a refused recipient as the log holds it (ruling C21, final fix M3): each control character
/// becomes a space, each other hidden character (`hidden_in_header`) is deleted, each word that holds an at sign (`holds_an_at_sign`) becomes
/// `<address>`, and the text is cut to `MAX_LOGGED_REPLY` bytes at a character edge. The words are replaced before the
/// cut, so no part of an address is left. A server text that names an address with no at sign keeps it.
pub(crate) fn logged_reply(text: &str) -> String {
    // A control character (a tab, a line break) is a space; another hidden character is deleted, so a zero-width or bidi
    // character inside an address cannot split it into words that the address rule misses.
    let plain: String = text
        .chars()
        .filter_map(|c| match (c.is_control(), crate::message::hidden_in_header(c)) {
            (true, _) => Some(' '),
            (false, true) => None,
            (false, false) => Some(c),
        })
        .collect();
    let words: Vec<&str> = plain.split_whitespace().map(|word| if holds_an_at_sign(word) { "<address>" } else { word }).collect();
    let mut logged = words.join(" ");
    if logged.len() > MAX_LOGGED_REPLY {
        let mut end = MAX_LOGGED_REPLY;
        while !logged.is_char_boundary(end) {
            end -= 1;
        }
        logged.truncate(end);
    }
    logged
}

#[cfg(test)]
mod tests {
    use super::{COPIED_FROM_LETTRE, logged_reply};

    /// Ruling C20: the steps of `send_on` are a copy of the steps of one lettre version; a lettre bump fails here until
    /// someone checks them again.
    #[test]
    fn the_copied_lettre_steps_match_the_locked_lettre_version() {
        let lock = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
        let text = std::fs::read_to_string(&lock).unwrap();
        let versions: Vec<&str> = text
            .split("[[package]]")
            .filter(|entry| entry.lines().any(|line| line.trim() == "name = \"lettre\""))
            .filter_map(|entry| entry.lines().find_map(|line| line.trim().strip_prefix("version = \"")?.strip_suffix('"')))
            .collect();
        assert_eq!(
            versions,
            [COPIED_FROM_LETTRE],
            "Cargo.lock has another lettre: re-check the copied steps of send_on (and Connector::open) against the new lettre, then change COPIED_FROM_LETTRE"
        );
    }

    /// C21: control characters become spaces, each token with `@` becomes `<address>` (before the cut, so no part of an
    /// address is left), and the text is cut to 512 bytes at a character edge.
    #[test]
    fn the_logged_reply_is_cut_after_the_address_rule() {
        assert_eq!(logged_reply("a\rb x@y c"), "a b <address> c");
        let long = logged_reply(&"é".repeat(300));
        assert!(long.len() <= 512 && long.len() > 500, "{}", long.len());
        assert!(long.chars().all(|c| c == 'é'));
        assert_eq!(logged_reply(&format!("{}@", "a".repeat(599))), "<address>");
    }

    /// Final fix M3: each hidden character is a space too, and a token with a fullwidth at sign or `%40` (any case) is
    /// an address.
    #[test]
    fn the_logged_reply_drops_hidden_characters_and_other_at_signs() {
        // A control character is a space; another hidden character is deleted, so it cannot split an address.
        assert_eq!(logged_reply("a\u{202e}b\u{200b}c\u{ad}d\te\u{7}f"), "abcd e f");
        assert_eq!(logged_reply("550 ann\u{200b}@b.example unknown"), "550 <address> unknown");
        assert_eq!(logged_reply("550 a\u{202e}nn@b.example unknown"), "550 <address> unknown");
        for (reply, part) in [("550 <ann\u{200b}@b.example>", "ann"), ("550 <a\u{202e}nn@b.example>", "nn")] {
            let logged = logged_reply(reply);
            assert!(!logged.contains(part) && !logged.contains("b.example"), "{logged}");
        }
        assert_eq!(logged_reply("550 ann\u{ff20}b.example unknown"), "550 <address> unknown");
        assert_eq!(logged_reply("550 ann%40b.example x%4Fy"), "550 <address> x%4Fy");
        // The twins: a plain text keeps its words.
        assert_eq!(logged_reply("550 5.1.1 user unknown 40%"), "550 5.1.1 user unknown 40%");
    }
}
