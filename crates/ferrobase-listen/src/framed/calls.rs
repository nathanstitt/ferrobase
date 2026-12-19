//! The bridge between the listen layer and the server code (spec 8.3, ruling 13).
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use super::output::{Output, WriteError};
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

/// The output buffer of a connection, for `ctx.write`.
#[derive(Debug, Clone)]
pub struct Writer {
    output: Arc<Output>,
}

impl Writer {
    /// A writer for `output`.
    #[must_use]
    pub fn new(output: Arc<Output>) -> Writer {
        Writer { output }
    }

    /// Writes `bytes` to the connection.
    ///
    /// # Errors
    /// `Gone` when the connection is gone. This stage always gives it.
    pub fn write(&self, bytes: &[u8]) -> Result<(), WriteError> {
        let _ = (&self.output, bytes);
        Err(WriteError::Gone)
    }
}

/// The end of a call, as a future.
pub type CallFuture<'a> = Pin<Box<dyn Future<Output = CallEnd> + Send + 'a>>;

/// One connection seen from the server code.
pub trait ListenerConnection: Send {
    /// The call of `onConnect`; `None` when the listener has no `onConnect`.
    fn on_connect(&mut self, writer: Writer) -> Option<CallFuture<'_>>;
    /// The call of `onFrame` with one frame.
    fn on_frame(&mut self, frame: Vec<u8>, writer: Writer) -> CallFuture<'_>;
}

/// The bridge to the server code (ruling 13).
pub trait ListenerCalls: Send + Sync {
    /// A hold on the current generation for the connection; `None` when the generation does not define the listener.
    fn connect(&self, info: &ConnInfo) -> Option<Box<dyn ListenerConnection>>;
}
