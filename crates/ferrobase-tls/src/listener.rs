//! The TLS listener of `serve` (ruling 9): bounded handshakes, ALPN rules, and the head guard after the handshake.
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ferrobase_sync::head_timeout::{HEAD_TIMEOUT, HeadTimeoutIo};
use ferrobase_sync::time::{SystemTimer, Timer};
use rustls::ServerConfig;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
#[cfg(feature = "test-support")]
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::TlsError;
use crate::conn_cap::{ConnCap, ConnPermit, Held, MAX_PER_PEER, TLS_MAX_OPEN};
use crate::resolver::{ACME_TLS_ALPN, CertResolver};

/// How often `bind_all` starts again when it was given port 0 and a later address finds the chosen port taken (the port
/// was free for the first family only).
const PORT_ZERO_TRIES: usize = 8;

/// The limits of a listener.
#[derive(Debug, Clone, Copy)]
pub struct ListenerLimits {
    /// The longest time of one handshake (`serve`: 10 s).
    pub handshake: Duration,
    /// The limit of the first head after the handshake (`serve`: `ferrobase_sync::head_timeout::HEAD_TIMEOUT`).
    pub head: Duration,
    /// The connections in a handshake or waiting for the server (`serve`: 256). An accept loop that waits for a
    /// connection holds one place, so with N TCP listeners up to N - 1 places can be held by loops that are idle while
    /// another loop is busy: a busy listener can run `pending - (N - 1)` handshakes.
    pub pending: usize,
    /// The open connections of the listener, from the accept to the close (`serve`: [`TLS_MAX_OPEN`]). A connection over
    /// the cap is closed with no byte, and counted.
    pub max_open: usize,
    /// The open connections of one peer address, an IPv4 address or the /64 of an IPv6 address (`serve`: [`MAX_PER_PEER`]).
    pub max_per_peer: usize,
}

impl ListenerLimits {
    /// The limits of `serve` (ruling 9).
    #[must_use]
    pub fn serve() -> ListenerLimits {
        ListenerLimits {
            handshake: Duration::from_secs(10),
            head: HEAD_TIMEOUT,
            pending: 256,
            max_open: TLS_MAX_OPEN,
            max_per_peer: MAX_PER_PEER,
        }
    }
}

/// The server config: `ring`, TLS 1.2 and 1.3, no client certificate, `resolver`, ALPN `[http/1.1, acme-tls/1]`.
///
/// # Errors
/// The protocol versions are refused by the provider.
pub fn server_config(resolver: CertResolver) -> Result<Arc<ServerConfig>, TlsError> {
    let mut config = ServerConfig::builder_with_provider(crate::provider())
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])
        .map_err(|_| TlsError::Config)?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(resolver));
    config.alpn_protocols = vec![b"http/1.1".to_vec(), ACME_TLS_ALPN.to_vec()];
    Ok(Arc::new(config))
}

/// True for the errors of a host with no IPv6: no socket of the family, or no address of it.
#[cfg(unix)]
fn ipv6_unavailable(error: &std::io::Error) -> bool {
    use nix::errno::Errno;
    [Errno::EAFNOSUPPORT, Errno::EADDRNOTAVAIL].iter().any(|errno| error.raw_os_error() == Some(*errno as i32))
}

/// A host that is not Unix has no `IPV6_V6ONLY` call here, so an IPv6 error is never read as "no IPv6".
#[cfg(not(unix))]
fn ipv6_unavailable(_: &std::io::Error) -> bool {
    false
}

/// True when a failed bind of `address` is left out and does not stop the bind (B6): the list of addresses is the
/// default of `tls.bind` (`default_bind`), `address` is an IPv6 address, and `error` tells that the host has no IPv6
/// (`EAFNOSUPPORT`, `EADDRNOTAVAIL`). An address that the operator gives is never left out, and no other error is.
#[must_use]
pub fn skips_unavailable_ipv6(address: IpAddr, default_bind: bool, error: &std::io::Error) -> bool {
    default_bind && address.is_ipv6() && ipv6_unavailable(error)
}

/// One listening socket for `listeners.bind` (ruling 20): an IPv6 socket gets `IPV6_V6ONLY` before the bind, so `0.0.0.0`
/// and `::` coexist on one port; `SO_REUSEADDR`, a backlog of 1024, non-blocking. It needs no runtime, so the start can
/// bind before the runtime of a package takes the socket.
///
/// # Errors
/// The error of the OS for the socket, an option, the bind or the listen.
#[cfg(unix)]
pub fn bind_std(address: SocketAddr) -> std::io::Result<std::net::TcpListener> {
    use nix::sys::socket::{
        AddressFamily, Backlog, SockFlag, SockType, SockaddrIn, SockaddrIn6, bind, listen, setsockopt, socket, sockopt,
    };
    use std::os::fd::AsRawFd as _;

    let family = if address.is_ipv4() { AddressFamily::Inet } else { AddressFamily::Inet6 };
    // `SOCK_CLOEXEC` exists on Linux only; on another Unix host the flag is set after the socket call (a child process
    // started between the two calls can inherit the socket; the server starts no child while it binds).
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = SockFlag::SOCK_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = SockFlag::empty();
    let fd = socket(family, SockType::Stream, flags, None).map_err(std::io::Error::from)?;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    nix::fcntl::fcntl(&fd, nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC)).map_err(std::io::Error::from)?;
    if address.is_ipv6() {
        setsockopt(&fd, sockopt::Ipv6V6Only, &true).map_err(std::io::Error::from)?;
    }
    setsockopt(&fd, sockopt::ReuseAddr, &true).map_err(std::io::Error::from)?;
    match address {
        SocketAddr::V4(address) => bind(fd.as_raw_fd(), &SockaddrIn::from(address)),
        SocketAddr::V6(address) => bind(fd.as_raw_fd(), &SockaddrIn6::from(address)),
    }
    .map_err(std::io::Error::from)?;
    // `Backlog::new` refuses a number above `SOMAXCONN` of the host (macOS: 128), so then the largest backlog is used.
    listen(&fd, Backlog::new(1024).unwrap_or(Backlog::MAXCONN)).map_err(std::io::Error::from)?;
    let socket = std::net::TcpListener::from(fd);
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// A host that is not Unix has no `IPV6_V6ONLY` call here: a plain bind (no `SO_REUSEADDR`, the std backlog).
///
/// # Errors
/// The error of the OS.
#[cfg(not(unix))]
pub fn bind_std(address: SocketAddr) -> std::io::Result<std::net::TcpListener> {
    let socket = std::net::TcpListener::bind(address)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// One listening socket for the runtime of the caller.
fn bind_one(address: SocketAddr) -> std::io::Result<TcpListener> {
    TcpListener::from_std(bind_std(address)?)
}

/// Binds each address on `port` (an IPv6 address with `IPV6_V6ONLY`; ruling 7). `default_bind` is true when the list
/// is the default of `tls.bind`: then an IPv6 address that the host cannot bind (`EAFNOSUPPORT`, `EADDRNOTAVAIL`, from
/// the creation of the socket or from the bind) is left out with one `warn` line `tls_ipv6_unavailable`. With `port`
/// 0, the first bind picks the port and each other address binds the same port; when the port is taken for a later
/// address, all start again with a new port.
///
/// # Errors
/// `TlsError::Bind(address)` for each other failure, and when no listener was bound (an empty list, or each address
/// was left out).
pub async fn bind_all(addresses: &[IpAddr], port: u16, default_bind: bool) -> Result<Vec<TcpListener>, TlsError> {
    let tries = if port == 0 { PORT_ZERO_TRIES } else { 1 };
    let mut last = None;
    for _ in 0..tries {
        match bind_each(addresses, port, default_bind) {
            Ok(listeners) => return Ok(listeners),
            Err(Retry::Taken(address)) => last = Some(address),
            Err(Retry::Failed(address)) => return Err(TlsError::Bind(address)),
        }
    }
    Err(TlsError::Bind(last.unwrap_or_else(|| SocketAddr::new(IpAddr::from([0, 0, 0, 0]), port))))
}

/// Why one pass of `bind_each` stopped.
enum Retry {
    /// Port 0 was given, and the port that the first address picked is taken for this address.
    Taken(SocketAddr),
    /// Another failure.
    Failed(SocketAddr),
}

/// One pass over `addresses`.
fn bind_each(addresses: &[IpAddr], port: u16, default_bind: bool) -> Result<Vec<TcpListener>, Retry> {
    let mut listeners: Vec<TcpListener> = Vec::new();
    let mut chosen = port;
    for address in addresses {
        let target = SocketAddr::new(*address, chosen);
        match bind_one(target) {
            Ok(listener) => {
                if chosen == 0 {
                    chosen = listener.local_addr().map_err(|_| Retry::Failed(target))?.port();
                }
                listeners.push(listener);
            }
            Err(error) if skips_unavailable_ipv6(*address, default_bind, &error) => {
                tracing::warn!(event = "tls_ipv6_unavailable", "this host cannot listen on IPv6: the TLS listener has no IPv6 address");
            }
            Err(error) if port == 0 && chosen != 0 && error.kind() == std::io::ErrorKind::AddrInUse => {
                return Err(Retry::Taken(target));
            }
            Err(_) => return Err(Retry::Failed(target)),
        }
    }
    // A list with no address, or with IPv6 addresses only that the host cannot bind, gives a listener that accepts nothing.
    if listeners.is_empty() {
        let address = addresses.last().copied().unwrap_or(IpAddr::from([0, 0, 0, 0]));
        return Err(Retry::Failed(SocketAddr::new(address, port)));
    }
    Ok(listeners)
}

/// The type of the socket that the listener gives to axum.
pub type TlsIo = Held<HeadTimeoutIo<TlsStream<TcpStream>>>;

/// The streams that are ready and the peers they came from.
type Ready = (TlsIo, SocketAddr);

/// A listener of TLS streams over one or more TCP listeners (ruling 9).
pub struct TlsListener {
    addr: Option<SocketAddr>,
    ready: mpsc::Receiver<Ready>,
    handshakes: Arc<AtomicUsize>,
    cap: ConnCap,
    head: Duration,
    #[cfg(feature = "test-support")]
    probes: Probes,
}

/// What the tests watch (feature `test-support`): no counter of the production build runs for them.
#[cfg(feature = "test-support")]
#[derive(Clone)]
struct Probes {
    /// The handshakes that started.
    started: Arc<watch::Sender<usize>>,
    /// The accept loops that wait for a free place of the queue.
    waiting: Arc<watch::Sender<usize>>,
}

impl TlsListener {
    /// A listener on `tcp` with `config` and `limits`. It starts one task for each TCP listener at once (the handshake
    /// and the close of a validation run with no server); each task ends when the listener is dropped.
    #[must_use]
    pub fn new(tcp: Vec<TcpListener>, config: Arc<ServerConfig>, limits: ListenerLimits) -> TlsListener {
        TlsListener::with_timer(tcp, config, limits, Arc::new(SystemTimer))
    }

    /// As [`TlsListener::new`], with the handshake limit (and the limit of the close of a validation) measured by
    /// `timer`. A caller whose limits run on its own timer gives it here, and a test moves that timer's clock: no test
    /// pauses tokio's clock while it waits for a kernel socket.
    #[must_use]
    pub fn with_timer(tcp: Vec<TcpListener>, config: Arc<ServerConfig>, limits: ListenerLimits, timer: Arc<dyn Timer>) -> TlsListener {
        let (sender, ready) = mpsc::channel(limits.pending.max(1));
        let addr = tcp.first().and_then(|listener| listener.local_addr().ok());
        let handshakes = Arc::new(AtomicUsize::new(0));
        let cap = ConnCap::logged("tls", Arc::new(ferrobase_data::SystemClock), limits.max_open, limits.max_per_peer);
        #[cfg(feature = "test-support")]
        let probes = Probes { started: Arc::new(watch::channel(0).0), waiting: Arc::new(watch::channel(0).0) };
        for listener in tcp {
            let accepting = Accepting {
                acceptor: TlsAcceptor::from(config.clone()),
                limits,
                timer: Arc::clone(&timer),
                handshakes: handshakes.clone(),
                cap: cap.clone(),
                #[cfg(feature = "test-support")]
                probes: probes.clone(),
            };
            ferrobase_spawn::spawn(accept_loop(listener, accepting, sender.clone()));
        }
        TlsListener {
            addr,
            ready,
            handshakes,
            cap,
            head: limits.head,
            #[cfg(feature = "test-support")]
            probes,
        }
    }

    /// The cap of open connections: it counts the connections that it refused.
    #[must_use]
    pub fn cap(&self) -> ConnCap {
        self.cap.clone()
    }

    /// The limit of each request head, and of an idle keep-alive connection (`public_serve::serve_connection`).
    #[must_use]
    pub fn head_limit(&self) -> Duration {
        self.head
    }

    /// The handshakes that started (for tests).
    #[must_use]
    pub fn handshakes(&self) -> Arc<AtomicUsize> {
        self.handshakes.clone()
    }

    /// A watch of the count of handshakes that started (feature `test-support`; test L5 waits on it).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn started_watch(&self) -> watch::Receiver<usize> {
        self.probes.started.subscribe()
    }

    /// A watch of the count of accept loops that wait for a free place of the queue (feature `test-support`): a count
    /// above 0 shows that the queue is full and that no handshake of a waiting connection has started.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn waiting_watch(&self) -> watch::Receiver<usize> {
        self.probes.waiting.subscribe()
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsIo;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(ready) => ready,
            // Each task that accepts ends only when this receiver is gone, so this is a listener with no TCP listener.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.addr.ok_or_else(|| std::io::Error::other("the TLS listener has no local address"))
    }
}

/// The socket that `axum::serve` keeps as it is: `TlsListener` already set `TCP_NODELAY`, and `ConnectInfo` needs a
/// `TapIo` for the peer address (fact B6).
pub fn keep_socket(_: &mut TlsIo) {}

/// What the tasks of a listener share.
struct Accepting {
    acceptor: TlsAcceptor,
    limits: ListenerLimits,
    /// The timer of the handshake limit.
    timer: Arc<dyn Timer>,
    handshakes: Arc<AtomicUsize>,
    cap: ConnCap,
    #[cfg(feature = "test-support")]
    probes: Probes,
}

/// A free place of the queue; waits while the queue is full. `None` when the listener is dropped.
async fn reserve(sender: &mpsc::Sender<Ready>, accepting: &Accepting) -> Option<mpsc::OwnedPermit<Ready>> {
    #[cfg(feature = "test-support")]
    {
        match sender.clone().try_reserve_owned() {
            Ok(permit) => Some(permit),
            Err(mpsc::error::TrySendError::Closed(_)) => None,
            Err(mpsc::error::TrySendError::Full(full)) => {
                accepting.probes.waiting.send_modify(|waiting| *waiting += 1);
                let permit = full.reserve_owned().await.ok();
                accepting.probes.waiting.send_modify(|waiting| *waiting -= 1);
                permit
            }
        }
    }
    #[cfg(not(feature = "test-support"))]
    {
        let _ = accepting;
        sender.clone().reserve_owned().await.ok()
    }
}

/// Accepts TCP connections until the listener is dropped, and starts one task for each handshake. A place of the queue
/// is taken before the accept, so the accept waits while `limits.pending` connections are in a handshake or wait for
/// the server.
async fn accept_loop(mut tcp: TcpListener, accepting: Accepting, sender: mpsc::Sender<Ready>) {
    loop {
        let permit = tokio::select! {
            () = sender.closed() => return,
            permit = reserve(&sender, &accepting) => match permit {
                Some(permit) => permit,
                None => return,
            },
        };
        let (stream, peer) = tokio::select! {
            () = sender.closed() => return,
            // axum's accept of a TCP listener logs and retries the errors of `accept`.
            accepted = axum::serve::Listener::accept(&mut tcp) => accepted,
        };
        // Over the cap, the connection closes here with no byte; its place of the queue comes back with `permit`.
        let Some(held) = accepting.cap.admit(peer) else { continue };
        if let Err(error) = stream.set_nodelay(true) {
            tracing::debug!(%error, "cannot set TCP_NODELAY on a TLS connection");
        }
        let count = accepting.handshakes.fetch_add(1, Ordering::Relaxed) + 1;
        #[cfg(feature = "test-support")]
        accepting.probes.started.send_replace(count);
        #[cfg(not(feature = "test-support"))]
        let _ = count;
        let acceptor = accepting.acceptor.clone();
        let limits = accepting.limits;
        let timer = Arc::clone(&accepting.timer);
        let closed = sender.clone();
        ferrobase_spawn::spawn(async move {
            tokio::select! {
                () = closed.closed() => {}
                () = handshake(acceptor, stream, peer, limits, &*timer, permit, held) => {}
            }
        });
    }
}

/// The output of `work`, or `None` when `timer` measures `limit` first.
async fn within<F: Future>(timer: &dyn Timer, limit: Duration, work: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        output = work => Some(output),
        () = timer.sleep(limit) => None,
    }
}

/// One handshake with its limit on `timer`, then the ALPN rule and the head guard.
async fn handshake(
    acceptor: TlsAcceptor,
    stream: TcpStream,
    peer: SocketAddr,
    limits: ListenerLimits,
    timer: &dyn Timer,
    permit: mpsc::OwnedPermit<Ready>,
    held: ConnPermit,
) {
    match within(timer, limits.handshake, acceptor.accept(stream)).await {
        Some(Ok(mut tls)) => {
            // A validation of TLS-ALPN-01 (RFC 8737, section 3) ends with the handshake: no byte of HTTP follows.
            if tls.get_ref().1.alpn_protocol() == Some(ACME_TLS_ALPN) {
                match within(timer, limits.handshake, tls.shutdown()).await {
                    Some(Ok(())) => {}
                    Some(Err(_)) | None => tracing::debug!(%peer, "the close of a validation connection failed"),
                }
                return;
            }
            permit.send((Held::new(HeadTimeoutIo::new(tls, limits.head), held), peer));
        }
        Some(Err(_)) => tracing::debug!(%peer, "a TLS handshake failed"),
        None => tracing::debug!(%peer, "a TLS handshake did not end within the limit"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io;
    use std::net::IpAddr;

    use nix::errno::Errno;

    use super::skips_unavailable_ipv6;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    /// B6: an IPv6 address of the default `tls.bind` that the host cannot bind is left out, for each of the two errors.
    #[test]
    fn a_default_ipv6_address_with_no_ipv6_is_left_out() {
        for errno in [Errno::EAFNOSUPPORT, Errno::EADDRNOTAVAIL] {
            assert!(skips_unavailable_ipv6(ip("::"), true, &io::Error::from(errno)), "{errno}");
        }
    }

    /// The twins: an address that the operator gives, an IPv4 address and another error stop the bind.
    #[test]
    fn each_other_failure_stops_the_bind() {
        let no_ipv6 = io::Error::from(Errno::EAFNOSUPPORT);
        assert!(!skips_unavailable_ipv6(ip("::"), false, &no_ipv6), "an address that the operator gives");
        assert!(!skips_unavailable_ipv6(ip("0.0.0.0"), true, &no_ipv6), "an IPv4 address");
        assert!(!skips_unavailable_ipv6(ip("::"), true, &io::Error::from(Errno::EADDRINUSE)), "a port in use");
    }
}
