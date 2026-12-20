//! The connection loop of the framed handler (Task 3 of plan js-3c2, tests T1-T8 and B1-B3): the calls one at a time,
//! the frame limit and the idle limit on the test clock, the overflow, the close of the server code, a call that fails,
//! the swap, the stop, the output buffer and the byte budget. Each test runs a mail-1a `Listener` in `Plain` mode with
//! the `FramedHandler`, as `framed_connect.rs`. Each socket binds `127.0.0.1:0`. No test sleeps: each waits on the
//! client stream, a fake event, a count or a probe. A time limit is tested with zero (the cut) and one hour (no cut) on
//! `TestClock`. `HANG_GUARD` bounds a wait on a failure path only. B2 is the check `closed` that each test makes after
//! each close: the budget is full again.
use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_listen::framed::calls::CallFuture;
use ferrobase_listen::framed::{
    ByteBudget, CallEnd, CallFailure, CallResult, CloseReason, ConnInfo, FramedCounts, FramedHandler, FramedShared, HeldFrame, IdSource,
    ListenerCalls, ListenerConnection, ListenerSpec, OUTPUT_BYTES, StopKind, WriteError, Writer,
};
use ferrobase_listen::{Accept, ConnThrottle, FrameLimits, ListenLimits, Listener, NextFrame, TlsMode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, mpsc, watch};

/// The longest wait of a step; a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);

const HOUR: Duration = Duration::from_secs(3600);

const REPLY: &[u8] = b"bye\r\n";

/// The size of one write of B1.
const PIECE: usize = 300 * 1024;

/// The writes of B1: more than the buffer and the socket hold.
const FLOOD_WRITES: usize = 256;

/// The result of `future`, or `None` when it did not end within `HANG_GUARD` (a failure path only).
async fn within<T>(future: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(HANG_GUARD, future).await.ok()
}

/// What a scripted call does.
enum Step {
    /// Writes the bytes (none when empty), then ends with this result.
    Reply { write: Vec<u8>, next: NextFrame, close: bool },
    /// Ends with `CallEnd::Close` of this failure.
    Fail(CallFailure),
    /// Waits for a permit of the gate, then runs the step.
    Gate(Arc<Semaphore>, Box<Step>),
    /// Writes `FLOOD_WRITES` pieces of `PIECE` bytes, tells each write that ended, then ends with `close: true`.
    Flood,
    /// Keeps the frame until a permit of the gate, then drops it, tells `FrameFreed`, then runs the step. Each other
    /// first step drops the frame at once, as the server code side does after it copies the bytes.
    HoldFrame(Arc<Semaphore>, Box<Step>),
}

fn reply(write: &[u8]) -> Step {
    Step::Reply { write: write.to_vec(), next: NextFrame::Line, close: false }
}

fn gate(gate: &Arc<Semaphore>, step: Step) -> Step {
    Step::Gate(gate.clone(), Box::new(step))
}

/// The calls of one connection: the frames get the steps in order; a frame past the list gets `reply(b"")`.
struct Script {
    frames: VecDeque<Step>,
}

fn script(steps: Vec<Step>) -> Script {
    Script { frames: steps.into() }
}

/// What the fake tells the test.
#[derive(Debug, PartialEq, Eq)]
enum Event {
    /// Connection `conn` (from 0, in the order of `connect`) got a frame.
    Frame { conn: usize, bytes: Vec<u8> },
    /// A write of a flood ended.
    Written,
    /// A call of connection `conn` was dropped before it ended.
    Dropped { conn: usize },
    /// A `HoldFrame` step dropped its frame.
    FrameFreed,
}

/// The bridge of the tests: each `connect` takes the next script.
struct Fake {
    scripts: Mutex<VecDeque<Script>>,
    events: mpsc::UnboundedSender<Event>,
    writers: Arc<Mutex<Vec<Writer>>>,
    connected: AtomicUsize,
    /// The calls that run at one time, and the most of them.
    running: Arc<(AtomicUsize, AtomicUsize)>,
}

impl Fake {
    fn new(scripts: Vec<Script>) -> (Arc<Fake>, mpsc::UnboundedReceiver<Event>) {
        let (events, seen) = mpsc::unbounded_channel();
        let fake = Fake {
            scripts: Mutex::new(scripts.into()),
            events,
            writers: Arc::new(Mutex::new(Vec::new())),
            connected: AtomicUsize::new(0),
            running: Arc::new((AtomicUsize::new(0), AtomicUsize::new(0))),
        };
        (Arc::new(fake), seen)
    }

    /// The writer of the last frame call.
    fn last_writer(&self) -> Writer {
        self.writers.lock().unwrap_or_else(PoisonError::into_inner).last().cloned().expect("a frame call got a writer")
    }

    fn most_running(&self) -> usize {
        self.running.1.load(Ordering::SeqCst)
    }
}

impl ListenerCalls for Fake {
    fn connect(&self, _info: &ConnInfo) -> Option<Box<dyn ListenerConnection>> {
        let conn = self.connected.fetch_add(1, Ordering::SeqCst);
        let script = self.scripts.lock().unwrap_or_else(PoisonError::into_inner).pop_front().unwrap_or_else(|| script(Vec::new()));
        Some(Box::new(Scripted { conn, script, events: self.events.clone(), writers: self.writers.clone(), running: self.running.clone() }))
    }
}

struct Scripted {
    conn: usize,
    script: Script,
    events: mpsc::UnboundedSender<Event>,
    writers: Arc<Mutex<Vec<Writer>>>,
    running: Arc<(AtomicUsize, AtomicUsize)>,
}

impl ListenerConnection for Scripted {
    fn on_connect(&mut self, _writer: Writer) -> Option<CallFuture<'_>> {
        None
    }

    fn on_frame(&mut self, frame: HeldFrame, writer: Writer) -> CallFuture<'_> {
        self.writers.lock().unwrap_or_else(PoisonError::into_inner).push(writer.clone());
        let _ = self.events.send(Event::Frame { conn: self.conn, bytes: frame.bytes().to_vec() });
        let step = self.script.frames.pop_front().unwrap_or_else(|| reply(b""));
        let frame = if matches!(step, Step::HoldFrame(..)) { Some(frame) } else { None };
        let running = self.running.clone();
        let now = running.0.fetch_add(1, Ordering::SeqCst) + 1;
        running.1.fetch_max(now, Ordering::SeqCst);
        let guard = CallGuard { conn: self.conn, events: self.events.clone(), running, ended: false };
        Box::pin(run(step, frame, writer, guard))
    }
}

/// Tells the test when a call is dropped before it ends, and counts the calls that run.
struct CallGuard {
    conn: usize,
    events: mpsc::UnboundedSender<Event>,
    running: Arc<(AtomicUsize, AtomicUsize)>,
    ended: bool,
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        self.running.0.fetch_sub(1, Ordering::SeqCst);
        if !self.ended {
            let _ = self.events.send(Event::Dropped { conn: self.conn });
        }
    }
}

async fn run(mut step: Step, mut frame: Option<HeldFrame>, writer: Writer, mut guard: CallGuard) -> CallEnd {
    let end = loop {
        match step {
            Step::HoldFrame(gate, inner) => {
                if let Ok(permit) = gate.acquire().await {
                    permit.forget();
                }
                drop(frame.take());
                let _ = guard.events.send(Event::FrameFreed);
                step = *inner;
            }
            Step::Gate(gate, inner) => {
                if let Ok(permit) = gate.acquire().await {
                    permit.forget();
                }
                step = *inner;
            }
            Step::Fail(failure) => break CallEnd::Close(failure),
            Step::Reply { write, next, close } => {
                if !write.is_empty() && writer.write(&write).await.is_err() {
                    break CallEnd::Close(CallFailure::Failed);
                }
                break CallEnd::Done(CallResult { next, close });
            }
            Step::Flood => {
                let piece = flood_piece();
                let mut failed = false;
                for _ in 0..FLOOD_WRITES {
                    if writer.write(&piece).await.is_err() {
                        failed = true;
                        break;
                    }
                    let _ = guard.events.send(Event::Written);
                }
                break if failed {
                    CallEnd::Close(CallFailure::Failed)
                } else {
                    CallEnd::Done(CallResult { next: NextFrame::Line, close: true })
                };
            }
        }
    };
    guard.ended = true;
    end
}

/// The bytes of one flood write: a fixed pattern, so a lost or a moved byte shows.
fn flood_piece() -> Vec<u8> {
    (0..PIECE).map(|at| u8::try_from(at % 251).unwrap_or(0)).collect()
}

struct FixedIds(AtomicUsize);

impl IdSource for FixedIds {
    fn next(&self) -> String {
        format!("id-{}", self.0.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

struct AdmitAll;

impl ConnThrottle for AdmitAll {
    fn admit(&self, _: SocketAddr) -> bool {
        true
    }
}

/// The settings of a test listener.
#[derive(Clone, Copy)]
struct Config {
    idle: Duration,
    frame: Duration,
    budget: usize,
    max_line: usize,
    /// The accepted sockets get small kernel buffers (`SMALL_SOCKET`): the socket holds far less than the output
    /// buffer, so a rest of the output that the peer does not read stays in the buffer.
    small_socket: bool,
}

const CONFIG: Config = Config { idle: HOUR, frame: HOUR, budget: 1 << 20, max_line: 1024, small_socket: false };

/// The kernel buffer size of a small socket (the OS can round it up; it stays far below `OUTPUT_BYTES`).
const SMALL_SOCKET: usize = 4096;

/// Sets the send buffer of `stream` to `SMALL_SOCKET`.
#[cfg(unix)]
fn small_send_buffer(stream: &TcpStream) -> io::Result<()> {
    nix::sys::socket::setsockopt(stream, nix::sys::socket::sockopt::SndBuf, &SMALL_SOCKET).map_err(io::Error::from)
}

/// A host that is not Unix keeps the send buffer of the OS.
#[cfg(not(unix))]
fn small_send_buffer(_stream: &TcpStream) -> io::Result<()> {
    Ok(())
}

/// An accept source that sets a small send buffer on each socket that it accepts. The size is set on the accepted
/// socket itself: an OS need not give the size of the listening socket to the sockets that it accepts.
struct SmallBuffers(tokio::net::TcpListener);

impl Accept for SmallBuffers {
    fn accept(&mut self) -> Pin<Box<dyn Future<Output = io::Result<(TcpStream, SocketAddr)>> + Send + '_>> {
        Box::pin(async move {
            let (stream, peer) = self.0.accept().await?;
            small_send_buffer(&stream)?;
            Ok((stream, peer))
        })
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

/// The accept source on `127.0.0.1:0`; with `small`, the sockets that it accepts get a small send buffer.
fn listening(small: bool) -> Box<dyn Accept> {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(socket).unwrap();
    if small { Box::new(SmallBuffers(listener)) } else { Box::new(listener) }
}

/// A client whose kernel receive buffer is small.
async fn connect_small(address: SocketAddr) -> TcpStream {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(u32::try_from(SMALL_SOCKET).unwrap()).unwrap();
    within(socket.connect(address)).await.unwrap().unwrap()
}

/// A started listener with the framed handler; the senders and the counts stay with the test.
struct Started {
    listener: Listener,
    counts: Arc<FramedCounts>,
    budget: Arc<ByteBudget>,
    clock: TestClock,
    address: SocketAddr,
    kind: watch::Sender<StopKind>,
    _stop: watch::Sender<bool>,
}

fn start(calls: Arc<dyn ListenerCalls>, config: Config) -> Started {
    let counts = Arc::new(FramedCounts::new());
    let clock = TestClock::at(1_000);
    let budget = ByteBudget::new(config.budget);
    let (kind, stop_kind) = watch::channel(StopKind::Run);
    let shared = Arc::new(FramedShared {
        calls,
        budget: budget.clone(),
        clock: Arc::new(clock.clone()),
        counts: counts.clone(),
        frame_limit: config.frame,
        stop: stop_kind,
        ids: Arc::new(FixedIds(AtomicUsize::new(0))),
    });
    let spec = ListenerSpec {
        name: "notes".to_owned(),
        limits: FrameLimits { max_line: config.max_line, max_frame: 4096 },
        idle: config.idle,
        close_reply: REPLY.to_vec(),
    };
    let handler = Arc::new(FramedHandler { spec, shared });
    let (stop, watched) = watch::channel(false);
    let limits = ListenLimits { max_open: 16, max_per_peer: 16, ..ListenLimits::mail() };
    let accept = listening(config.small_socket);
    let listener = Listener::serve_from(vec![accept], TlsMode::Plain, None, limits, Arc::new(AdmitAll), handler, watched);
    let address = listener.local_addrs()[0];
    Started { listener, counts, budget, clock, address, kind, _stop: stop }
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

/// Exactly `count` bytes of `client`.
async fn read_exact(client: &mut TcpStream, count: usize) -> Vec<u8> {
    let mut bytes = vec![0_u8; count];
    within(client.read_exact(&mut bytes)).await.expect("the bytes came").unwrap();
    bytes
}

/// The next event of the fake.
async fn next_event(events: &mut mpsc::UnboundedReceiver<Event>) -> Event {
    within(events.recv()).await.flatten().expect("an event of the fake")
}

fn frame(conn: usize, bytes: &[u8]) -> Event {
    Event::Frame { conn, bytes: bytes.to_vec() }
}

/// Waits until `count` connections closed for `reason`, then checks that the byte budget is full again (B2).
async fn closed(started: &Started, reason: CloseReason, count: u64) {
    closed_in(&started.counts, &started.budget, reason, count).await;
}

async fn closed_in(counts: &FramedCounts, budget: &ByteBudget, reason: CloseReason, count: u64) {
    counted(counts, reason, count).await;
    assert_eq!(budget.free(), budget.capacity(), "the budget is full again after the close ({reason:?})");
}

/// Waits until `count` connections closed for `reason` (other connections can still be open).
async fn counted(counts: &FramedCounts, reason: CloseReason, count: u64) {
    let mut changed = counts.changed();
    let reached = within(changed.wait_for(|_| counts.closed(reason) >= count)).await.is_some();
    let all: Vec<_> = [CloseReason::Peer, CloseReason::Close, CloseReason::Idle, CloseReason::FrameSlow, CloseReason::CallFailed]
        .into_iter()
        .map(|other| (other, counts.closed(other)))
        .collect();
    assert!(reached, "{count} closes for {reason:?}; the counts: {all:?}");
    assert_eq!(counts.closed(reason), count, "{reason:?}");
}

#[tokio::test]
async fn three_frames_run_in_order_one_at_a_time() {
    let first = Arc::new(Semaphore::new(0));
    let (fake, mut events) =
        Fake::new(vec![script(vec![gate(&first, reply(b"one-done\r\n")), reply(b"two-done\r\n"), reply(b"three-done\r\n")])]);
    let started = start(fake.clone(), CONFIG);
    let mut client = connect(started.address).await;
    client.write_all(b"one\r\ntwo\r\nthree\r\n").await.unwrap();

    assert_eq!(next_event(&mut events).await, frame(0, b"one"));
    // The first call waits at its gate. `most_running` below proves that no second call ran beside it.
    first.add_permits(1);
    assert_eq!(read_exact(&mut client, 10).await, b"one-done\r\n");
    assert_eq!(next_event(&mut events).await, frame(0, b"two"));
    assert_eq!(next_event(&mut events).await, frame(0, b"three"));
    assert_eq!(read_exact(&mut client, 22).await, b"two-done\r\nthree-done\r\n");
    assert_eq!(fake.most_running(), 1, "one call at a time");

    client.shutdown().await.unwrap();
    assert_eq!(read_all(&mut client).await, b"", "the peer closed: no close reply");
    closed(&started, CloseReason::Peer, 1).await;
}

#[tokio::test]
async fn one_byte_then_nothing_is_cut() {
    let (fake, mut events) = Fake::new(Vec::new());
    let started = start(fake.clone(), Config { frame: Duration::ZERO, ..CONFIG });
    let mut client = connect(started.address).await;
    client.write_all(b"a").await.unwrap();
    started.clock.advance(Duration::from_millis(1));
    assert_eq!(read_all(&mut client).await, REPLY, "the close reply, then the end");
    closed(&started, CloseReason::FrameSlow, 1).await;
    assert_eq!(started.counts.closed(CloseReason::Idle), 0);
    assert!(events.try_recv().is_err(), "no frame");

    // The twin: with one hour the connection stays open; a later frame reaches the fake.
    let (fake, mut events) = Fake::new(Vec::new());
    let started = start(fake.clone(), CONFIG);
    let mut client = connect(started.address).await;
    client.write_all(b"a").await.unwrap();
    started.clock.advance(Duration::from_millis(1));
    client.write_all(b"bc\r\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"abc"));
    assert_eq!(started.counts.closed(CloseReason::FrameSlow), 0);
    client.shutdown().await.unwrap();
    assert_eq!(read_all(&mut client).await, b"");
    closed(&started, CloseReason::Peer, 1).await;
}

#[tokio::test]
async fn idle_closes_with_the_reply() {
    let (fake, mut events) = Fake::new(Vec::new());
    let started = start(fake.clone(), Config { idle: Duration::ZERO, ..CONFIG });
    let mut client = connect(started.address).await;
    started.clock.advance(Duration::from_millis(1));
    assert_eq!(read_all(&mut client).await, REPLY, "the close reply, then the end");
    closed(&started, CloseReason::Idle, 1).await;
    assert_eq!(started.counts.closed(CloseReason::FrameSlow), 0);
    assert!(events.try_recv().is_err(), "no frame");

    // The twin: with one hour the connection stays open; a later frame reaches the fake.
    let (fake, mut events) = Fake::new(Vec::new());
    let started = start(fake.clone(), CONFIG);
    let mut client = connect(started.address).await;
    started.clock.advance(Duration::from_millis(1));
    client.write_all(b"late\r\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"late"));
    assert_eq!(started.counts.closed(CloseReason::Idle), 0);
    client.shutdown().await.unwrap();
    assert_eq!(read_all(&mut client).await, b"");
    closed(&started, CloseReason::Peer, 1).await;
}

#[tokio::test]
async fn an_overflow_sends_the_reply_and_closes() {
    let (fake, mut events) = Fake::new(Vec::new());
    let started = start(fake.clone(), Config { max_line: 8, ..CONFIG });
    let mut client = connect(started.address).await;
    // Nine bytes with no LF: one over the limit, and no byte that the server does not read.
    client.write_all(b"123456789").await.unwrap();
    assert_eq!(read_all(&mut client).await, REPLY, "the close reply, then the end");
    closed(&started, CloseReason::FrameTooLarge, 1).await;
    assert!(events.try_recv().is_err(), "no frame");

    // The twin: a line at the limit is a frame.
    let (fake, mut events) = Fake::new(Vec::new());
    let started = start(fake.clone(), Config { max_line: 8, ..CONFIG });
    let mut client = connect(started.address).await;
    client.write_all(b"12345678\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"12345678"));
    client.shutdown().await.unwrap();
    assert_eq!(read_all(&mut client).await, b"");
    closed(&started, CloseReason::Peer, 1).await;
    assert_eq!(started.counts.closed(CloseReason::FrameTooLarge), 0);
}

#[tokio::test]
async fn close_true_sends_the_rest_then_closes() {
    let mut rest: Vec<u8> = (0..64 * 1024).map(|at| u8::try_from(at % 199).unwrap_or(0)).collect();
    rest.extend_from_slice(b"end\r\n");
    let (fake, mut events) = Fake::new(vec![script(vec![Step::Reply { write: rest.clone(), next: NextFrame::Line, close: true }])]);
    let started = start(fake.clone(), CONFIG);
    let mut client = connect(started.address).await;
    client.write_all(b"quit\r\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"quit"));
    let read = read_all(&mut client).await;
    assert_eq!(read.len(), rest.len(), "the rest of the output and no close reply");
    assert!(read == rest, "the rest of the output, in order");
    closed(&started, CloseReason::Close, 1).await;

    // A write after the connection ended.
    assert_eq!(fake.last_writer().write(b"late").await, Err(WriteError::Gone));
}

#[tokio::test]
async fn a_call_that_fails_closes_with_the_reply() {
    let (fake, mut events) = Fake::new(vec![script(vec![reply(b"ok\r\n"), Step::Fail(CallFailure::Failed)])]);
    let started = start(fake.clone(), CONFIG);
    let mut client = connect(started.address).await;
    client.write_all(b"fine\r\nboom\r\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"fine"));
    assert_eq!(next_event(&mut events).await, frame(0, b"boom"));
    assert_eq!(read_all(&mut client).await, b"ok\r\nbye\r\n", "the call that passed answers; the one that fails gets the reply");
    closed(&started, CloseReason::CallFailed, 1).await;
}

/// Ruling 24: a call that found no place counts `Busy`, a call whose caller is gone counts `SessionEnded`, and each
/// other failure counts `CallFailed`; each closes with the reply.
#[tokio::test]
async fn a_failed_call_counts_its_reason() {
    for (failure, reason) in [
        (CallFailure::Busy, CloseReason::Busy),
        (CallFailure::SessionEnded, CloseReason::SessionEnded),
        (CallFailure::Failed, CloseReason::CallFailed),
    ] {
        let (fake, mut events) = Fake::new(vec![script(vec![Step::Fail(failure)])]);
        let started = start(fake.clone(), CONFIG);
        let mut client = connect(started.address).await;
        client.write_all(b"one\r\n").await.unwrap();
        assert_eq!(next_event(&mut events).await, frame(0, b"one"));
        assert_eq!(read_all(&mut client).await, REPLY, "{failure:?}: the close reply");
        closed(&started, reason, 1).await;
        let others: u64 = [CloseReason::Busy, CloseReason::SessionEnded, CloseReason::CallFailed]
            .into_iter()
            .filter(|other| *other != reason)
            .map(|other| started.counts.closed(other))
            .sum();
        assert_eq!(others, 0, "{failure:?} counts only {reason:?}");
    }
}

#[tokio::test]
async fn swap_closes_idle_at_once_and_busy_after_its_call() {
    let busy_gate = Arc::new(Semaphore::new(0));
    let (fake, mut events) = Fake::new(vec![script(vec![reply(b"a-ok\r\n")]), script(vec![gate(&busy_gate, reply(b"b-done\r\n"))])]);
    let started = start(fake.clone(), CONFIG);
    let mut idle = connect(started.address).await;
    idle.write_all(b"a\r\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"a"));
    assert_eq!(read_exact(&mut idle, 6).await, b"a-ok\r\n");
    let mut busy = connect(started.address).await;
    busy.write_all(b"b\r\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(1, b"b"));

    started.kind.send_replace(StopKind::Swap);
    assert_eq!(read_all(&mut idle).await, REPLY, "the idle connection gets the reply at once");
    counted(&started.counts, CloseReason::Swap, 1).await;

    // The busy connection ends its call: its output, then the reply.
    busy_gate.add_permits(1);
    assert_eq!(read_all(&mut busy).await, b"b-done\r\nbye\r\n");
    closed(&started, CloseReason::Swap, 2).await;
    assert!(events.try_recv().is_err(), "no call was dropped");
}

#[tokio::test]
async fn stop_closes_all() {
    // The stop of mail-1a (the `stopping` watch of the connection), then `StopKind::Stop`.
    for by_kind in [false, true] {
        let held = Arc::new(Semaphore::new(0));
        let (fake, mut events) = Fake::new(vec![script(vec![reply(b"a-ok\r\n")]), script(vec![gate(&held, reply(b"never\r\n"))])]);
        let started = start(fake.clone(), CONFIG);
        let mut idle = connect(started.address).await;
        idle.write_all(b"a\r\n").await.unwrap();
        assert_eq!(next_event(&mut events).await, frame(0, b"a"));
        assert_eq!(read_exact(&mut idle, 6).await, b"a-ok\r\n");
        let mut busy = connect(started.address).await;
        busy.write_all(b"b\r\n").await.unwrap();
        assert_eq!(next_event(&mut events).await, frame(1, b"b"));

        let Started { listener, counts, budget, kind, .. } = started;
        let _running = if by_kind {
            kind.send_replace(StopKind::Stop);
            Some(listener)
        } else {
            let counts = within(listener.stop(HANG_GUARD)).await.expect("the stop ended");
            assert_eq!(counts.closed_stop, 0, "each connection ended by itself, with no abort");
            None
        };
        assert_eq!(read_all(&mut idle).await, REPLY, "by kind {by_kind}");
        assert_eq!(read_all(&mut busy).await, REPLY, "the call in flight is cut; by kind {by_kind}");
        assert_eq!(next_event(&mut events).await, Event::Dropped { conn: 1 }, "the call in flight was dropped");
        closed_in(&counts, &budget, CloseReason::Stop, 2).await;
    }
}

#[tokio::test]
async fn write_waits_when_the_buffer_is_full() {
    let (fake, mut events) = Fake::new(vec![script(vec![Step::Flood])]);
    let started = start(fake.clone(), Config { budget: 4 << 20, ..CONFIG });
    let mut client = connect(started.address).await;
    client.write_all(b"go\r\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"go"));

    // The peer reads nothing: a write waits for room in the buffer. The probe is that wait.
    let mut waiting = fake.last_writer().waiting();
    assert!(within(waiting.wait_for(|count| *count > 0)).await.is_some(), "a write waits when the buffer is full");
    let mut written = 0;
    while let Ok(event) = events.try_recv() {
        assert_eq!(event, Event::Written);
        written += 1;
    }
    assert!(written < FLOOD_WRITES, "the flood is held: {written} writes ended");
    assert!(started.budget.free() >= started.budget.capacity() - OUTPUT_BYTES - 4096, "the output holds at most its buffer");

    // The peer reads: each write ends, and each byte comes in order.
    let read = read_all(&mut client).await;
    assert_eq!(read.len(), FLOOD_WRITES * PIECE);
    let piece = flood_piece();
    assert!(read.chunks(PIECE).all(|chunk| chunk == piece.as_slice()), "the bytes in order");
    let mut more = 0;
    while let Ok(event) = events.try_recv() {
        assert_eq!(event, Event::Written);
        more += 1;
    }
    assert_eq!(written + more, FLOOD_WRITES);
    closed(&started, CloseReason::Close, 1).await;
}

#[tokio::test]
async fn the_budget_returns_after_close() {
    let budget_size = 1 << 20;
    let (fake, mut events) =
        Fake::new(vec![script(vec![reply(&[7_u8; 100_000]), reply(&[8_u8; 100_000]), Step::Fail(CallFailure::Failed)])]);
    let started = start(fake.clone(), Config { budget: budget_size, ..CONFIG });
    assert_eq!(started.budget.free(), budget_size);
    let mut client = connect(started.address).await;
    client.write_all(b"one\r\ntwo\r\nthree\r\nfour").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"one"));
    let read = read_all(&mut client).await;
    assert_eq!(read.len(), 200_000 + REPLY.len());
    closed(&started, CloseReason::CallFailed, 1).await;
    assert_eq!(started.budget.free(), budget_size);
    assert_eq!(fake.last_writer().write(b"late").await, Err(WriteError::Gone), "a write after the end");
}

#[tokio::test]
async fn a_read_waits_for_the_budget() {
    let (fake, mut events) = Fake::new(Vec::new());
    // A budget of 16 bytes: smaller than one frame. The frame limit (one hour) comes before the idle limit (two).
    let started = start(fake.clone(), Config { budget: 16, max_line: 64, idle: 2 * HOUR, ..CONFIG });
    let mut waiting = started.budget.waiting();
    let mut first = connect(started.address).await;
    first.write_all(b"aaaaaaaaaaaaaaaa").await.unwrap();
    assert!(within(waiting.wait_for(|count| *count == 1)).await.is_some(), "the first frame holds the budget and waits");
    assert_eq!(started.budget.free(), 0, "the first frame holds the budget");

    let mut second = connect(started.address).await;
    second.write_all(b"b\n").await.unwrap();
    // The probe: the read of the second connection waits for the budget, so its bytes stay in the socket.
    assert!(within(waiting.wait_for(|count| *count == 2)).await.is_some(), "the second read waits for the budget");
    assert!(events.try_recv().is_err(), "no connection read a frame");

    // The frame limit cuts the first connection; its bytes go back, and the second socket is read.
    started.clock.advance(HOUR);
    assert_eq!(read_all(&mut first).await, REPLY);
    counted(&started.counts, CloseReason::FrameSlow, 1).await;
    assert_eq!(next_event(&mut events).await, frame(1, b"b"), "the freed bytes let the second socket be read");
    second.shutdown().await.unwrap();
    assert_eq!(read_all(&mut second).await, b"");
    closed(&started, CloseReason::Peer, 1).await;
    assert_eq!(started.counts.closed(CloseReason::Idle), 0);
}

/// The output of a rest test: exactly the output buffer, so the write of the call always ends, and the rest stays in
/// the buffer while the peer reads nothing (the small socket holds far less).
fn rest_output() -> Vec<u8> {
    (0..OUTPUT_BYTES).map(|at| u8::try_from(at % 197).unwrap_or(0)).collect()
}

/// A listener whose one call writes `rest_output()` and ends with `close`; its client reads nothing yet.
async fn rest_session(limit: Duration, close: bool) -> (Started, TcpStream, mpsc::UnboundedReceiver<Event>) {
    let (fake, mut events) = Fake::new(vec![script(vec![Step::Reply { write: rest_output(), next: NextFrame::Line, close }])]);
    let started = start(fake, Config { frame: limit, small_socket: true, ..CONFIG });
    let mut client = connect_small(started.address).await;
    client.write_all(b"go\r\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"go"));
    (started, client, events)
}

/// The peer read a part of the rest (what the socket held), then the end, and no close reply.
fn a_cut_rest(read: &[u8]) {
    let rest = rest_output();
    assert!(read.len() < rest.len(), "the rest was cut: {} of {} bytes", read.len(), rest.len());
    assert!(rest.starts_with(read), "the bytes before the cut are the output, with no close reply");
}

#[tokio::test]
async fn the_rest_after_close_true_is_cut() {
    let (started, mut client, _events) = rest_session(Duration::ZERO, true).await;
    started.clock.advance(Duration::from_millis(1));
    // The peer reads nothing until the cut; then it reads what the socket held.
    closed(&started, CloseReason::FrameSlow, 1).await;
    a_cut_rest(&read_all(&mut client).await);
    assert_eq!(started.counts.closed(CloseReason::Close), 0);

    // The twin: with one hour the rest waits for the peer; the peer reads all of it, then the end.
    let (started, mut client, _events) = rest_session(HOUR, true).await;
    started.clock.advance(Duration::from_millis(1));
    assert!(read_all(&mut client).await == rest_output(), "all of the rest, then the end");
    closed(&started, CloseReason::Close, 1).await;
    assert_eq!(started.counts.closed(CloseReason::FrameSlow), 0);
}

#[tokio::test]
async fn the_rest_after_a_call_is_cut() {
    let (started, mut client, _events) = rest_session(Duration::ZERO, false).await;
    started.clock.advance(Duration::from_millis(1));
    // The peer reads nothing until the cut; then it reads what the socket held.
    closed(&started, CloseReason::FrameSlow, 1).await;
    a_cut_rest(&read_all(&mut client).await);

    // The twin: with one hour the rest waits for the peer, and the connection stays open: a later frame comes.
    let (started, mut client, mut events) = rest_session(HOUR, false).await;
    started.clock.advance(Duration::from_millis(1));
    assert!(read_exact(&mut client, OUTPUT_BYTES).await == rest_output(), "all of the rest");
    client.write_all(b"later\r\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"later"));
    assert_eq!(started.counts.closed(CloseReason::FrameSlow), 0);
    client.shutdown().await.unwrap();
    assert_eq!(read_all(&mut client).await, b"");
    closed(&started, CloseReason::Peer, 1).await;
}

#[tokio::test]
async fn a_frame_holds_its_bytes_until_it_drops() {
    let freed = Arc::new(Semaphore::new(0));
    let written = Arc::new(Semaphore::new(0));
    let (fake, mut events) = Fake::new(vec![script(vec![Step::HoldFrame(freed.clone(), Box::new(gate(&written, reply(b"done\r\n"))))])]);
    // A budget of exactly one frame (15 bytes and the LF).
    let started = start(fake, Config { budget: 16, max_line: 64, ..CONFIG });
    let mut client = connect(started.address).await;
    client.write_all(b"aaaaaaaaaaaaaaa\n").await.unwrap();
    assert_eq!(next_event(&mut events).await, frame(0, b"aaaaaaaaaaaaaaa"));
    assert_eq!(started.budget.free(), 0, "the call still holds its frame, and the frame its bytes");

    // The twin: the fake drops the frame; its bytes go back. Then the call writes with the freed budget.
    freed.add_permits(1);
    assert_eq!(next_event(&mut events).await, Event::FrameFreed);
    assert_eq!(started.budget.free(), 16, "the dropped frame gave its bytes back");
    written.add_permits(1);
    assert_eq!(read_exact(&mut client, 6).await, b"done\r\n");
    client.shutdown().await.unwrap();
    assert_eq!(read_all(&mut client).await, b"");
    closed(&started, CloseReason::Peer, 1).await;
}
