//! The bridge between the listen layer and the server code (spec 8.3, ruling 13).
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;

use super::budget::Reserved;
pub use super::output::Writer;
use crate::NextFrame;

/// What the crate tells the server code side about a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnInfo {
    /// The name of the listener.
    pub listener: String,
    /// The id of the connection.
    pub connection: String,
    /// The address of the peer.
    pub peer: SocketAddr,
}

/// A valid result of a call (spec 7). The server code side keeps the state; the crate needs only these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallResult {
    /// The form of the next frame.
    pub next: NextFrame,
    /// True when the connection closes after the call.
    pub close: bool,
}

/// The end of one listener call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEnd {
    /// A valid result.
    Done(CallResult),
    /// A throw, a limit, a wrong result, or the end of the session: the connection closes with the close reply.
    Close,
}

/// One frame and its bytes of the byte budget (`listeners.bufferMb`). The bytes stay reserved until the frame drops:
/// a frame that waits for a place of a call still counts against the budget.
#[derive(Debug)]
pub struct HeldFrame {
    bytes: Vec<u8>,
    _reserved: Reserved,
}

impl HeldFrame {
    /// A frame whose bytes `reserved` holds in the budget (the frame and its line ends).
    #[must_use]
    pub fn new(bytes: Vec<u8>, reserved: Reserved) -> HeldFrame {
        HeldFrame { bytes, _reserved: reserved }
    }

    /// The bytes of the frame.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The bytes of the frame; their reservation goes back to the budget.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// The bytes of the frame, so that a buffer can own the frame (`bytes::Bytes::from_owner`): the reservation then goes
/// back to the budget when the last handle of that buffer drops.
impl AsRef<[u8]> for HeldFrame {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// The end of a call, as a future.
pub type CallFuture<'a> = Pin<Box<dyn Future<Output = CallEnd> + Send + 'a>>;

/// One connection seen from the server code.
pub trait ListenerConnection: Send {
    /// The call of `onConnect`; `None` when the listener has no `onConnect`.
    fn on_connect(&mut self, writer: Writer) -> Option<CallFuture<'_>>;
    /// The call of `onFrame` with one frame.
    ///
    /// The frame holds its bytes in the byte budget until it drops. The server code side drops it after it copies the
    /// bytes into the call (the JS heap) and before the call body runs. A call that writes while it still holds its
    /// frame can wait for the budget that its own frame holds.
    fn on_frame(&mut self, frame: HeldFrame, writer: Writer) -> CallFuture<'_>;
}

/// The bridge to the server code (ruling 13).
pub trait ListenerCalls: Send + Sync {
    /// A hold on the current generation for the connection; `None` when the generation does not define the listener.
    fn connect(&self, info: &ConnInfo) -> Option<Box<dyn ListenerConnection>>;
}
