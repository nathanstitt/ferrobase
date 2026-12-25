//! The handler of the listener `smtp` (port 25): one [`SmtpSession`] in [`SessionMode::Inbound`] for each connection.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ferrobase_listen::{Conn, Handler};

use super::{SessionMode, SmtpSession};
use crate::instance::MailInstance;

/// The handler of port 25.
pub struct InboundHandler {
    inst: Arc<MailInstance>,
}

impl std::fmt::Debug for InboundHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboundHandler").finish_non_exhaustive()
    }
}

impl InboundHandler {
    /// The handler of the sessions of `inst`.
    #[must_use]
    pub fn new(inst: Arc<MailInstance>) -> InboundHandler {
        InboundHandler { inst }
    }
}

impl Handler for InboundHandler {
    fn serve(&self, conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(SmtpSession::new(Arc::clone(&self.inst), conn, SessionMode::Inbound).run())
    }
}
