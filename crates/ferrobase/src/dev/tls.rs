//! The HTTPS and WSS listener of `ferrobase dev --tls` (spec 14 of 5e): a TCP listener whose connections get a TLS
//! handshake with the server certificate of the development CA ([`super::ca`]), each in its own task, so that a slow
//! handshake does not hold the next connection. TLS 1.2 and 1.3 only, with the default suites of `rustls`, and no
//! client certificate. The server key stays in memory.
use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use rustls::ServerConfig;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

use super::{
    ca::{CA_WARN_DAYS, DevCa, ServerCertificate, server_names},
    guard::Lists,
};

/// The port of each HTTPS listener when `--tls-port` is not given.
pub const DEFAULT_TLS_PORT: u16 = 8443;

/// The path of the CA certificate on each listener (spec 14 of 5e).
pub const CA_PATH: &str = "/__ferrobase/dev/ca.pem";

/// The path of the port of the HTTPS listeners on each listener: `{"port":<n>}`. A native debug app reads it from the
/// dev server that its bundle came from, so a server with `--tls-port 0` needs no port fixed in the bundle.
pub const TLS_PORT_PATH: &str = "/__ferrobase/dev/tls-port";

/// The streams whose handshake is done and that the server did not take yet. When the queue is full, the task that
/// accepts connections waits.
const READY_QUEUE: usize = 64;

/// The longest time of one handshake: a peer that opens a connection and sends nothing holds a place in the queue
/// until then. A product limit, not a wait of a test.
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);

/// The crypto provider of dev TLS: `ring`, with its default suites and key exchange groups.
#[expect(
    deprecated,
    reason = "rustls 0.23.48 marks the ring provider deprecated because it has no post-quantum key exchange; the plan pins ring and no aws-lc-rs, and a dev server on loopback or a LAN does not need it"
)]
#[must_use]
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The server config of the HTTPS listener: the provider `ring`, TLS 1.2 and 1.3 only, no client certificate, the
/// chain and the key of `certificate`, and ALPN `http/1.1` (the dev socket is a WebSocket of HTTP/1.1).
///
/// # Errors
/// The certificate or the key is refused by rustls.
pub fn server_config(certificate: ServerCertificate) -> Result<Arc<ServerConfig>, rustls::Error> {
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS12, &rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(certificate.chain, certificate.key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// A listener that gives TLS streams. The handshake of one connection does not hold the accept of the next. A peer
/// that the lists of the listener do not admit is dropped when it is accepted, before the handshake (ruling 2 into
/// Task 33), so it holds no place of the queue.
pub struct TlsListener {
    addr: Option<SocketAddr>,
    acceptor: TlsAcceptor,
    /// The TCP listener until the first accept; then the task that accepts owns it.
    tcp: Option<TcpListener>,
    /// The lists of the listener: the peers that get a handshake.
    lists: Lists,
    /// The handshakes that started (TLS review, item 2: a test proves that an unlisted peer starts none).
    handshakes: Arc<AtomicUsize>,
    /// [`HANDSHAKE_LIMIT`]; a test sets another, so it reads no wall time.
    handshake_limit: Duration,
    ready: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    sender: mpsc::Sender<(TlsStream<TcpStream>, SocketAddr)>,
}

impl TlsListener {
    /// A listener on `tcp` with the server certificate `certificate`, for the peers of `lists`.
    ///
    /// # Errors
    /// The certificate or the key is refused by rustls.
    pub fn new(tcp: TcpListener, certificate: ServerCertificate, lists: Lists) -> Result<TlsListener, rustls::Error> {
        Ok(TlsListener::with_config(tcp, server_config(certificate)?, lists))
    }

    /// A listener on `tcp` with a config of [`server_config`] (one config for the listeners of a session), for the
    /// peers of `lists`.
    #[must_use]
    pub fn with_config(tcp: TcpListener, config: Arc<ServerConfig>, lists: Lists) -> TlsListener {
        let (sender, ready) = mpsc::channel(READY_QUEUE);
        TlsListener {
            addr: tcp.local_addr().ok(),
            acceptor: TlsAcceptor::from(config),
            tcp: Some(tcp),
            lists,
            handshakes: Arc::default(),
            handshake_limit: HANDSHAKE_LIMIT,
            ready,
            sender,
        }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        if let Some(tcp) = self.tcp.take() {
            let accepting = Accepting {
                acceptor: self.acceptor.clone(),
                lists: self.lists.clone(),
                handshakes: self.handshakes.clone(),
                handshake_limit: self.handshake_limit,
            };
            ferrobase_log::spawn(accept_loop(tcp, accepting, self.sender.clone()));
        }
        match self.ready.recv().await {
            Some(ready) => ready,
            // The task that accepts ends only when this receiver is gone; `self.sender` keeps the channel open.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.addr.ok_or_else(|| std::io::Error::other("the TLS listener has no local address"))
    }
}

/// What the task that accepts needs of its listener.
struct Accepting {
    acceptor: TlsAcceptor,
    lists: Lists,
    handshakes: Arc<AtomicUsize>,
    handshake_limit: Duration,
}

/// Accepts TCP connections until the listener is dropped, and starts one task for each handshake. A place in the
/// queue is taken before the accept, so the accept waits while the queue is full. A peer that `lists` does not admit
/// is closed at once: it gets no handshake and keeps no place.
async fn accept_loop(mut tcp: TcpListener, accepting: Accepting, sender: mpsc::Sender<(TlsStream<TcpStream>, SocketAddr)>) {
    let Accepting { acceptor, lists, handshakes, handshake_limit } = accepting;
    loop {
        let permit = tokio::select! {
            () = sender.closed() => return,
            permit = sender.clone().reserve_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => return,
            },
        };
        let (stream, peer) = loop {
            let (stream, peer) = tokio::select! {
                () = sender.closed() => return,
                // axum's accept of a TCP listener logs and retries the errors of `accept`.
                accepted = axum::serve::Listener::accept(&mut tcp) => accepted,
            };
            if lists.admits(peer.ip()) {
                break (stream, peer);
            }
            tracing::debug!(%peer, "a TLS connection of a peer that is not listed is closed before the handshake");
            drop(stream);
        };
        if let Err(error) = stream.set_nodelay(true) {
            tracing::debug!(%error, "cannot set TCP_NODELAY on a TLS connection");
        }
        let acceptor = acceptor.clone();
        handshakes.fetch_add(1, Ordering::Relaxed);
        ferrobase_log::spawn(async move {
            match tokio::time::timeout(handshake_limit, acceptor.accept(stream)).await {
                Ok(Ok(tls)) => {
                    permit.send((tls, peer));
                }
                // A failed handshake (plain HTTP, a client that does not trust the CA) closes the connection.
                Ok(Err(error)) => tracing::debug!(%peer, %error, "a TLS handshake failed"),
                Err(_) => tracing::debug!(%peer, "a TLS handshake did not end within the limit"),
            }
        });
    }
}

/// The CA and the server certificate of a start with `--tls`: the CA of `dir` (made when it does not exist; a warning
/// when it ends soon), and a new server certificate in memory for the names of [`server_names`].
///
/// # Errors
/// The CA cannot be read or made, or a name is outside its name constraints.
pub fn prepare(dir: &Path, lan: Option<std::net::IpAddr>, now: time::OffsetDateTime) -> anyhow::Result<(DevCa, ServerCertificate)> {
    let ca = DevCa::load_or_create(dir, now).context("--tls: the development CA")?;
    let days = ca.days_left(now);
    if days < CA_WARN_DAYS {
        tracing::warn!("the development CA ends in {days} days: run `ferrobase dev trust --remove`, then `ferrobase dev trust`");
    }
    let certificate = ca.server_certificate(&server_names(lan), now).context("--tls: the server certificate")?;
    Ok((ca, certificate))
}

#[cfg(test)]
mod tests {
    use axum::serve::Listener as _;
    use ferrobase_sync::test_support::HANG_GUARD;
    use tokio::io::AsyncReadExt;

    use super::*;

    /// A TLS listener on `bind` for the peers of `peers` (`None`: loopback only), and the CA certificate of its server
    /// certificate. The temporary directory of the CA is deleted before the return: the listener has its key in memory.
    async fn listener(bind: &str, peers: Option<Vec<std::net::IpAddr>>) -> (TlsListener, u16, rustls::pki_types::CertificateDer<'static>) {
        let dir = ferrobase_testlog::private_tempdir();
        let (ca, certificate) = prepare(&dir.path().join("dev-ca"), None, time::OffsetDateTime::now_utc()).unwrap();
        let tcp = TcpListener::bind(bind).await.unwrap();
        let port = tcp.local_addr().unwrap().port();
        let lists = Lists { port, hosts: vec!["localhost".into()], peers, phones_only: false };
        (TlsListener::new(tcp, certificate, lists).unwrap(), port, ca.cert_der().clone())
    }

    /// The bytes that a connection gets until the server closes it.
    async fn until_closed(stream: &mut TcpStream) -> usize {
        let mut seen = 0;
        let mut buffer = [0u8; 256];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => return seen,
                Ok(count) => seen += count,
            }
        }
    }

    /// TLS review, item 2: 64 silent connections of a peer that is not listed (the queue of handshakes has 64 places)
    /// start no handshake and are closed at once, so a listed client gets its handshake. The listener is dual-stack:
    /// `127.0.0.1` is not listed, `::1` is.
    #[tokio::test]
    async fn silent_connections_of_an_unlisted_peer_do_not_block_a_listed_client() {
        let (mut listener, port, ca) = listener("[::]:0", Some(vec!["::1".parse().unwrap()])).await;
        let handshakes = listener.handshakes.clone();
        let server = ferrobase_log::spawn(async move { listener.accept().await.1 });
        let mut silent = Vec::new();
        for _ in 0..READY_QUEUE {
            silent.push(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
        }
        for stream in &mut silent {
            let closed = tokio::time::timeout(HANG_GUARD, until_closed(stream)).await.expect("a silent connection was not closed");
            assert_eq!(closed, 0, "the server wrote to a peer that is not listed");
        }
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca).unwrap();
        let config = rustls::ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = TcpStream::connect(("::1", port)).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let connected = tokio::time::timeout(HANG_GUARD, tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp)).await;
        assert!(connected.expect("the listed client got no handshake").is_ok());
        let peer = tokio::time::timeout(HANG_GUARD, server).await.expect("the listener gave no stream").unwrap();
        assert_eq!(peer.ip(), "::1".parse::<std::net::IpAddr>().unwrap());
        assert_eq!(handshakes.load(Ordering::Relaxed), 1, "a peer that is not listed started a handshake");
        drop(silent);
    }

    /// A silent connection to a listener with `limit` as its handshake limit, after the handshake task has started.
    async fn silent_connection(limit: Duration) -> (TcpStream, tokio::task::JoinHandle<()>) {
        let (mut listener, port, _) = listener("127.0.0.1:0", None).await;
        listener.handshake_limit = limit;
        let handshakes = listener.handshakes.clone();
        let server = ferrobase_log::spawn(async move {
            let _ = listener.accept().await;
        });
        let silent = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tokio::time::timeout(HANG_GUARD, async {
            while handshakes.load(Ordering::Relaxed) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the handshake did not start");
        (silent, server)
    }

    /// TLS review, item 6: a connection that sends nothing is closed when the handshake limit ends. A zero limit cuts
    /// it; with a one-hour limit it stays open (on a paused clock that the test moves) until the clock passes the
    /// hour. With no limit, the first read waits until `HANG_GUARD` and fails. No assertion reads wall time.
    #[tokio::test]
    async fn a_handshake_that_does_not_end_is_closed_at_the_limit() {
        let (mut cut, server) = silent_connection(Duration::ZERO).await;
        let closed = tokio::time::timeout(HANG_GUARD, until_closed(&mut cut)).await;
        assert!(closed.is_ok(), "the connection was not closed: the handshake has no limit");
        server.abort();

        let hour = Duration::from_secs(3_600);
        let (mut open, server) = silent_connection(hour).await;
        tokio::time::pause();
        tokio::time::advance(hour / 2).await;
        let still_open = tokio::time::timeout(Duration::ZERO, until_closed(&mut open)).await;
        assert!(still_open.is_err(), "the connection was closed before the limit");
        tokio::time::advance(hour).await;
        let closed = tokio::time::timeout(HANG_GUARD, until_closed(&mut open)).await;
        assert!(closed.is_ok(), "the connection was not closed after the limit");
        server.abort();
    }
}
