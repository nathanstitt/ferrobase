//! The mail front of the router (plan 9-3, Task 7; rulings 17 to 21; checklist 8, 9, 16, 17, 30, 35).
//!
//! One accept loop serves each port of `[[router.mail.ports]]` ([`MailFront::serve`]). A port of kind `mx` is the
//! store-and-forward of `mx.rs` (Task 8): the org of each recipient comes from its domain. For each connection of kind
//! `implicit` or `submission`, in order:
//!
//! 1. The caps of ruling 21 ([`MailFront::admit`]): `router.mail.maxConnections` for the whole connection, and
//!    `router.mail.maxPerAddress` for each address (an IPv6 address counts for its /64) until the org is known. Over a
//!    cap the connection is closed at once, with no byte.
//! 2. `submission` only: the plain SMTP dialog up to `STARTTLS` ([`submission`]): at most [`PLAIN_COMMANDS`] commands
//!    of at most [`PLAIN_LINE`] bytes in [`PLAIN_TIME`]. No byte of it goes to the shard.
//! 3. The TLS handshake in [`MAIL_HANDSHAKE`], with the mail server config of [`RouterTls::mail_server_config`] (no
//!    ALPN; a name with no certificate ends the handshake).
//! 4. The org comes only from the TLS server name ([`Route`]). No org, or an org that is not routable, gets the one
//!    refusal line of the protocol ([`refuse_line`]) and the close; an org that opens is waited for [`ORG_WAIT`].
//! 5. The router connects to the listener socket of the org's shard and writes the one preamble
//!    (`ferrobase_shard_protocol::preamble`) before any byte of the client; then it splices both ways ([`splice`])
//!    until one side ends, [`IDLE`] passes with no byte, or the stop cuts it.
//!
//! Each time limit runs on the router's `Timer`. A refused connection writes no log line that names its org or its
//! server name (a hidden org must not show).
use std::{future::Future, net::SocketAddr, pin::Pin, sync::Arc, time::Duration};

use ferrobase_data::Clock;
use ferrobase_sync::time::Timer;
use ferrobase_tls::conn_cap::{ConnCap, ConnPermit};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt as _},
    net::UnixStream,
    sync::watch,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

use crate::{
    front::Drained,
    hostnames::HostTable,
    lifecycle::Lifecycle,
    mail_domains::DomainTable,
    settings::{MailPort, PortKind, RouterSettings},
    tls::RouterTls,
};

mod line;
mod mx;
pub mod refuse;
mod relay;
pub mod route;
mod splice;
pub mod spool;
mod submission;

pub use refuse::refuse_line;
pub use route::{Route, Routed};
pub use spool::Spool;

/// One MiB.
const MIB: u64 = 1024 * 1024;

/// The longest TLS handshake of a mail connection (ruling 21).
pub const MAIL_HANDSHAKE: Duration = Duration::from_secs(30);

/// The longest wait for the open of the org of a mail connection (rulings 20 and 25).
pub const ORG_WAIT: Duration = Duration::from_secs(30);

/// The longest time of a spliced connection that moves no byte (ruling 21).
pub const IDLE: Duration = Duration::from_secs(30 * 60);

/// The drain of the stop of the router for the mail connections (checklist 30).
pub const MAIL_DRAIN: Duration = Duration::from_secs(30);

/// The most commands before `STARTTLS` on a `submission` port (ruling 19).
pub const PLAIN_COMMANDS: usize = 10;

/// The most bytes of one line before `STARTTLS`, with its CRLF (ruling 19).
pub const PLAIN_LINE: usize = 512;

/// The longest time before `STARTTLS` (ruling 19).
pub const PLAIN_TIME: Duration = Duration::from_secs(60);

/// The longest time of the connect to the listener socket of a shard and of the write of the preamble (ruling 21: the
/// shard's own limit of the preamble).
pub const PREAMBLE_LIMIT: Duration = Duration::from_millis(ferrobase_shard_protocol::PREAMBLE_LIMIT_MS);

/// The longest time of the write of a refusal or of a last line, and of the close of a side.
pub const LAST_WRITE: Duration = Duration::from_secs(5);

/// The wait after an accept that failed (for example: no free descriptor), so the loop does not spin.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// A connection that [`MailFront::admit`] took: the caller runs it on a task.
pub type Connection = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// What the front shares.
struct Inner {
    lifecycle: Lifecycle,
    timer: Arc<dyn Timer>,
    acceptor: TlsAcceptor,
    route: Route,
    /// The name of the greeting of `submission`: `router.mail.mxHostname`.
    greeting: String,
    /// `router.mail.maxConnections`, for the whole connection.
    total: ConnCap,
    /// `router.mail.maxPerAddress`, until the org is known.
    early: ConnCap,
    /// True after [`MailFront::stop`]: the accept ends.
    stop: watch::Sender<bool>,
    /// True at the end of [`MailFront::drain`]: each connection ends.
    cut: watch::Sender<bool>,
    /// The connections from their admit to their end.
    in_flight: Arc<watch::Sender<usize>>,
    /// The spool of the MX ports (Task 8); `None`: an MX connection is closed at once.
    spool: Option<Spool>,
    /// The table of the verified mail domains, for the recipients of the MX ports.
    domains: DomainTable,
    /// `router.mail.maxMessageMb` in bytes.
    max_message: u64,
}

/// One connection in [`Inner::in_flight`]: its drop counts it down.
struct InFlight(Arc<watch::Sender<usize>>);

impl InFlight {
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

/// The mail front. A clone shares it.
#[derive(Clone)]
pub struct MailFront {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for MailFront {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailFront").field("greeting", &self.inner.greeting).finish_non_exhaustive()
    }
}

impl MailFront {
    /// The mail front of the orgs of `lifecycle`, with the settings `settings` (the caps, the base domain and
    /// `mxHostname`), the limits on `timer`, the TLS of `tls`, and the tables of the verified custom host names
    /// (`hosts`) and of the verified mail domains (`domains`). The MX ports keep their messages in `spool` (Task 8).
    ///
    /// # Errors
    /// The provider of the TLS refuses the protocol versions.
    pub fn new(
        settings: Arc<RouterSettings>,
        lifecycle: Lifecycle,
        timer: Arc<dyn Timer>,
        tls: &RouterTls,
        hosts: HostTable,
        domains: DomainTable,
        spool: Option<Spool>,
    ) -> Result<MailFront, ferrobase_tls::TlsError> {
        let greeting = settings.mail.mx_hostname.clone().unwrap_or_else(|| settings.base_domain.clone());
        let acceptor = TlsAcceptor::from(tls.mail_server_config(&greeting)?);
        let clock: Arc<dyn Clock> = Arc::clone(&timer) as Arc<dyn Clock>;
        let total = ConnCap::logged("mail", Arc::clone(&clock), settings.mail.max_connections, usize::MAX);
        let early = ConnCap::logged("mail_before_org", clock, usize::MAX, settings.mail.max_per_address);
        let inner = Inner {
            lifecycle,
            timer,
            acceptor,
            route: Route::new(&settings, hosts, domains.clone()),
            greeting,
            spool,
            domains,
            max_message: settings.mail.max_message_mb.saturating_mul(MIB),
            total,
            early,
            stop: watch::channel(false).0,
            cut: watch::channel(false).0,
            in_flight: Arc::new(watch::channel(0).0),
        };
        Ok(MailFront { inner: Arc::new(inner) })
    }

    /// Takes the connection `io` of `peer` on the port `port`, or closes it at once with no byte (`None`): over a cap of
    /// ruling 21, after [`MailFront::stop`], or on a port of kind `mx` when the front has no spool. The places of the caps
    /// are taken here, before the first read.
    pub fn admit<I>(&self, io: I, peer: SocketAddr, port: &MailPort) -> Option<Connection>
    where
        I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        if (port.kind == PortKind::Mx && self.inner.spool.is_none()) || *self.inner.stop.borrow() {
            return None;
        }
        let total = self.inner.total.admit(peer)?;
        let early = self.inner.early.admit(peer)?;
        let flight = InFlight::new(&self.inner.in_flight);
        let (inner, port) = (Arc::clone(&self.inner), port.clone());
        Some(Box::pin(async move {
            inner.connection(io, peer, port, early).await;
            drop((total, flight));
        }))
    }

    /// Accepts on `listener` (the port `port`) until [`MailFront::stop`], and serves each connection on its own task.
    pub async fn serve(&self, port: MailPort, listener: tokio::net::TcpListener) {
        let mut stop = self.inner.stop.subscribe();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, peer)) => {
                        if let Some(connection) = self.admit(stream, peer, &port) {
                            ferrobase_spawn::spawn(connection);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, listener = port.listener.as_str(), "the mail front cannot accept a connection");
                        self.inner.timer.sleep(ACCEPT_PAUSE).await;
                    }
                },
                () = stopped(&mut stop) => return,
            }
        }
    }

    /// Stops the accept of each port. The connections go on: [`MailFront::drain`] waits for them.
    pub fn stop(&self) {
        self.inner.stop.send_replace(true);
    }

    /// The drain of the stop of the router (checklist 30): waits until no connection is open, at most `grace` on the
    /// timer, then ends each connection that is left (both sides close). Gives the count at the start and the count cut.
    pub async fn drain(&self, grace: Duration) -> Drained {
        let mut count = self.inner.in_flight.subscribe();
        let waited = *count.borrow_and_update();
        if waited > 0 {
            let wait = self.inner.timer.sleep(grace);
            tokio::select! {
                // The sender lives in `self`.
                _ = count.wait_for(|count| *count == 0) => {}
                () = wait => {}
            }
        }
        let cut = *self.inner.in_flight.borrow();
        self.inner.cut.send_replace(true);
        if cut > 0 {
            tracing::warn!(cut, grace_ms = grace.as_millis(), "mail connections are open after the grace of the stop; the stop ends them");
        }
        Drained { waited, cut }
    }
}

impl Inner {
    /// One admitted connection, from the plain dialog (submission) to the end of the splice. `early` is the place of the
    /// address, which goes when the org is known.
    async fn connection<I>(self: Arc<Self>, io: I, peer: SocketAddr, port: MailPort, early: ConnPermit)
    where
        I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut cut = self.cut.subscribe();
        let io = match port.kind {
            PortKind::Submission => match submission::dialog(io, &self.greeting, &*self.timer, &mut cut).await {
                Some(io) => io,
                None => return,
            },
            // The org of an MX connection comes from each recipient, never from the connection: the place of the
            // address stays for the whole connection.
            PortKind::Mx => return mx::session(Arc::clone(&self), io, peer, port, early, &mut cut).await,
            PortKind::Implicit => io,
        };
        let accept = self.acceptor.accept(io);
        let Some(Ok(tls)) = bounded(&*self.timer, MAIL_HANDSHAKE, &mut cut, accept).await else { return };
        let Some(Routed { slug, server_name }) = self.route.org_of(tls.get_ref().1.server_name()) else {
            return self.refuse(tls, &port.listener, &mut cut).await;
        };
        drop(early);
        // A suspended, hidden, archived or unknown org is `Unknown`, an org that cannot open is `Unavailable`: the same
        // line for each.
        let Some(Ok(org)) = bounded(&*self.timer, ORG_WAIT, &mut cut, self.lifecycle.get(&slug)).await else {
            return self.refuse(tls, &port.listener, &mut cut).await;
        };
        let peer = SocketAddr::new(peer.ip().to_canonical(), peer.port());
        let line = ferrobase_shard_protocol::preamble(&slug, &port.listener, peer, Some(&server_name));
        let path = org.shard().listen.clone();
        let reach = async move {
            let mut shard = UnixStream::connect(&path).await?;
            shard.write_all(line.as_bytes()).await?;
            Ok::<_, std::io::Error>(shard)
        };
        let shard = match bounded(&*self.timer, PREAMBLE_LIMIT, &mut cut, reach).await {
            Some(Ok(shard)) => shard,
            Some(Err(error)) => {
                tracing::warn!(error = %error, "the mail front cannot reach the listener socket of a shard");
                return self.refuse(tls, &port.listener, &mut cut).await;
            }
            None => return self.refuse(tls, &port.listener, &mut cut).await,
        };
        splice::splice(tls, shard, refuse_line(&port.listener), &*self.timer, &mut cut).await;
        drop(org);
    }

    /// Writes the refusal line of `listener` (ruling 20) and closes the connection.
    async fn refuse<I>(&self, mut tls: TlsStream<I>, listener: &str, cut: &mut watch::Receiver<bool>)
    where
        I: AsyncRead + AsyncWrite + Unpin,
    {
        let line = refuse_line(listener);
        let write = async {
            tls.write_all(line).await?;
            tls.shutdown().await
        };
        let _ = bounded(&*self.timer, LAST_WRITE, cut, write).await;
    }
}

/// `work`, at most `limit` on `timer`; `None` when the limit passed first or the stop cut the connection. The wait
/// starts before the first poll of `work`.
async fn bounded<T>(timer: &dyn Timer, limit: Duration, cut: &mut watch::Receiver<bool>, work: impl Future<Output = T>) -> Option<T> {
    let wait = timer.sleep(limit);
    tokio::select! {
        biased;
        done = work => Some(done),
        () = wait => None,
        () = stopped(cut) => None,
    }
}

/// Ends when `stop` is true (or its sender is gone).
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopped| *stopped).await;
}
