//! The framed handler of a JS listener (spec 8): a listen layer [`Handler`] that makes frames of the bytes of a
//! connection and gives them to the server code through [`ListenerCalls`]. No log line holds a byte of a connection;
//! the peer address is in `debug` lines only.
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ferrobase_data::Clock;
use tokio::sync::watch;

use crate::{Conn, FrameLimits, Handler};

pub mod budget;
pub mod calls;
pub mod connection;
pub mod counts;
pub mod output;

pub use budget::{ByteBudget, Reserved};
pub use calls::{CallEnd, CallFailure, CallResult, ConnInfo, HeldFrame, ListenerCalls, ListenerConnection, Writer};
pub use connection::run_connection;
pub use counts::{CloseReason, FramedCounts};
#[cfg(feature = "test-support")]
pub use output::Recorder;
pub use output::{OUTPUT_BYTES, Output, WriteError};

/// The settings of one JS listener.
#[derive(Debug, Clone)]
pub struct ListenerSpec {
    /// The name of the listener.
    pub name: String,
    /// The limits of a line and of a frame.
    pub limits: FrameLimits,
    /// The idle limit of a connection.
    pub idle: Duration,
    /// The bytes written before a close that the layer causes.
    pub close_reply: Vec<u8>,
}

/// What a stop asks of the connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopKind {
    /// No stop.
    Run,
    /// The generation is swapped.
    Swap,
    /// The listener stops.
    Stop,
}

/// The ids of connections: a ULID text of the clock time and a counter in production; a fixed list in tests.
pub trait IdSource: Send + Sync {
    /// The next id.
    fn next(&self) -> String;
}

/// The ids of production: the 10 characters of the clock time in milliseconds and 16 characters of a counter.
pub struct UlidIds {
    clock: Arc<dyn Clock>,
    counter: AtomicU64,
}

impl UlidIds {
    /// Ids that read `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> UlidIds {
        UlidIds { clock, counter: AtomicU64::new(0) }
    }
}

/// The 32 characters of a ULID (Crockford).
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// `value` in `width` characters of 5 bits.
fn encode(mut value: u128, width: usize) -> String {
    let mut text = vec!['0'; width];
    for slot in text.iter_mut().rev() {
        let digit = usize::try_from(value & 31).unwrap_or(0);
        *slot = ALPHABET.get(digit).copied().map_or('0', char::from);
        value >>= 5;
    }
    text.into_iter().collect()
}

impl IdSource for UlidIds {
    fn next(&self) -> String {
        let time = u128::try_from(self.clock.now_ms()).unwrap_or(0);
        let count = u128::from(self.counter.fetch_add(1, Ordering::Relaxed));
        format!("{}{}", encode(time, 10), encode(count, 16))
    }
}

/// What all connections of one JS listener share.
pub struct FramedShared {
    /// The bridge to the server code.
    pub calls: Arc<dyn ListenerCalls>,
    /// The bytes of the frames and of the output buffers that the connections hold (`listeners.bufferMb`).
    pub budget: Arc<ByteBudget>,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// The closes by reason.
    pub counts: Arc<FramedCounts>,
    /// The longest time of one frame, from its first byte.
    pub frame_limit: Duration,
    /// The stop of the listener or the swap of the generation, for a connection that gives no watch of its own
    /// ([`ListenerConnection::stop`]).
    pub stop: watch::Receiver<StopKind>,
    /// The ids of the connections.
    pub ids: Arc<dyn IdSource>,
}

/// A listen layer `Handler`: for each `Conn`, it asks `calls.connect`, then runs the frames ([`run_connection`]).
pub struct FramedHandler {
    /// The settings of the listener.
    pub spec: ListenerSpec,
    /// What the connections share.
    pub shared: Arc<FramedShared>,
}

impl Handler for FramedHandler {
    fn serve(&self, conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let spec = self.spec.clone();
        let shared = self.shared.clone();
        Box::pin(serve_one(spec, shared, conn))
    }
}

async fn serve_one(spec: ListenerSpec, shared: Arc<FramedShared>, conn: Conn) {
    let info = ConnInfo { listener: spec.name.clone(), connection: shared.ids.next(), peer: conn.peer() };
    let Some(connection) = shared.calls.connect(&info) else {
        // The counts come before the close, so a peer that reads the end of the stream sees the count.
        shared.counts.add(CloseReason::NotDefined);
        tracing::debug!(listener = %info.listener, connection = %info.connection, peer = %info.peer, "the generation does not define the listener");
        drop(conn);
        return;
    };
    tracing::debug!(listener = %info.listener, connection = %info.connection, peer = %info.peer, "a framed connection");
    run_connection(conn, info, connection, &spec, shared).await;
}

#[cfg(test)]
mod tests {
    use ferrobase_data::TestClock;

    use super::*;

    #[test]
    fn ulid_ids_have_a_fixed_width_and_rise() {
        let clock = TestClock::at(1_700_000_000_000);
        let ids = UlidIds::new(Arc::new(clock.clone()));
        let first = ids.next();
        let second = ids.next();
        assert_eq!(first.len(), 26);
        assert_eq!(second.len(), 26);
        assert_ne!(first, second);
        assert!(first < second, "the counter orders the ids of one millisecond: {first} {second}");

        clock.advance(Duration::from_secs(1));
        let later = ids.next();
        assert_eq!(later.len(), 26);
        assert!(second < later, "a later time sorts later: {second} {later}");
        assert!(first.chars().all(|c| u8::try_from(c).is_ok_and(|byte| ALPHABET.contains(&byte))), "{first}");
    }
}
