//! The HTTPS and WSS listener of `ferrobase dev --tls` (spec 14 of 5e): a TCP listener whose connections get a TLS
//! handshake with the server certificate of the development CA ([`super::ca`]), each in its own task, so that a slow
//! handshake does not hold the next connection. TLS 1.2 and 1.3 only, with the default suites of `rustls`, and no
//! client certificate. The server key stays in memory.
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};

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
        TlsListener { addr: tcp.local_addr().ok(), acceptor: TlsAcceptor::from(config), tcp: Some(tcp), lists, ready, sender }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        if let Some(tcp) = self.tcp.take() {
            tokio::spawn(accept_loop(tcp, self.acceptor.clone(), self.lists.clone(), self.sender.clone()));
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

/// Accepts TCP connections until the listener is dropped, and starts one task for each handshake. A place in the
/// queue is taken before the accept, so the accept waits while the queue is full. A peer that `lists` does not admit
/// is closed at once: it gets no handshake and keeps no place.
async fn accept_loop(mut tcp: TcpListener, acceptor: TlsAcceptor, lists: Lists, sender: mpsc::Sender<(TlsStream<TcpStream>, SocketAddr)>) {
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
        tokio::spawn(async move {
            match tokio::time::timeout(HANDSHAKE_LIMIT, acceptor.accept(stream)).await {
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
