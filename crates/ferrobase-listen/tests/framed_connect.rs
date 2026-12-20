//! The connect of the framed handler (Task 2 of plan js-3c2, tests C1-C5): the info that the bridge gets, a listener
//! that the generation lacks, and the order of the caps and the throttle before the handler. The fixtures are those of
//! `plain.rs`. Each socket binds `127.0.0.1:0`. No test sleeps: each waits on the end of the client stream or on an
//! event. `HANG_GUARD` bounds a wait on a failure path only. A framed connection stays open until its peer closes
//! (Task 3), so each client that must see the end closes its side first.
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_listen::framed::calls::CallFuture;
use ferrobase_listen::framed::{
    ByteBudget, CallEnd, CallFailure, CloseReason, ConnInfo, FramedCounts, FramedHandler, FramedShared, HeldFrame, IdSource, ListenerCalls,
    ListenerConnection, ListenerSpec, StopKind, Writer,
};
use ferrobase_listen::{ConnThrottle, FrameLimits, ListenLimits, Listener, TlsMode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};

/// The longest wait of a step; a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The result of `future`, or `None` when it did not end within `HANG_GUARD` (a failure path only).
async fn within<T>(future: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(HANG_GUARD, future).await.ok()
}

/// A connection that the fake gives: it has no `onConnect`, records each frame, and ends each frame with a close.
struct Silent {
    frames: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl ListenerConnection for Silent {
    fn on_connect(&mut self, _writer: Writer) -> Option<CallFuture<'_>> {
        None
    }

    fn on_frame(&mut self, frame: HeldFrame, _writer: Writer) -> CallFuture<'_> {
        self.frames.lock().unwrap_or_else(PoisonError::into_inner).push(frame.into_bytes());
        Box::pin(async { CallEnd::Close(CallFailure::Failed) })
    }
}

/// The bridge of the tests: it records each `ConnInfo` and tells `entered` of it; it gives a connection or `None`.
struct Fake {
    defined: bool,
    infos: Mutex<Vec<ConnInfo>>,
    frames: Arc<Mutex<Vec<Vec<u8>>>>,
    entered: mpsc::UnboundedSender<()>,
}

impl Fake {
    fn new(defined: bool) -> Arc<Fake> {
        Fake::watched(defined).0
    }

    /// A fake and the events of its `connect` calls.
    fn watched(defined: bool) -> (Arc<Fake>, mpsc::UnboundedReceiver<()>) {
        let (entered, entered_seen) = mpsc::unbounded_channel();
        let fake = Fake { defined, infos: Mutex::new(Vec::new()), frames: Arc::new(Mutex::new(Vec::new())), entered };
        (Arc::new(fake), entered_seen)
    }

    fn infos(&self) -> Vec<ConnInfo> {
        self.infos.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn frames(&self) -> Vec<Vec<u8>> {
        self.frames.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl ListenerCalls for Fake {
    fn connect(&self, info: &ConnInfo) -> Option<Box<dyn ListenerConnection>> {
        self.infos.lock().unwrap_or_else(PoisonError::into_inner).push(info.clone());
        let _ = self.entered.send(());
        if self.defined { Some(Box::new(Silent { frames: self.frames.clone() })) } else { None }
    }
}

/// A fixed list of ids.
struct FixedIds(Mutex<VecDeque<String>>);

impl FixedIds {
    fn new(ids: &[&str]) -> Arc<FixedIds> {
        Arc::new(FixedIds(Mutex::new(ids.iter().map(|id| (*id).to_owned()).collect())))
    }
}

impl IdSource for FixedIds {
    fn next(&self) -> String {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).pop_front().unwrap_or_else(|| "none-left".to_owned())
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

impl ConnThrottle for Counting {
    fn admit(&self, _: SocketAddr) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst) + 1 != self.refuse
    }
}

/// A started listener with the framed handler; the senders and the counts stay with the test.
struct Started {
    listener: Listener,
    counts: Arc<FramedCounts>,
    address: SocketAddr,
    _stop: watch::Sender<bool>,
    _kind: watch::Sender<StopKind>,
}

fn start(calls: Arc<dyn ListenerCalls>, max_open: usize, throttle: Arc<dyn ConnThrottle>) -> Started {
    let counts = Arc::new(FramedCounts::new());
    let (kind, stop_kind) = watch::channel(StopKind::Run);
    let shared = Arc::new(FramedShared {
        calls,
        budget: ByteBudget::new(1 << 20),
        clock: Arc::new(TestClock::at(0)),
        counts: counts.clone(),
        frame_limit: Duration::from_secs(3600),
        stop: stop_kind,
        ids: FixedIds::new(&["id-1", "id-2", "id-3"]),
    });
    let spec = ListenerSpec {
        name: "notes".to_owned(),
        limits: FrameLimits { max_line: 1024, max_frame: 4096 },
        idle: Duration::from_secs(3600),
        close_reply: b"bye\r\n".to_vec(),
    };
    let handler = Arc::new(FramedHandler { spec, shared });
    let (stop, watched) = watch::channel(false);
    let limits = ListenLimits { max_open, max_per_peer: max_open, ..ListenLimits::mail() };
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let listener = Listener::serve(vec![socket], TlsMode::Plain, None, limits, throttle, handler, watched).unwrap();
    let address = listener.local_addrs()[0];
    Started { listener, counts, address, _stop: stop, _kind: kind }
}

async fn connect(address: SocketAddr) -> TcpStream {
    within(TcpStream::connect(address)).await.unwrap().unwrap()
}

/// The bytes of `client` until the end of the stream (an error of the stream also ends it).
async fn read_all(client: &mut TcpStream) -> Vec<u8> {
    within(async {
        let mut bytes = Vec::new();
        let _ = client.read_to_end(&mut bytes).await;
        bytes
    })
    .await
    .expect("the stream ended")
}

/// The client closes its side; then the bytes until the end of the stream.
async fn closed_by_client(client: &mut TcpStream) -> Vec<u8> {
    let _ = client.shutdown().await;
    read_all(client).await
}

/// What a connection reads when the client sends nothing and closes its side.
async fn refused(address: SocketAddr) -> Vec<u8> {
    let mut client = connect(address).await;
    closed_by_client(&mut client).await
}

#[tokio::test]
async fn connect_gets_the_info() {
    let fake = Fake::new(true);
    let started = start(fake.clone(), 8, Arc::new(AdmitAll));
    let mut client = connect(started.address).await;
    assert_eq!(closed_by_client(&mut client).await, b"");

    let infos = fake.infos();
    assert_eq!(infos, vec![ConnInfo { listener: "notes".to_owned(), connection: "id-1".to_owned(), peer: client.local_addr().unwrap() }]);
}

#[tokio::test]
async fn a_listener_the_generation_lacks_closes_with_no_byte() {
    let fake = Fake::new(false);
    let started = start(fake.clone(), 8, Arc::new(AdmitAll));
    let mut client = connect(started.address).await;
    client.write_all(b"hello\r\n").await.unwrap();
    assert_eq!(read_all(&mut client).await, b"", "no byte");
    assert_eq!(started.counts.closed(CloseReason::NotDefined), 1);
    assert_eq!(fake.infos().len(), 1, "the handler asked for the connection");

    // The twin: the generation defines the listener, so the count of `NotDefined` stays 0.
    let fake = Fake::new(true);
    let started = start(fake.clone(), 8, Arc::new(AdmitAll));
    let mut client = connect(started.address).await;
    assert_eq!(closed_by_client(&mut client).await, b"");
    assert_eq!(started.counts.closed(CloseReason::NotDefined), 0);
    assert_eq!(started.counts.closed(CloseReason::Peer), 1);
    assert_eq!(fake.infos().len(), 1);
}

#[tokio::test]
async fn a_cap_refusal_never_reaches_the_handler() {
    // The first connection stays open in the frame loop, so it holds the only place of the cap.
    let (fake, mut entered) = Fake::watched(true);
    let started = start(fake.clone(), 1, Arc::new(AdmitAll));
    let mut first = connect(started.address).await;
    assert!(within(entered.recv()).await.flatten().is_some(), "the first connection reached the bridge");

    assert_eq!(refused(started.address).await, b"", "no byte");
    assert_eq!(fake.infos().len(), 1, "the refused connection never reached the handler");
    assert_eq!(started.listener.counts().refused_open, 1);

    assert_eq!(closed_by_client(&mut first).await, b"");
    assert_eq!(fake.infos().len(), 1);

    // The twin: with room for two, the second connection reaches the handler.
    let fake = Fake::new(true);
    let started = start(fake.clone(), 8, Arc::new(AdmitAll));
    let mut one = connect(started.address).await;
    let mut two = connect(started.address).await;
    assert_eq!(closed_by_client(&mut one).await, b"");
    assert_eq!(closed_by_client(&mut two).await, b"");
    assert_eq!(started.listener.counts().refused_open, 0);
    assert_eq!(fake.infos().len(), 2);
}

#[tokio::test]
async fn a_throttle_refusal_never_reaches_the_handler() {
    let fake = Fake::new(true);
    let throttle = Arc::new(Counting { calls: AtomicUsize::new(0), refuse: 2 });
    let started = start(fake.clone(), 8, throttle);
    let mut first = connect(started.address).await;
    assert_eq!(closed_by_client(&mut first).await, b"");
    assert_eq!(refused(started.address).await, b"", "no byte");
    assert_eq!(fake.infos().len(), 1, "the refused connection never reached the handler");
    assert_eq!(started.listener.counts().refused_throttle, 1);

    // The twin: the third connection passes the throttle and reaches the handler.
    let mut third = connect(started.address).await;
    assert_eq!(closed_by_client(&mut third).await, b"");
    assert_eq!(fake.infos().len(), 2);
    assert_eq!(started.listener.counts().refused_throttle, 1);
}

#[tokio::test]
async fn no_log_line_holds_a_byte() {
    ferrobase_testlog::keep_call_sites_open();
    let log = ferrobase_testlog::Capturing::start();
    let fake = Fake::new(true);
    let started = start(fake.clone(), 8, Arc::new(Counting { calls: AtomicUsize::new(0), refuse: 2 }));

    let mut client = connect(started.address).await;
    client.write_all(b"secret-word\r\n").await.unwrap();
    // The frame reached the server code, which closes: the close reply, then the end.
    assert_eq!(read_all(&mut client).await, b"bye\r\n");
    assert_eq!(fake.frames(), vec![b"secret-word".to_vec()], "the frame reached the framer and the bridge");
    assert_eq!(refused(started.address).await, b"");
    let fake = Fake::new(false);
    let lacking = start(fake, 8, Arc::new(AdmitAll));
    let mut other = connect(lacking.address).await;
    other.write_all(b"secret-word\r\n").await.unwrap();
    assert_eq!(read_all(&mut other).await, b"");

    let events = log.all();
    assert!(!events.is_empty());
    for event in &events {
        let text = format!("{event:?}");
        assert!(!text.contains("secret"), "a byte of the connection in a log line: {text}");
    }
    assert!(!log.named("a framed connection").is_empty(), "the handler writes its own line: {events:?}");
    assert!(!log.named("the generation does not define the listener").is_empty(), "{events:?}");
    let closes = log.named("a framed connection closed");
    assert_eq!(closes.len(), 1, "one line at the close: {events:?}");
    assert!(format!("{:?}", closes[0]).contains("call_failed"), "the line has the reason: {:?}", closes[0]);
    assert_eq!(closes[0].level, tracing::Level::DEBUG);
    let with_peer: Vec<_> = events.iter().filter(|event| format!("{event:?}").contains("127.0.0.1")).collect();
    assert!(with_peer.len() >= 3, "the accepts and the throttle name the peer: {events:?}");
    for event in with_peer {
        assert_eq!(event.level, tracing::Level::DEBUG, "a peer address above debug: {event:?}");
    }
}
