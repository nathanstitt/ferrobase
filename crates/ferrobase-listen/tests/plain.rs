//! The plain connections of the listen layer (Task 4 of plan mail-1a, tests P1-P8): the handler, the caps, the
//! throttle and its order after the caps, the idle limit, the stop, the line limit, one cap for two sockets, and the
//! log lines. Each socket binds `127.0.0.1:0`. No test sleeps: each waits on an event of the handler or on the client
//! stream. `HANG_GUARD` bounds a wait on a failure path only. M6 of plan 9-1 (Task 8): each test passes with the generic
//! `Accept`, and a stream that is not TCP, from a front that ended its TLS, reaches the handler with its facts.
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ferrobase_listen::{
    Accepted, ChannelAccept, Conn, ConnThrottle, FrontTls, Handler, ListenError, ListenLimits, Listener, ListenerCounts, TlsMode,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};

/// The longest wait of a step; a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);

const HOUR: Duration = Duration::from_secs(3600);

/// The result of `future`, or `None` when it did not end within `HANG_GUARD` (a failure path only).
async fn within<T>(future: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(HANG_GUARD, future).await.ok()
}

/// What a test handler tells the test.
#[derive(Debug)]
enum Seen {
    Started { peer: SocketAddr, local: SocketAddr, tls: bool },
    Ended(Result<(), ListenError>),
}

/// A handler that echoes each line, with an idle limit when it is given one.
struct Echo {
    events: mpsc::UnboundedSender<Seen>,
    idle: Option<(Duration, &'static [u8])>,
    max: usize,
}

impl Echo {
    fn handler(idle: Option<(Duration, &'static [u8])>, max: usize) -> (Arc<dyn Handler>, mpsc::UnboundedReceiver<Seen>) {
        let (events, seen) = mpsc::unbounded_channel();
        (Arc::new(Echo { events, idle, max }), seen)
    }
}

impl Handler for Echo {
    fn serve(&self, mut conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let events = self.events.clone();
        let idle = self.idle;
        let max = self.max;
        Box::pin(async move {
            let _ = events.send(Seen::Started { peer: conn.peer(), local: conn.local(), tls: conn.tls().is_some() });
            if let Some((limit, close)) = idle {
                conn.read_idle(limit, close);
            }
            let ended = loop {
                match conn.read_line(max).await {
                    Ok(Some(line)) => {
                        if conn.write_all(&line).await.is_err() {
                            break Ok(());
                        }
                    }
                    Ok(None) => break Ok(()),
                    Err(error) => break Err(error),
                }
            };
            // The place of the caps comes back before the test hears of the end.
            drop(conn);
            let _ = events.send(Seen::Ended(ended));
        })
    }
}

/// A handler that waits for the stop and then writes `bye`; or, when `stubborn`, never ends.
struct Waiter {
    events: mpsc::UnboundedSender<Seen>,
    stubborn: bool,
}

impl Waiter {
    fn handler(stubborn: bool) -> (Arc<dyn Handler>, mpsc::UnboundedReceiver<Seen>) {
        let (events, seen) = mpsc::unbounded_channel();
        (Arc::new(Waiter { events, stubborn }), seen)
    }
}

impl Handler for Waiter {
    fn serve(&self, mut conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let events = self.events.clone();
        let stubborn = self.stubborn;
        Box::pin(async move {
            let _ = events.send(Seen::Started { peer: conn.peer(), local: conn.local(), tls: false });
            if stubborn {
                std::future::pending::<()>().await;
            }
            let mut stopping = conn.stopping();
            let _ = stopping.wait_for(|stopping| *stopping).await;
            let _ = conn.write_all(b"bye\r\n").await;
            drop(conn);
            let _ = events.send(Seen::Ended(Ok(())));
        })
    }
}

struct AdmitAll;

impl ConnThrottle for AdmitAll {
    fn admit(&self, _: SocketAddr) -> bool {
        true
    }
}

/// A throttle that refuses its call number `refuse` (from 1) and counts its calls.
struct Counting {
    calls: AtomicUsize,
    refuse: usize,
}

impl Counting {
    fn new(refuse: usize) -> Arc<Counting> {
        Arc::new(Counting { calls: AtomicUsize::new(0), refuse })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ConnThrottle for Counting {
    fn admit(&self, _: SocketAddr) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst) + 1 != self.refuse
    }
}

fn bound() -> std::net::TcpListener {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap()
}

fn limits(max_open: usize, max_per_peer: usize) -> ListenLimits {
    ListenLimits { max_open, max_per_peer, ..ListenLimits::mail() }
}

/// A plain listener; the stop sender stays with the test.
fn serve(
    sockets: Vec<std::net::TcpListener>,
    limits: ListenLimits,
    throttle: Arc<dyn ConnThrottle>,
    handler: Arc<dyn Handler>,
) -> (Listener, watch::Sender<bool>) {
    let (stop, watched) = watch::channel(false);
    let listener = Listener::serve(sockets, TlsMode::Plain, None, limits, throttle, handler, watched).unwrap();
    (listener, stop)
}

async fn connect(address: SocketAddr) -> TcpStream {
    within(TcpStream::connect(address)).await.unwrap().unwrap()
}

/// The bytes of `client` until the end of the stream (an error of the stream also ends it).
async fn read_all(client: &mut TcpStream) -> Option<Vec<u8>> {
    within(async {
        let mut bytes = Vec::new();
        let _ = client.read_to_end(&mut bytes).await;
        bytes
    })
    .await
}

/// At most `count` bytes of `client`: fewer at the end of the stream.
async fn read_some(client: &mut TcpStream, count: usize) -> Option<Vec<u8>> {
    within(async {
        let mut bytes = vec![0_u8; count];
        let mut filled = 0;
        while filled < count {
            match client.read(&mut bytes[filled..]).await {
                Ok(0) | Err(_) => break,
                Ok(read) => filled += read,
            }
        }
        bytes.truncate(filled);
        bytes
    })
    .await
}

/// What a connection that a check refuses reads: the client sends nothing and closes its side, so a connection that
/// the handler got instead ends too, and the counts tell the two apart.
async fn refused(address: SocketAddr) -> Option<Vec<u8>> {
    let mut client = connect(address).await;
    let _ = client.shutdown().await;
    read_all(&mut client).await
}

/// A line sent and its echo.
async fn echo(client: &mut TcpStream, line: &[u8]) -> Option<Vec<u8>> {
    client.write_all(line).await.ok()?;
    read_some(client, line.len()).await
}

async fn next(seen: &mut mpsc::UnboundedReceiver<Seen>) -> Seen {
    within(seen.recv()).await.flatten().expect("an event of the handler")
}

async fn started(seen: &mut mpsc::UnboundedReceiver<Seen>) {
    let event = next(seen).await;
    assert!(matches!(event, Seen::Started { .. }), "{event:?}");
}

async fn ended(seen: &mut mpsc::UnboundedReceiver<Seen>) -> Result<(), ListenError> {
    match next(seen).await {
        Seen::Ended(result) => result,
        other => panic!("not an end: {other:?}"),
    }
}

#[tokio::test]
async fn a_plain_connection_reaches_the_handler() {
    let (handler, mut seen) = Echo::handler(None, 1024);
    let (listener, _stop) = serve(vec![bound()], limits(8, 8), Arc::new(AdmitAll), handler);
    let addresses = listener.local_addrs();
    assert_eq!(addresses.len(), 1);
    let mut client = connect(addresses[0]).await;

    assert_eq!(echo(&mut client, b"hello\r\n").await.as_deref(), Some(&b"hello\r\n"[..]));
    let event = next(&mut seen).await;
    let Seen::Started { peer, local, tls } = event else { panic!("not a start: {event:?}") };
    assert_eq!(peer, client.local_addr().unwrap());
    assert_eq!(local, client.peer_addr().unwrap());
    assert!(!tls, "a plain connection has no TLS facts");
    assert_eq!(listener.counts().accepted, 1);
}

#[tokio::test]
async fn over_the_caps_closes_with_no_byte() {
    // The cap of one peer: 1.
    let (handler, mut seen) = Echo::handler(None, 1024);
    let (listener, _stop) = serve(vec![bound()], limits(2, 1), Arc::new(AdmitAll), handler);
    let address = listener.local_addrs()[0];
    let _first = connect(address).await;
    started(&mut seen).await;
    assert_eq!(refused(address).await.as_deref(), Some(&b""[..]), "no byte");
    let counts = listener.counts();
    assert_eq!((counts.refused_peer, counts.refused_open, counts.accepted, counts.open), (1, 0, 1, 1), "{counts:?}");

    // The cap of the listener: 2, with 3 for one peer. After one connection closes, a new one passes.
    let (handler, mut seen) = Echo::handler(None, 1024);
    let (listener, _stop) = serve(vec![bound()], limits(2, 3), Arc::new(AdmitAll), handler);
    let address = listener.local_addrs()[0];
    let first = connect(address).await;
    started(&mut seen).await;
    let _second = connect(address).await;
    started(&mut seen).await;
    assert_eq!(refused(address).await.as_deref(), Some(&b""[..]), "no byte");
    let counts = listener.counts();
    assert_eq!((counts.refused_open, counts.refused_peer, counts.accepted), (1, 0, 2), "{counts:?}");
    drop(first);
    assert_eq!(ended(&mut seen).await, Ok(()));
    let mut fourth = connect(address).await;
    assert_eq!(echo(&mut fourth, b"again\r\n").await.as_deref(), Some(&b"again\r\n"[..]));
    let counts = listener.counts();
    assert_eq!((counts.refused_open, counts.accepted, counts.open), (1, 3, 2), "{counts:?}");
}

#[tokio::test]
async fn the_throttle_refuses_with_no_byte() {
    let (handler, mut seen) = Echo::handler(None, 1024);
    let throttle = Counting::new(2);
    let (listener, _stop) = serve(vec![bound()], limits(8, 1), throttle.clone(), handler);
    let address = listener.local_addrs()[0];

    // Call 1 of the throttle admits the first connection.
    let first = connect(address).await;
    started(&mut seen).await;
    assert_eq!(throttle.calls(), 1);
    // Over the cap of the peer: the cap refuses it, and the throttle is not called (ruling 9).
    assert_eq!(refused(address).await.as_deref(), Some(&b""[..]));
    assert_eq!((listener.counts().refused_peer, throttle.calls()), (1, 1), "the cap comes before the throttle");
    drop(first);
    assert_eq!(ended(&mut seen).await, Ok(()));

    // Call 2 refuses, with no byte; call 3 admits.
    assert_eq!(refused(address).await.as_deref(), Some(&b""[..]), "no byte");
    let counts = listener.counts();
    assert_eq!((counts.refused_throttle, counts.accepted, throttle.calls()), (1, 1, 2), "{counts:?}");
    let mut third = connect(address).await;
    assert_eq!(echo(&mut third, b"passes\r\n").await.as_deref(), Some(&b"passes\r\n"[..]));
    assert_eq!((listener.counts().accepted, throttle.calls()), (2, 3));
}

#[tokio::test]
async fn the_idle_limit_closes_with_the_text() {
    let (handler, mut seen) = Echo::handler(Some((Duration::ZERO, b"421 idle\r\n")), 1024);
    let (listener, _stop) = serve(vec![bound()], limits(8, 8), Arc::new(AdmitAll), handler);
    let mut client = connect(listener.local_addrs()[0]).await;
    assert_eq!(read_all(&mut client).await.as_deref(), Some(&b"421 idle\r\n"[..]), "the close text, then the end");
    started(&mut seen).await;
    assert_eq!(ended(&mut seen).await, Err(ListenError::Idle));
    assert_eq!(listener.counts().closed_idle, 1);

    // The twin: one hour, and the line comes back.
    let (handler, mut seen) = Echo::handler(Some((HOUR, b"421 idle\r\n")), 1024);
    let (listener, _stop) = serve(vec![bound()], limits(8, 8), Arc::new(AdmitAll), handler);
    let mut client = connect(listener.local_addrs()[0]).await;
    started(&mut seen).await;
    assert_eq!(echo(&mut client, b"still here\r\n").await.as_deref(), Some(&b"still here\r\n"[..]));
    assert_eq!(listener.counts().closed_idle, 0);
}

#[tokio::test]
async fn the_stop_waits_for_grace() {
    // A handler that ends at the stop: `stop` returns after it ended.
    let (handler, mut seen) = Waiter::handler(false);
    let (listener, _stop) = serve(vec![bound()], limits(8, 8), Arc::new(AdmitAll), handler);
    let mut client = connect(listener.local_addrs()[0]).await;
    started(&mut seen).await;
    let counts = within(listener.stop(HOUR)).await;
    assert_eq!(counts.map(|counts| counts.closed_stop), Some(0), "the stop ended");
    assert!(matches!(seen.try_recv(), Ok(Seen::Ended(Ok(())))), "the handler ended before the stop returned");
    assert_eq!(read_all(&mut client).await.as_deref(), Some(&b"bye\r\n"[..]));

    // A handler that never ends: a grace of zero aborts it.
    let (handler, mut seen) = Waiter::handler(true);
    let (listener, _stop) = serve(vec![bound()], limits(8, 8), Arc::new(AdmitAll), handler);
    let mut client = connect(listener.local_addrs()[0]).await;
    started(&mut seen).await;
    let counts = within(listener.stop(Duration::ZERO)).await;
    assert_eq!(counts.map(|counts| (counts.closed_stop, counts.open)), Some((1, 0)), "aborted, and its place came back");
    assert_eq!(read_all(&mut client).await.as_deref(), Some(&b""[..]));
}

/// A connection after the stop: the accepts ended, so no handler gets it.
async fn not_served(address: SocketAddr, listener: &Listener, seen: &mut mpsc::UnboundedReceiver<Seen>, accepted: u64) {
    // The closed socket refuses the connect; a connect that a backlog took ends with no byte.
    if let Ok(mut late) = within(TcpStream::connect(address)).await.expect("the connect ended") {
        assert_eq!(read_all(&mut late).await.as_deref(), Some(&b""[..]), "a connection after the stop was served");
    }
    assert_eq!(listener.counts().accepted, accepted);
    assert!(seen.try_recv().is_err(), "no handler started after the stop");
}

#[tokio::test]
async fn the_stop_watch_of_the_owner_waits_for_grace() {
    // One hour of grace: the handler ends at the stop and writes `bye`; nothing is aborted.
    let (handler, mut seen) = Waiter::handler(false);
    let (listener, stop) = serve(vec![bound()], ListenLimits { grace: HOUR, ..limits(8, 8) }, Arc::new(AdmitAll), handler);
    let address = listener.local_addrs()[0];
    let mut client = connect(address).await;
    started(&mut seen).await;
    stop.send_replace(true);
    assert_eq!(read_all(&mut client).await.as_deref(), Some(&b"bye\r\n"[..]));
    assert_eq!(ended(&mut seen).await, Ok(()));
    assert_eq!(listener.counts().closed_stop, 0);
    not_served(address, &listener, &mut seen, 1).await;

    // A grace of zero: a handler that never ends is aborted, and its client reads the end with no byte.
    let (handler, mut seen) = Waiter::handler(true);
    let (listener, stop) = serve(vec![bound()], ListenLimits { grace: Duration::ZERO, ..limits(8, 8) }, Arc::new(AdmitAll), handler);
    let address = listener.local_addrs()[0];
    let mut client = connect(address).await;
    started(&mut seen).await;
    stop.send_replace(true);
    assert_eq!(read_all(&mut client).await.as_deref(), Some(&b""[..]), "aborted");
    let counts = listener.counts();
    assert_eq!((counts.closed_stop, counts.open), (1, 0), "{counts:?}");
    not_served(address, &listener, &mut seen, 1).await;
}

#[test]
fn the_default_grace_is_five_seconds() {
    assert_eq!(ListenLimits::mail().grace, Duration::from_secs(5));
    assert_eq!(ferrobase_listen::DEFAULT_GRACE, Duration::from_secs(5));
}

#[tokio::test]
async fn a_line_too_long() {
    let (handler, mut seen) = Echo::handler(None, 8);
    let (listener, _stop) = serve(vec![bound()], limits(8, 8), Arc::new(AdmitAll), handler);
    let address = listener.local_addrs()[0];
    let mut client = connect(address).await;
    client.write_all(b"123456789").await.unwrap();
    started(&mut seen).await;
    assert_eq!(ended(&mut seen).await, Err(ListenError::LineTooLong));

    // The twin: a line of 8 bytes with its `\n` passes.
    let mut client = connect(address).await;
    started(&mut seen).await;
    assert_eq!(echo(&mut client, b"123456\r\n").await.as_deref(), Some(&b"123456\r\n"[..]));
}

#[tokio::test]
async fn two_sockets_share_one_cap() {
    let (handler, mut seen) = Echo::handler(None, 1024);
    let (listener, _stop) = serve(vec![bound(), bound()], limits(1, 8), Arc::new(AdmitAll), handler);
    let addresses = listener.local_addrs();
    assert_eq!(addresses.len(), 2);
    assert_ne!(addresses[0], addresses[1]);
    let mut first = connect(addresses[0]).await;
    started(&mut seen).await;
    assert_eq!(refused(addresses[1]).await.as_deref(), Some(&b""[..]), "no byte");
    assert_eq!(listener.counts().refused_open, 1);

    // The twin: when the first closes, the second socket admits a connection.
    let _ = first.shutdown().await;
    assert_eq!(read_all(&mut first).await.as_deref(), Some(&b""[..]));
    assert_eq!(ended(&mut seen).await, Ok(()));
    let mut second = connect(addresses[1]).await;
    assert_eq!(echo(&mut second, b"other\r\n").await.as_deref(), Some(&b"other\r\n"[..]));
    assert_eq!(listener.counts(), ListenerCounts { open: 1, accepted: 2, refused_open: 1, ..ListenerCounts::default() });
}

#[tokio::test]
async fn no_log_line_holds_a_byte() {
    ferrobase_testlog::keep_call_sites_open();
    let log = ferrobase_testlog::Capturing::start();
    let (handler, mut seen) = Echo::handler(Some((HOUR, b"421 idle\r\n")), 1024);
    let throttle = Counting::new(2);
    let (listener, _stop) = serve(vec![bound()], limits(8, 1), throttle, handler);
    let address = listener.local_addrs()[0];

    let mut client = connect(address).await;
    started(&mut seen).await;
    assert_eq!(echo(&mut client, b"secret-word\r\n").await.as_deref(), Some(&b"secret-word\r\n"[..]));
    // A refusal of the cap and a refusal of the throttle write lines with the peer.
    assert_eq!(refused(address).await.as_deref(), Some(&b""[..]));
    drop(client);
    assert_eq!(ended(&mut seen).await, Ok(()));
    assert_eq!(refused(address).await.as_deref(), Some(&b""[..]));
    let counts = listener.counts();
    assert_eq!((counts.refused_peer, counts.refused_throttle), (1, 1), "{counts:?}");

    let events = log.all();
    assert!(!events.is_empty());
    for event in &events {
        let text = format!("{event:?}");
        assert!(!text.contains("secret"), "a byte of the connection in a log line: {text}");
    }
    let with_peer: Vec<_> = events.iter().filter(|event| format!("{event:?}").contains("127.0.0.1")).collect();
    assert!(with_peer.len() >= 3, "the accept, the cap and the throttle name the peer: {events:?}");
    for event in with_peer {
        assert_eq!(event.level, tracing::Level::DEBUG, "a peer address above debug: {event:?}");
    }
}

#[tokio::test]
async fn the_tls_modes_with_no_tls() {
    let (handler, _seen) = Echo::handler(None, 1024);
    let (_stop, watched) = watch::channel(false);
    let implicit = Listener::serve(vec![bound()], TlsMode::Implicit, None, limits(8, 8), Arc::new(AdmitAll), handler, watched);
    assert_eq!(implicit.err(), Some(ListenError::NoTls));

    // A `StartTls` listener with no TLS offers no STARTTLS, and a `Plain` one is not a STARTTLS listener.
    for (mode, error) in [(TlsMode::StartTls, ListenError::NoTls), (TlsMode::Plain, ListenError::NotStartTls)] {
        let (events, mut seen) = mpsc::unbounded_channel();
        let handler: Arc<dyn Handler> = Arc::new(StartTlsProbe { events });
        let (_stop, watched) = watch::channel(false);
        let listener = Listener::serve(vec![bound()], mode, None, limits(8, 8), Arc::new(AdmitAll), handler, watched).unwrap();
        let mut client = connect(listener.local_addrs()[0]).await;
        assert_eq!(within(seen.recv()).await.flatten(), Some((false, error)), "{mode:?}");
        assert_eq!(read_all(&mut client).await.as_deref(), Some(&b""[..]), "a refusal wrote the reply: {mode:?}");
    }
}

/// A handler that tells `can_start_tls` and the error of `start_tls`.
struct StartTlsProbe {
    events: mpsc::UnboundedSender<(bool, ListenError)>,
}

impl Handler for StartTlsProbe {
    fn serve(&self, conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let events = self.events.clone();
        Box::pin(async move {
            let can = conn.can_start_tls();
            if let Err(error) = conn.start_tls(b"220 go\r\n").await {
                let _ = events.send((can, error));
            }
        })
    }
}

/// What a handler of a front connection tells the test: the peer, the local address, the TLS facts, and the error of
/// `start_tls`.
#[derive(Debug)]
struct FrontSeen {
    peer: SocketAddr,
    local: SocketAddr,
    tls: Option<ferrobase_listen::TlsInfo>,
    start_tls: Option<ListenError>,
}

/// A handler that writes `front` and tells the facts of its connection.
struct FrontProbe {
    events: mpsc::UnboundedSender<FrontSeen>,
}

impl Handler for FrontProbe {
    fn serve(&self, mut conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let events = self.events.clone();
        Box::pin(async move {
            let (peer, local, tls) = (conn.peer(), conn.local(), conn.tls().cloned());
            if conn.write_all(b"front\r\n").await.is_err() {
                return;
            }
            let start_tls = conn.start_tls(b"220 go\r\n").await.err();
            let _ = events.send(FrontSeen { peer, local, tls, start_tls });
        })
    }
}

/// M6 (plan 9-1, ruling 19): a stream that is not TCP comes through a channel source with the peer of its front and the
/// TLS that the front ended. The handler gets that peer, the local address of the source, and TLS facts with
/// `terminated_in_front` and the name of the front; STARTTLS is refused with `AlreadyTls`, with no reply. The twin: a
/// connection of a TCP socket has no TLS facts (`a_plain_connection_reaches_the_handler`), and one with no front name
/// has `server_name: None`.
#[tokio::test]
async fn a_front_stream_reaches_the_handler_with_its_peer_and_its_tls() {
    let (events, mut seen) = mpsc::unbounded_channel();
    let local: SocketAddr = "0.0.0.0:993".parse().unwrap();
    let (connections, source) = ChannelAccept::channel(local, 4);
    let (_stop, watched) = watch::channel(false);
    let listener = Listener::serve_from(
        vec![Box::new(source)],
        TlsMode::StartTls,
        None,
        limits(8, 8),
        Arc::new(AdmitAll),
        Arc::new(FrontProbe { events }),
        watched,
    );
    assert_eq!(listener.local_addrs(), vec![local]);
    for (name, peer) in [(Some("mail.example.org"), "203.0.113.7:50123"), (None, "[2001:db8::1]:40000")] {
        let (mut client, server) = tokio::io::duplex(1024);
        let peer: SocketAddr = peer.parse().unwrap();
        let front_tls = Some(FrontTls { server_name: name.map(str::to_owned), started: false });
        connections.send(Accepted { stream: Box::new(server), peer, front_tls }).await.unwrap();
        let mut greeting = [0_u8; 7];
        within(client.read_exact(&mut greeting)).await.unwrap().unwrap();
        assert_eq!(&greeting, b"front\r\n");
        let event = within(seen.recv()).await.flatten().expect("the facts of the connection");
        assert_eq!((event.peer, event.local), (peer, local));
        let tls = event.tls.expect("TLS facts");
        assert!(tls.terminated_in_front, "{tls:?}");
        assert_eq!(tls.server_name.as_deref(), name);
        assert_eq!(event.start_tls, Some(ListenError::AlreadyTls));
        let mut rest = Vec::new();
        within(client.read_to_end(&mut rest)).await.unwrap().unwrap();
        assert!(rest.is_empty(), "a refused STARTTLS wrote: {rest:?}");
    }
    assert_eq!(listener.counts().accepted, 2);
}
