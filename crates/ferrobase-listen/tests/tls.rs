//! The TLS connections of the listen layer (Task 5 of plan mail-1a, tests S1-S6): the handshake places, the handshake
//! limit, the drop of the bytes before a STARTTLS handshake, the refusals of `start_tls`, implicit TLS, and the log line
//! of a failed handshake. The certificates are made with rcgen from the fixed keys of `tests/fixtures` (ruling 23): a
//! test CA and a leaf of `a.test`. Each socket binds `127.0.0.1:0`. No test sleeps: each waits on an event of the
//! handler, of a probe, or of the client stream. `HANG_GUARD` bounds a wait on a failure path only.
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use ferrobase_listen::{Conn, ConnThrottle, Handler, ListenError, ListenLimits, Listener, MailTls, TlsMode};
use ferrobase_tls::certified::{key_from_pem, parse_chain_and_key};
use ferrobase_tls::resolver::CertResolver;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// The longest wait of a step; a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);

const HOUR: Duration = Duration::from_secs(3600);

/// The fixed keys of the tests (ruling 23), made one time with `openssl genpkey`; they guard nothing.
const CA_KEY: &str = include_str!("fixtures/ca.key");
const LEAF_KEY: &str = include_str!("fixtures/leaf.key");

/// The result of `future`, or `None` when it did not end within `HANG_GUARD` (a failure path only).
async fn within<T>(future: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(HANG_GUARD, future).await.ok()
}

/// The TLS of the server (a leaf of `a.test` signed by the test CA) and a client configuration that trusts the test CA.
fn pki() -> (MailTls, Arc<ClientConfig>) {
    // The validity of rcgen's default (1975 to 4096) is fixed, and so are the serials: no random input.
    let ca_key = rcgen::KeyPair::from_pem(CA_KEY).unwrap();
    let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca.distinguished_name.push(rcgen::DnType::CommonName, "ferrobase-listen test CA");
    ca.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::DigitalSignature];
    ca.serial_number = Some(rcgen::SerialNumber::from(1_u64));
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca, ca_key);

    let leaf_key = rcgen::KeyPair::from_pem(LEAF_KEY).unwrap();
    let mut leaf = rcgen::CertificateParams::new(vec!["a.test".to_owned()]).unwrap();
    leaf.serial_number = Some(rcgen::SerialNumber::from(2_u64));
    let leaf_cert = leaf.signed_by(&leaf_key, &issuer).unwrap();

    let chain = format!("{}{}", leaf_cert.pem(), ca_cert.pem());
    let certified = parse_chain_and_key(chain.as_bytes(), key_from_pem(LEAF_KEY.as_bytes()).unwrap()).unwrap();
    let resolver = CertResolver::new(vec!["a.test".to_owned()]);
    assert!(resolver.set("a.test", certified));
    let tls = MailTls::new(resolver, "a.test").unwrap();

    let mut roots = RootCertStore::empty();
    roots.add(ca_cert.der().clone()).unwrap();
    let client = ClientConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (tls, Arc::new(client))
}

/// What a test handler tells the test.
#[derive(Debug, PartialEq)]
enum Seen {
    /// The handler got a connection.
    Started { server_name: Option<String>, can_start_tls: bool },
    /// A line that the handler read.
    Line(Vec<u8>),
    /// `start_tls` gave a TLS connection.
    Tls { server_name: Option<String>, can_start_tls: bool },
    /// The error of a `start_tls`.
    Refused(ListenError),
    /// The handler ended.
    Ended,
}

fn server_name(conn: &Conn) -> Option<String> {
    conn.tls().and_then(|info| info.server_name.clone())
}

/// A handler that echoes each line.
struct Echo {
    events: mpsc::UnboundedSender<Seen>,
}

impl Handler for Echo {
    fn serve(&self, mut conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let events = self.events.clone();
        Box::pin(async move {
            let _ = events.send(Seen::Started { server_name: server_name(&conn), can_start_tls: conn.can_start_tls() });
            while let Ok(Some(line)) = conn.read_line(1024).await {
                if conn.write_all(&line).await.is_err() {
                    break;
                }
            }
            drop(conn);
            let _ = events.send(Seen::Ended);
        })
    }
}

/// The reply of the test handlers to STARTTLS.
const GO: &[u8] = b"220 go\r\n";

/// A handler of a STARTTLS exchange: it reads one line, starts TLS with the reply `reply` (the layer writes it), reads
/// one line in TLS and writes `250 ok`, then calls `start_tls` a second time. When `wait_socket` is true, it waits for
/// bytes in the socket before it starts TLS: the bytes that the client sent after the first line are in the socket,
/// not in the buffer of `Conn`.
struct StartTls {
    events: mpsc::UnboundedSender<Seen>,
    wait_socket: bool,
    reply: Arc<[u8]>,
}

impl StartTls {
    fn handler(events: mpsc::UnboundedSender<Seen>, wait_socket: bool) -> Arc<StartTls> {
        Arc::new(StartTls { events, wait_socket, reply: GO.into() })
    }
}

impl Handler for StartTls {
    fn serve(&self, mut conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let events = self.events.clone();
        let wait_socket = self.wait_socket;
        let reply = self.reply.clone();
        Box::pin(async move {
            let _ = events.send(Seen::Started { server_name: server_name(&conn), can_start_tls: conn.can_start_tls() });
            let Ok(Some(line)) = conn.read_line(1024).await else { return };
            let _ = events.send(Seen::Line(line));
            if wait_socket && conn.wait_socket_bytes().await.is_err() {
                return;
            }
            let mut tls = match conn.start_tls(&reply).await {
                Ok(tls) => tls,
                Err(error) => {
                    let _ = events.send(Seen::Refused(error));
                    return;
                }
            };
            let _ = events.send(Seen::Tls { server_name: server_name(&tls), can_start_tls: tls.can_start_tls() });
            let Ok(Some(line)) = tls.read_line(1024).await else { return };
            let _ = events.send(Seen::Line(line));
            if tls.write_all(b"250 ok\r\n").await.is_err() || tls.flush().await.is_err() {
                return;
            }
            if let Err(error) = tls.start_tls(&reply).await {
                let _ = events.send(Seen::Refused(error));
            }
        })
    }
}

/// The event of the result of a `start_tls`.
fn started(result: Result<Conn, ListenError>) -> Seen {
    match result {
        Ok(tls) => Seen::Tls { server_name: server_name(&tls), can_start_tls: tls.can_start_tls() },
        Err(error) => Seen::Refused(error),
    }
}

/// A handler that calls `start_tls` at once.
struct Probe {
    events: mpsc::UnboundedSender<Seen>,
}

impl Handler for Probe {
    fn serve(&self, conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let events = self.events.clone();
        Box::pin(async move {
            let _ = events.send(Seen::Started { server_name: server_name(&conn), can_start_tls: conn.can_start_tls() });
            let _ = events.send(started(conn.start_tls(GO).await));
        })
    }
}

/// The size of the reply of `BigReply`: more than the send and receive buffers of a loopback socket hold together, so
/// its write waits while the client does not read.
const BIG_REPLY: usize = 64 * 1024 * 1024;

/// A handler that calls `start_tls` at once with a reply of `BIG_REPLY` bytes.
struct BigReply {
    events: mpsc::UnboundedSender<Seen>,
}

impl Handler for BigReply {
    fn serve(&self, conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let events = self.events.clone();
        Box::pin(async move {
            let _ = events.send(Seen::Started { server_name: server_name(&conn), can_start_tls: conn.can_start_tls() });
            let _ = events.send(started(conn.start_tls(&vec![b'x'; BIG_REPLY]).await));
        })
    }
}

struct AdmitAll;

impl ConnThrottle for AdmitAll {
    fn admit(&self, _: SocketAddr) -> bool {
        true
    }
}

fn limits(pending_handshakes: usize, handshake: Duration) -> ListenLimits {
    ListenLimits { max_open: 1024, max_per_peer: 1024, pending_handshakes, handshake, ..ListenLimits::mail() }
}

/// A listener on one loopback socket; the stop sender stays with the test.
fn serve(
    mode: TlsMode,
    tls: Option<MailTls>,
    limits: ListenLimits,
    handler: Arc<dyn Handler>,
) -> (Listener, SocketAddr, watch::Sender<bool>) {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (stop, watched) = watch::channel(false);
    let listener = Listener::serve(vec![socket], mode, tls, limits, Arc::new(AdmitAll), handler, watched).unwrap();
    let address = listener.local_addrs()[0];
    (listener, address, stop)
}

fn events() -> (mpsc::UnboundedSender<Seen>, mpsc::UnboundedReceiver<Seen>) {
    mpsc::unbounded_channel()
}

async fn connect(address: SocketAddr) -> TcpStream {
    within(TcpStream::connect(address)).await.unwrap().unwrap()
}

/// A TLS handshake with the server name `sni` over `tcp`.
async fn handshake(client: &Arc<ClientConfig>, sni: &str, tcp: TcpStream) -> std::io::Result<TlsStream<TcpStream>> {
    let name = ServerName::try_from(sni.to_owned()).unwrap();
    within(TlsConnector::from(client.clone()).connect(name, tcp)).await.expect("the handshake ended")
}

/// A TLS handshake for `a.test` over `tcp` that must pass.
async fn tls_client(client: &Arc<ClientConfig>, tcp: TcpStream) -> TlsStream<TcpStream> {
    let result = handshake(client, "a.test", tcp).await;
    assert!(result.is_ok(), "the TLS handshake failed: {:?}", result.as_ref().err());
    result.unwrap()
}

/// The bytes of `stream` until the end of the stream (an error of the stream also ends it).
async fn read_all(stream: &mut (impl AsyncRead + Unpin)) -> Vec<u8> {
    let bytes = within(async {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes).await;
        bytes
    })
    .await;
    assert!(bytes.is_some(), "the stream did not end");
    bytes.unwrap()
}

/// Exactly `count` bytes of `stream`, or fewer at the end of the stream.
async fn read_some(stream: &mut (impl AsyncRead + Unpin), count: usize) -> Vec<u8> {
    within(async {
        let mut bytes = vec![0_u8; count];
        let mut filled = 0;
        while filled < count {
            match stream.read(&mut bytes[filled..]).await {
                Ok(0) | Err(_) => break,
                Ok(read) => filled += read,
            }
        }
        bytes.truncate(filled);
        bytes
    })
    .await
    .expect("the bytes")
}

/// A line sent and its echo.
async fn echo(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), line: &[u8]) -> Vec<u8> {
    stream.write_all(line).await.unwrap();
    stream.flush().await.unwrap();
    read_some(stream, line.len()).await
}

async fn next(seen: &mut mpsc::UnboundedReceiver<Seen>) -> Seen {
    within(seen.recv()).await.flatten().expect("an event of the handler")
}

/// Waits until `watched` is at least `count`, and gives its value.
async fn reaches(watched: &mut watch::Receiver<usize>, count: usize) -> usize {
    let value = within(watched.wait_for(|value| *value >= count)).await.and_then(|value| value.ok().map(|value| *value));
    assert!(value.is_some(), "the count did not reach {count}: {}", *watched.borrow());
    value.unwrap()
}

#[tokio::test]
async fn places_bound_the_handshakes() {
    let (tls, _) = pki();
    let (sender, _seen) = events();
    let (listener, address, _stop) = serve(TlsMode::Implicit, Some(tls), limits(256, HOUR), Arc::new(Echo { events: sender }));
    let mut started = listener.handshakes_started();
    let mut waiting = listener.waiting_for_place();

    let mut silent = Vec::new();
    for _ in 0..256 {
        silent.push(connect(address).await);
    }
    assert_eq!(reaches(&mut started, 256).await, 256);

    let _late = connect(address).await;
    // The accept loop waits for a place; with no place it would start the 257th handshake.
    let (started_now, waiting_now) = within(async {
        tokio::select! {
            _ = waiting.wait_for(|count| *count > 0) => {}
            _ = started.wait_for(|count| *count > 256) => {}
        }
        (*started.borrow(), *waiting.borrow())
    })
    .await
    .expect("a wait for a place or a 257th handshake");
    assert_eq!(started_now, 256, "a handshake started with no place");
    assert!(waiting_now > 0, "no accept waits for a place");

    // One client closes: its handshake fails, its place comes back, and the 257th handshake starts.
    drop(silent.pop());
    assert_eq!(reaches(&mut started, 257).await, 257);
    assert_eq!(listener.counts().closed_handshake, 1);
}

#[tokio::test]
async fn the_handshake_limit_cuts_a_silent_client() {
    let (tls, client) = pki();
    let (sender, mut seen) = events();
    let (listener, address, _stop) =
        serve(TlsMode::Implicit, Some(tls.clone()), limits(8, Duration::ZERO), Arc::new(Echo { events: sender }));
    let mut silent = connect(address).await;
    assert_eq!(read_all(&mut silent).await, b"", "the end with no byte");
    let counts = listener.counts();
    assert_eq!((counts.accepted, counts.closed_handshake), (1, 1), "{counts:?}");
    assert!(seen.try_recv().is_err(), "no handler call");

    // The twin: one hour. The client connects, then does its handshake later, and its line comes back.
    let (sender, mut seen) = events();
    let (listener, address, _stop) = serve(TlsMode::Implicit, Some(tls), limits(8, HOUR), Arc::new(Echo { events: sender }));
    let tcp = connect(address).await;
    let mut started = listener.handshakes_started();
    assert_eq!(reaches(&mut started, 1).await, 1);
    let mut stream = tls_client(&client, tcp).await;
    assert_eq!(echo(&mut stream, b"later\r\n").await, b"later\r\n");
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: Some("a.test".to_owned()), can_start_tls: false });
    assert_eq!(listener.counts().closed_handshake, 0);
}

#[tokio::test]
async fn a_starttls_reply_that_the_client_does_not_read_ends_at_the_limit() {
    let (tls, client) = pki();
    let (sender, mut seen) = events();
    let (listener, address, _stop) =
        serve(TlsMode::StartTls, Some(tls.clone()), limits(1, Duration::ZERO), Arc::new(BigReply { events: sender }));
    // A small receive buffer, set before the connect: the reply does not fit, whatever the defaults of the host are.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    let _silent = within(socket.connect(address)).await.unwrap().unwrap();
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: None, can_start_tls: true });
    assert_eq!(next(&mut seen).await, Seen::Refused(ListenError::Handshake));
    assert_eq!(listener.counts().closed_handshake, 1);
    assert_eq!(*listener.handshakes_started().borrow(), 0, "a handshake started after a reply that was not read");

    // The twin: one hour. The client reads the whole reply, then its handshake passes.
    let (sender, mut seen) = events();
    let (listener, address, _stop) = serve(TlsMode::StartTls, Some(tls), limits(1, HOUR), Arc::new(BigReply { events: sender }));
    let mut tcp = connect(address).await;
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: None, can_start_tls: true });
    assert_eq!(read_some(&mut tcp, BIG_REPLY).await.len(), BIG_REPLY);
    let _stream = tls_client(&client, tcp).await;
    assert_eq!(next(&mut seen).await, Seen::Tls { server_name: Some("a.test".to_owned()), can_start_tls: false });
    assert_eq!(listener.counts().closed_handshake, 0);
}

#[tokio::test]
async fn a_starttls_with_the_longest_limit_passes() {
    // A package can give `Duration::MAX` as "no limit": the deadline of the reply and the place must not overflow.
    let (tls, client) = pki();
    let (sender, mut seen) = events();
    let (listener, address, _stop) = serve(TlsMode::StartTls, Some(tls), limits(1, Duration::MAX), Arc::new(Probe { events: sender }));
    let mut tcp = connect(address).await;
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: None, can_start_tls: true });
    assert_eq!(read_some(&mut tcp, GO.len()).await, GO);
    let _stream = tls_client(&client, tcp).await;
    assert_eq!(next(&mut seen).await, Seen::Tls { server_name: Some("a.test".to_owned()), can_start_tls: false });
    assert_eq!(listener.counts().closed_handshake, 0);
}

#[tokio::test]
async fn a_starttls_wait_for_a_handshake_place_ends_at_the_limit() {
    let (tls, client) = pki();
    let (sender, mut seen) = events();
    let (listener, address, _stop) =
        serve(TlsMode::StartTls, Some(tls.clone()), limits(1, Duration::ZERO), Arc::new(Probe { events: sender }));
    let held = listener.hold_handshake_place();
    assert!(held.is_some(), "the only place was free");
    let _client = connect(address).await;
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: None, can_start_tls: true });
    assert_eq!(next(&mut seen).await, Seen::Refused(ListenError::Handshake));
    assert_eq!(*listener.waiting_for_place().borrow(), 0, "a wait for a place did not end");
    assert_eq!(*listener.handshakes_started().borrow(), 0, "a handshake started with no place");
    assert_eq!(listener.counts().closed_handshake, 1);
    drop(held);

    // The twin: one hour. The connection waits for the place, gets it when the test lets it go, and its handshake passes.
    let (sender, mut seen) = events();
    let (listener, address, _stop) = serve(TlsMode::StartTls, Some(tls), limits(1, HOUR), Arc::new(Probe { events: sender }));
    let held = listener.hold_handshake_place();
    assert!(held.is_some(), "the only place was free");
    let mut waiting = listener.waiting_for_place();
    let mut tcp = connect(address).await;
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: None, can_start_tls: true });
    assert_eq!(read_some(&mut tcp, GO.len()).await, GO);
    assert_eq!(reaches(&mut waiting, 1).await, 1);
    drop(held);
    let _stream = tls_client(&client, tcp).await;
    assert_eq!(next(&mut seen).await, Seen::Tls { server_name: Some("a.test".to_owned()), can_start_tls: false });
    assert_eq!(listener.counts().closed_handshake, 0);
}

/// A STARTTLS exchange whose client sends `first` (with the STARTTLS line), then `later` after the handler read the
/// line; it gives the line that the handler reads in TLS and the count of dropped bytes.
async fn injection(first: &[u8], later: &[u8], wait_socket: bool) -> (Seen, u64) {
    let (tls, client) = pki();
    let (sender, mut seen) = events();
    let (listener, address, _stop) = serve(TlsMode::StartTls, Some(tls), limits(8, HOUR), StartTls::handler(sender, wait_socket));
    let mut tcp = connect(address).await;
    tcp.write_all(first).await.unwrap();
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: None, can_start_tls: true });
    assert_eq!(next(&mut seen).await, Seen::Line(b"STARTTLS\r\n".to_vec()));
    if !later.is_empty() {
        tcp.write_all(later).await.unwrap();
    }
    assert_eq!(read_some(&mut tcp, 8).await, b"220 go\r\n");
    let mut stream = tls_client(&client, tcp).await;
    stream.write_all(b"NOOP\r\n").await.unwrap();
    stream.flush().await.unwrap();
    assert_eq!(next(&mut seen).await, Seen::Tls { server_name: Some("a.test".to_owned()), can_start_tls: false });
    let line = next(&mut seen).await;
    assert_eq!(read_some(&mut stream, 8).await, b"250 ok\r\n");
    (line, listener.counts().dropped_before_tls)
}

#[tokio::test]
async fn bytes_before_the_handshake_are_dropped() {
    // One write: the injected line is in the buffer of `Conn` (or still in the socket) when the handler starts TLS.
    let (line, dropped) = injection(b"STARTTLS\r\nRCPT TO:<x>\r\n", b"", false).await;
    assert_eq!(line, Seen::Line(b"NOOP\r\n".to_vec()), "the injected line reached the handler");
    assert_eq!(dropped, b"RCPT TO:<x>\r\n".len() as u64);

    // The injected line is in the socket only: `try_read` (fact B3) drops it.
    let (line, dropped) = injection(b"STARTTLS\r\n", b"RCPT TO:<x>\r\n", true).await;
    assert_eq!(line, Seen::Line(b"NOOP\r\n".to_vec()), "the injected line reached the handler");
    assert_eq!(dropped, b"RCPT TO:<x>\r\n".len() as u64);

    // The twin: a client that sends nothing before the handshake has nothing dropped.
    let (line, dropped) = injection(b"STARTTLS\r\n", b"", false).await;
    assert_eq!(line, Seen::Line(b"NOOP\r\n".to_vec()));
    assert_eq!(dropped, 0);
}

#[tokio::test]
async fn a_second_starttls_is_refused() {
    let (tls, client) = pki();

    // A STARTTLS connection: TLS starts once; the second `start_tls` is `AlreadyTls`.
    let (sender, mut seen) = events();
    let (_listener, address, _stop) = serve(TlsMode::StartTls, Some(tls.clone()), limits(8, HOUR), StartTls::handler(sender, false));
    let mut tcp = connect(address).await;
    tcp.write_all(b"STARTTLS\r\n").await.unwrap();
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: None, can_start_tls: true });
    assert_eq!(next(&mut seen).await, Seen::Line(b"STARTTLS\r\n".to_vec()));
    assert_eq!(read_some(&mut tcp, 8).await, b"220 go\r\n");
    let mut stream = tls_client(&client, tcp).await;
    stream.write_all(b"NOOP\r\n").await.unwrap();
    stream.flush().await.unwrap();
    assert_eq!(next(&mut seen).await, Seen::Tls { server_name: Some("a.test".to_owned()), can_start_tls: false });
    assert_eq!(next(&mut seen).await, Seen::Line(b"NOOP\r\n".to_vec()));
    assert_eq!(next(&mut seen).await, Seen::Refused(ListenError::AlreadyTls));
    assert_eq!(read_some(&mut stream, 8).await, b"250 ok\r\n");
    assert_eq!(read_all(&mut stream).await, b"", "a refusal wrote the reply");

    // An `Implicit` connection is TLS, but its listener is not a STARTTLS listener.
    let (sender, mut seen) = events();
    let (_listener, address, _stop) = serve(TlsMode::Implicit, Some(tls), limits(8, HOUR), Arc::new(Probe { events: sender }));
    let mut stream = tls_client(&client, connect(address).await).await;
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: Some("a.test".to_owned()), can_start_tls: false });
    assert_eq!(next(&mut seen).await, Seen::Refused(ListenError::NotStartTls));
    assert_eq!(read_all(&mut stream).await, b"", "a refusal wrote the reply");

    // A `StartTls` listener with no `MailTls` offers no STARTTLS.
    let (sender, mut seen) = events();
    let (_listener, address, _stop) = serve(TlsMode::StartTls, None, limits(8, HOUR), Arc::new(Probe { events: sender }));
    let mut tcp = connect(address).await;
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: None, can_start_tls: false });
    assert_eq!(next(&mut seen).await, Seen::Refused(ListenError::NoTls));
    assert_eq!(read_all(&mut tcp).await, b"", "a refusal wrote the reply");
}

/// The client end of a STARTTLS exchange whose reply is longer than what the sockets hold: it reads the first
/// `GO.len()` bytes of the reply, then starts TLS at once. This stream skips the rest of the reply before the TLS
/// layer reads. So the ClientHello is sent while the server still writes the reply.
struct SkipReply {
    tcp: TcpStream,
    skip: usize,
}

impl AsyncRead for SkipReply {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        while this.skip > 0 {
            let mut chunk = [0_u8; 4096];
            let length = this.skip.min(chunk.len());
            let mut skipped = ReadBuf::new(&mut chunk[..length]);
            ready!(Pin::new(&mut this.tcp).poll_read(context, &mut skipped))?;
            if skipped.filled().is_empty() {
                return Poll::Ready(Ok(()));
            }
            this.skip -= skipped.filled().len();
        }
        Pin::new(&mut this.tcp).poll_read(context, buf)
    }
}

impl AsyncWrite for SkipReply {
    fn poll_write(self: Pin<&mut Self>, context: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().tcp).poll_write(context, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().tcp).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().tcp).poll_shutdown(context)
    }
}

#[tokio::test]
async fn a_client_hello_after_the_reply_is_kept() {
    // A reply of 16 MiB does not fit in the socket buffers: the server waits in its write of the reply while the
    // client reads the start of the reply and sends its ClientHello. The drop comes before the reply, so the
    // ClientHello is not dropped. A drop after the reply would read and drop it.
    let mut reply = GO.to_vec();
    reply.resize(16 << 20, b' ');
    let (tls, client) = pki();
    let (sender, mut seen) = events();
    let handler = Arc::new(StartTls { events: sender, wait_socket: false, reply: reply.clone().into() });
    let (listener, address, _stop) = serve(TlsMode::StartTls, Some(tls), limits(8, HOUR), handler);
    let mut tcp = connect(address).await;
    tcp.write_all(b"STARTTLS\r\n").await.unwrap();
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: None, can_start_tls: true });
    assert_eq!(next(&mut seen).await, Seen::Line(b"STARTTLS\r\n".to_vec()));
    assert_eq!(read_some(&mut tcp, GO.len()).await, GO);

    let name = ServerName::try_from("a.test").unwrap();
    let connect = TlsConnector::from(client).connect(name, SkipReply { tcp, skip: reply.len() - GO.len() });
    let stream = within(connect).await;
    assert!(matches!(stream, Some(Ok(_))), "the TLS handshake after the reply did not pass: {:?}", stream.map(Result::err));
    let mut stream = stream.unwrap().unwrap();
    stream.write_all(b"NOOP\r\n").await.unwrap();
    stream.flush().await.unwrap();
    assert_eq!(next(&mut seen).await, Seen::Tls { server_name: Some("a.test".to_owned()), can_start_tls: false });
    assert_eq!(next(&mut seen).await, Seen::Line(b"NOOP\r\n".to_vec()));
    assert_eq!(listener.counts().dropped_before_tls, 0);
}

#[tokio::test]
async fn implicit_tls_reaches_the_handler() {
    let (tls, client) = pki();
    let (sender, mut seen) = events();
    let (listener, address, _stop) = serve(TlsMode::Implicit, Some(tls), limits(8, HOUR), Arc::new(Echo { events: sender }));

    // A plain client: its text is not a TLS handshake.
    let mut plain = connect(address).await;
    plain.write_all(b"EHLO plain\r\n").await.unwrap();
    let _ = read_all(&mut plain).await;
    let counts = listener.counts();
    assert_eq!((counts.accepted, counts.closed_handshake), (1, 1), "{counts:?}");
    assert!(seen.try_recv().is_err(), "a plain client reached the handler");

    // The twin: a TLS client reaches the handler, which sees the server name.
    let mut stream = tls_client(&client, connect(address).await).await;
    assert_eq!(echo(&mut stream, b"EHLO tls\r\n").await, b"EHLO tls\r\n");
    assert_eq!(next(&mut seen).await, Seen::Started { server_name: Some("a.test".to_owned()), can_start_tls: false });
    assert_eq!(listener.counts().closed_handshake, 1);
}

/// A copy of the level of the target `rustls` in the binary (`error`, from the hold table `ferrobase_log::held`), as
/// an `EnvFilter` directive; it is not the binary's hold layer itself. rustls writes `warn` lines with bytes of the client.
const BINARY_FILTER: &str = "trace,rustls=error";

/// A shared buffer that the log subscriber of a test writes to.
#[derive(Clone, Default)]
struct Buffer(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The log lines of `work` under the filter `filter`. The `log` records of rustls reach the subscriber through the
/// bridge that `try_init` installs (the binary installs it the same way). The test runtime has one thread, so each
/// task of the listener writes to this subscriber.
async fn logged<T>(filter: &str, work: impl Future<Output = T>) -> (Vec<String>, T) {
    use tracing_subscriber::util::SubscriberInitExt;
    let _ = tracing_subscriber::registry().try_init();
    ferrobase_testlog::keep_call_sites_open();
    let buffer = Buffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let output = work.await;
    drop(guard);
    let text = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    (text.lines().map(str::to_owned).collect(), output)
}

/// The ClientHello of a client for `name` with the bytes of the name changed to `sent` (of the same length): a client
/// can send a server name that is not a DNS name. The ClientHello has no MAC, so the change keeps it whole.
fn client_hello(client: &Arc<ClientConfig>, name: &str, sent: &str) -> Vec<u8> {
    assert_eq!(name.len(), sent.len());
    let mut connection = rustls::ClientConnection::new(client.clone(), ServerName::try_from(name.to_owned()).unwrap()).unwrap();
    let mut hello = Vec::new();
    while connection.wants_write() {
        connection.write_tls(&mut hello).unwrap();
    }
    let at: Vec<usize> = hello.windows(name.len()).enumerate().filter(|(_, window)| *window == name.as_bytes()).map(|(at, _)| at).collect();
    assert_eq!(at.len(), 1, "the name is in the ClientHello one time");
    hello[at[0]..at[0] + name.len()].copy_from_slice(sent.as_bytes());
    hello
}

/// A client that sends `hello` and closes its side; it gives the count of failed handshakes after the server closed.
async fn send_hello(listener: &Listener, address: SocketAddr, hello: &[u8]) -> u64 {
    let mut tcp = connect(address).await;
    tcp.write_all(hello).await.unwrap();
    let _ = tcp.shutdown().await;
    let _ = read_all(&mut tcp).await;
    listener.counts().closed_handshake
}

/// The checks of spec 8.1 on the lines of one failed handshake: one `debug` line of the layer, no line above `debug`,
/// and no line that holds `client_text`.
fn one_debug_line(lines: &[String], client_text: &str) {
    assert!(!lines.is_empty());
    let failed: Vec<_> = lines.iter().filter(|line| line.contains("listen_handshake_failed")).collect();
    assert_eq!(failed.len(), 1, "{lines:#?}");
    assert!(failed[0].contains("DEBUG"), "{}", failed[0]);
    for line in lines {
        assert!(!line.contains(client_text), "a text of the client in a log line: {line}");
        assert!(!line.contains(" WARN ") && !line.contains(" ERROR "), "a line above debug: {line}");
    }
}

#[tokio::test]
async fn a_failed_handshake_is_one_debug_line() {
    let (tls, client) = pki();
    let (sender, mut seen) = events();
    let (listener, address, _stop) = serve(TlsMode::Implicit, Some(tls), limits(8, HOUR), Arc::new(Echo { events: sender }));

    // `c.test` has no certificate: the handshake aborts.
    let (lines, failed) = logged(BINARY_FILTER, async {
        assert!(handshake(&client, "c.test", connect(address).await).await.is_err());
        listener.counts().closed_handshake
    })
    .await;
    assert_eq!(failed, 1);
    one_debug_line(&lines, "c.test");

    // A server name that is not a DNS name: rustls writes it in a `warn` line, which the filter of the binary holds.
    let hello = client_hello(&client, "abcdefghij.test", "sni!marker!test");
    let (lines, failed) = logged(BINARY_FILTER, send_hello(&listener, address, &hello)).await;
    assert_eq!(failed, 2);
    one_debug_line(&lines, "sni!marker");

    // The twin: with no filter for rustls, its `warn` line holds the name that the client sent.
    let (lines, failed) = logged("trace", send_hello(&listener, address, &hello)).await;
    assert_eq!(failed, 3);
    assert!(lines.iter().any(|line| line.contains(" WARN ") && line.contains("sni!marker")), "{lines:#?}");
    assert!(seen.try_recv().is_err(), "a failed handshake reached the handler");
}

/// What [`FrontCheck`] tells the test: the TLS facts, `can_start_tls`, and the error of `start_tls`.
#[derive(Debug)]
struct FrontFacts {
    tls: Option<ferrobase_listen::TlsInfo>,
    can_start_tls: bool,
    start_tls: Option<ListenError>,
}

/// A handler that tells the facts of its connection. On a connection with TLS facts it calls `start_tls` too.
struct FrontCheck {
    events: mpsc::UnboundedSender<FrontFacts>,
}

impl Handler for FrontCheck {
    fn serve(&self, conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let events = self.events.clone();
        Box::pin(async move {
            let (tls, can_start_tls) = (conn.tls().cloned(), conn.can_start_tls());
            // A plain connection does not start TLS: its handshake would wait for a client that sends no ClientHello.
            let start_tls = match tls {
                Some(_) => conn.start_tls(GO).await.err(),
                None => None,
            };
            let _ = events.send(FrontFacts { tls, can_start_tls, start_tls });
        })
    }
}

/// C30 (plan 9-3, ruling 33) [Security]: a connection whose STARTTLS the front ran is TLS for the handler of a `StartTls`
/// listener that has a TLS configuration: `tls()` has `terminated_in_front`, `started_in_front` and the name of the
/// front, `can_start_tls()` is false, and `start_tls` is refused with `AlreadyTls` and writes no byte. The twins: implicit
/// TLS of a front has `started_in_front: false`, and a plain connection of the same listener can start TLS. Mutations:
/// `TlsInfo::in_front` that drops `started` fails the first case; `can_start_tls` with no check of the TLS facts fails
/// it too.
#[tokio::test]
async fn c30_front_started_tls_is_tls_for_the_handler() {
    let (tls, _client) = pki();
    let (events, mut seen) = mpsc::unbounded_channel();
    let local: SocketAddr = "0.0.0.0:587".parse().unwrap();
    let (connections, source) = ferrobase_listen::ChannelAccept::channel(local, 4);
    let (_stop, watched) = watch::channel(false);
    let _listener = Listener::serve_from(
        vec![Box::new(source)],
        TlsMode::StartTls,
        Some(tls),
        limits(8, HOUR),
        Arc::new(AdmitAll),
        Arc::new(FrontCheck { events }),
        watched,
    );
    let peer: SocketAddr = "203.0.113.7:50123".parse().unwrap();
    // The case `(true, None)` cannot come from a shard (its `deliver` makes a `FrontTls` only for a name); it checks the
    // layer for a front that sends no name.
    for (started, name) in [(true, Some("mail.example.test")), (false, Some("mail.example.test")), (true, None)] {
        let (mut client, server) = tokio::io::duplex(1024);
        let front_tls = Some(ferrobase_listen::FrontTls { server_name: name.map(str::to_owned), started });
        connections.send(ferrobase_listen::Accepted { stream: Box::new(server), peer, front_tls }).await.unwrap();
        let facts = within(seen.recv()).await.flatten().expect("the facts of the connection");
        let info = facts.tls.expect("TLS facts");
        assert_eq!(info.server_name.as_deref(), name, "{started}");
        assert!(info.terminated_in_front, "{info:?}");
        assert_eq!(info.started_in_front, started, "{info:?}");
        assert!(!facts.can_start_tls, "a front TLS connection offers STARTTLS: {info:?}");
        assert_eq!(facts.start_tls, Some(ListenError::AlreadyTls));
        let mut rest = Vec::new();
        within(client.read_to_end(&mut rest)).await.unwrap().unwrap();
        assert!(rest.is_empty(), "a refused STARTTLS wrote: {rest:?}");
    }

    let (_client, server) = tokio::io::duplex(1024);
    connections.send(ferrobase_listen::Accepted { stream: Box::new(server), peer, front_tls: None }).await.unwrap();
    let facts = within(seen.recv()).await.flatten().expect("the facts of the plain connection");
    assert_eq!(facts.tls, None);
    assert!(facts.can_start_tls, "a plain connection of a StartTls listener with TLS can start TLS");
}
