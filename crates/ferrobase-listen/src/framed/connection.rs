//! The loop of one framed connection (spec 8.3-8.7, 8.9): the calls one at a time, the frames, the idle limit and the
//! frame limit on the clock of the listener, the output buffer, the byte budget, the close reply, the swap and the
//! stop. No log line holds a byte of the connection; the peer address is in `debug` lines only.
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use ferrobase_data::Clock;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf};
use tokio::sync::watch;

use super::budget::{ByteBudget, Reserved};
use super::calls::{CallEnd, CallFuture, ConnInfo, HeldFrame, ListenerConnection};
use super::output::{Output, Writer};
use super::{CloseReason, FramedShared, ListenerSpec, StopKind};
use crate::{Conn, FrameEvent, Framer};

/// The most bytes of one read from the socket; each is reserved from the budget before the read.
const READ_CHUNK: usize = 4096;

/// The most bytes of one write of the output to the socket.
const WRITE_CHUNK: usize = 16 * 1024;

/// How a connection ends.
#[derive(Debug, Clone, Copy)]
enum End {
    /// The close reply goes first.
    Reply(CloseReason),
    /// No close reply: the peer is gone, or the server code closed the connection after its output.
    Quiet(CloseReason),
}

/// Runs the frames of one mail-1a `Conn` (its `AsyncRead`/`AsyncWrite`; `read_idle` is not set, ruling 23).
pub async fn run_connection(
    conn: Conn,
    info: ConnInfo,
    mut listener_conn: Box<dyn ListenerConnection>,
    spec: &ListenerSpec,
    shared: Arc<FramedShared>,
) {
    let output = Arc::new(Output::new(shared.budget.clone()));
    let writer = Writer::new(output.clone());
    let mut session = Session {
        stopping: conn.stopping(),
        stop: listener_conn.stop().unwrap_or_else(|| shared.stop.clone()),
        idle_from: shared.clock.now_ms(),
        frame_start: None,
        held: Reserved::none(&shared.budget),
        framer: Framer::new(spec.limits),
        conn,
        output,
        info,
        spec,
        shared,
    };
    let end = session.frames(listener_conn.as_mut(), &writer).await;
    session.close(end).await;
}

/// The state of one connection.
struct Session<'a> {
    conn: Conn,
    framer: Framer,
    /// The bytes that the framer holds.
    held: Reserved,
    output: Arc<Output>,
    /// The stop of mail-1a: the same as `StopKind::Stop`.
    stopping: watch::Receiver<bool>,
    stop: watch::Receiver<StopKind>,
    /// The clock time when the last call ended (or the connection started): the idle limit runs from it.
    idle_from: i64,
    /// The clock time of the first byte of the current frame.
    frame_start: Option<i64>,
    info: ConnInfo,
    spec: &'a ListenerSpec,
    shared: Arc<FramedShared>,
}

impl Session<'_> {
    /// `onConnect`, then the frames until the end.
    async fn frames(&mut self, connection: &mut dyn ListenerConnection, writer: &Writer) -> End {
        if let Some(call) = connection.on_connect(writer.clone())
            && let Err(end) = self.call(call).await
        {
            return end;
        }
        loop {
            let frame = match self.read_frame().await {
                Ok(frame) => frame,
                Err(end) => return end,
            };
            let call = connection.on_frame(frame, writer.clone());
            if let Err(end) = self.call(call).await {
                return end;
            }
        }
    }

    /// Runs one call while the socket takes its output; then sends the rest of the output.
    async fn call(&mut self, call: CallFuture<'_>) -> Result<(), End> {
        // At a stop or a failed call, the output that the socket did not take is dropped, and the close reply follows
        // what the socket took. The socket can have taken a part of one write of the call before the reply: the
        // protocol of the peer is not trusted from there on, and the connection closes.
        let ended = {
            let Session { conn, output, stopping, stop, .. } = self;
            tokio::select! {
                biased;
                reason = stopped(stopping, stop, false) => return Err(End::Reply(reason)),
                ended = call => ended,
                _ = drain(conn, output) => return Err(End::Quiet(CloseReason::Peer)),
            }
        };
        let result = match ended {
            CallEnd::Done(result) => result,
            CallEnd::Close(failure) => return Err(End::Reply(failure.reason())),
        };
        // The rest of the output must go in the frame limit (spec 8.10), with or without a close; else the
        // connection is cut with no reply (the peer does not read).
        let deadline = self.shared.clock.now_ms().saturating_add(millis(self.shared.frame_limit));
        self.send_rest(deadline, End::Quiet(CloseReason::FrameSlow)).await?;
        if result.close {
            return Err(End::Quiet(CloseReason::Close));
        }
        self.idle_from = self.shared.clock.now_ms();
        if *self.stop.borrow() == StopKind::Swap {
            return Err(End::Reply(CloseReason::Swap));
        }
        self.framer.set_next(result.next);
        Ok(())
    }

    /// Sends what is left in the output buffer before `deadline` on the clock (else `late`). The send is polled
    /// before the deadline, so a rest that the socket takes at once is never cut.
    async fn send_rest(&mut self, deadline: i64, late: End) -> Result<(), End> {
        let Session { conn, output, stopping, stop, shared, .. } = self;
        tokio::select! {
            biased;
            reason = stopped(stopping, stop, false) => Err(End::Reply(reason)),
            sent = send_all(conn, output) => sent.map_err(|_| End::Quiet(CloseReason::Peer)),
            () = until(shared.clock.as_ref(), deadline) => Err(late),
        }
    }

    /// The next frame in the form that the last call gave.
    async fn read_frame(&mut self) -> Result<HeldFrame, End> {
        // After the end of the last call: the idle limit runs from a time before this line, so a test that moves the clock
        // after it knows that the move counts (plan 3c-2, T13). No byte of a frame is in it.
        tracing::trace!(listener = %self.info.listener, connection = %self.info.connection, "a framed connection waits for a frame");
        loop {
            match self.framer.next_frame() {
                FrameEvent::Frame(frame) => {
                    // The frame takes the bytes that left the framer (the frame and its line ends) with it; they
                    // go back to the budget when the server code side drops the frame.
                    let left = self.held.bytes().saturating_sub(self.framer.held());
                    let reserved = self.held.split(left);
                    self.frame_start = None;
                    return Ok(HeldFrame::new(frame, reserved));
                }
                FrameEvent::Overflow => return Err(End::Reply(CloseReason::FrameTooLarge)),
                FrameEvent::NeedMore => {}
            }
            let (deadline, late) = if self.framer.started() {
                let start = *self.frame_start.get_or_insert_with(|| self.shared.clock.now_ms());
                (start.saturating_add(millis(self.shared.frame_limit)), CloseReason::FrameSlow)
            } else {
                (self.idle_from.saturating_add(millis(self.spec.idle)), CloseReason::Idle)
            };
            let Session { conn, framer, held, stopping, stop, shared, .. } = self;
            let read = tokio::select! {
                biased;
                reason = stopped(stopping, stop, true) => return Err(End::Reply(reason)),
                () = until(shared.clock.as_ref(), deadline) => return Err(End::Reply(late)),
                read = read_some(conn, &shared.budget, held, framer) => read,
            };
            if !matches!(read, Ok(count) if count > 0) {
                return Err(End::Quiet(CloseReason::Peer));
            }
        }
    }

    /// The close: the close reply (in the frame limit) when the end asks for it, the bytes go back to the budget, the
    /// count and the `debug` line, then the socket shuts down. The count comes before the shutdown, so a peer that
    /// reads the end of the stream sees the count.
    async fn close(mut self, end: End) {
        let (reason, reply) = match end {
            End::Reply(reason) => (reason, true),
            End::Quiet(reason) => (reason, false),
        };
        let deadline = self.shared.clock.now_ms().saturating_add(millis(self.shared.frame_limit));
        if reply && !self.spec.close_reply.is_empty() {
            tokio::select! {
                biased;
                _ = self.conn.write_all(&self.spec.close_reply) => {}
                () = until(self.shared.clock.as_ref(), deadline) => {}
            }
        }
        self.output.end();
        self.held.keep(0);
        self.shared.counts.add(reason);
        tracing::debug!(
            event = event(reason),
            reason = reason.text(),
            listener = %self.info.listener,
            connection = %self.info.connection,
            peer = %self.info.peer,
            "a framed connection closed"
        );
        tokio::select! {
            biased;
            _ = self.conn.shutdown() => {}
            () = until(self.shared.clock.as_ref(), deadline) => {}
        }
    }
}

/// The output ends with the session also when the task is aborted (mail-1a aborts a handler after the grace time) in
/// the middle of `close`: a writer that the server code keeps then gets `Gone`, and the buffered bytes go back.
impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.output.end();
    }
}

/// The event name of the `debug` line of a close (spec 8.4, 8.12).
fn event(reason: CloseReason) -> &'static str {
    match reason {
        CloseReason::Idle => "listener_idle",
        CloseReason::FrameSlow => "listener_frame_slow",
        CloseReason::FrameTooLarge => "listener_frame_too_large",
        _ => "listener_closed",
    }
}

/// A duration in milliseconds of the clock.
fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Resolves when `clock` is at `at_ms`.
async fn until(clock: &dyn Clock, at_ms: i64) {
    clock.sleep_until(at_ms).await;
}

/// Resolves with the reason when the listener stops (the stop of mail-1a or `StopKind::Stop`), or, when `swap`, at a
/// swap of the generation.
async fn stopped(stopping: &mut watch::Receiver<bool>, stop: &mut watch::Receiver<StopKind>, swap: bool) -> CloseReason {
    let listener = async {
        // A sender that is gone never stops the connection: the listener aborts its tasks itself.
        if stopping.wait_for(|stopping| *stopping).await.is_err() {
            std::future::pending::<()>().await;
        }
        CloseReason::Stop
    };
    let kind = async {
        match stop.wait_for(|kind| *kind == StopKind::Stop || (swap && *kind == StopKind::Swap)).await.map(|kind| *kind) {
            Ok(StopKind::Stop) => CloseReason::Stop,
            Ok(_) => CloseReason::Swap,
            Err(_) => std::future::pending::<CloseReason>().await,
        }
    };
    tokio::select! {
        reason = listener => reason,
        reason = kind => reason,
    }
}

/// One read into the framer. Its bytes are reserved before the read: when the budget has no free byte, the socket is
/// not read. The wait for the socket holds one byte of the budget only; then the read takes, with no wait, the bytes
/// that the connection has ready, in the bytes of the budget that are free. `Ok(0)` at the end of the stream.
async fn read_some(conn: &mut Conn, budget: &Arc<ByteBudget>, held: &mut Reserved, framer: &mut Framer) -> io::Result<usize> {
    let first = budget.reserve(1).await;
    if first.bytes() == 0 {
        // A budget of no byte never reads.
        return std::future::pending().await;
    }
    let mut byte = [0_u8; 1];
    if conn.read(&mut byte).await? == 0 {
        return Ok(0);
    }
    framer.push(&byte);
    held.merge(first);
    // No wait from here (the `poll_fn` is ready at its first poll): a cancel of this read cannot lose a byte that the
    // connection gave.
    let mut more = budget.try_reserve_up_to(READ_CHUNK - 1);
    if more.bytes() == 0 {
        return Ok(1);
    }
    let mut chunk = vec![0_u8; more.bytes()];
    let mut buf = ReadBuf::new(&mut chunk);
    let ready = std::future::poll_fn(|context| Poll::Ready(Pin::new(&mut *conn).poll_read(context, &mut buf))).await;
    let count = match ready {
        Poll::Ready(Ok(())) => buf.filled().len(),
        Poll::Ready(Err(error)) => return Err(error),
        Poll::Pending => 0,
    };
    framer.push(&chunk[..count]);
    more.keep(count);
    held.merge(more);
    Ok(1 + count)
}

/// Sends the output while a call runs. It ends only at an error of the socket.
async fn drain(conn: &mut Conn, output: &Output) -> io::Error {
    loop {
        output.wait_ready().await;
        if let Err(error) = send_front(conn, output).await {
            return error;
        }
    }
}

/// Sends each byte of the output buffer.
async fn send_all(conn: &mut Conn, output: &Output) -> io::Result<()> {
    while !output.is_empty() {
        send_front(conn, output).await?;
    }
    conn.flush().await
}

/// One write of the front of the output buffer.
async fn send_front(conn: &mut Conn, output: &Output) -> io::Result<()> {
    let bytes = output.front(WRITE_CHUNK);
    if bytes.is_empty() {
        return Ok(());
    }
    let count = conn.write(&bytes).await?;
    if count == 0 {
        return Err(io::ErrorKind::WriteZero.into());
    }
    output.consume(count);
    Ok(())
}
