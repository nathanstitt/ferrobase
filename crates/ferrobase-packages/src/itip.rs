//! The iTIP handle between Rust packages (spec 22.1, ruling 16 of plan mail-1b): `mail` gives an [`ItipTransport`] and
//! `dav` gives an [`ItipReceiver`], each as a typed peer handle ([`crate::peer_handles`]). This module holds the types and
//! the traits only; the core does nothing with them.

use crate::rust_package::PackageFuture;

/// The method of an iTIP message (RFC 5546, section 1.4): the `METHOD` of its iCalendar text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItipMethod {
    /// `REQUEST`: an invitation or an update of it.
    Request,
    /// `REPLY`: the answer of an attendee.
    Reply,
    /// `CANCEL`: the organizer cancels the event or an instance.
    Cancel,
    /// `COUNTER`: an attendee proposes a change.
    Counter,
    /// `DECLINECOUNTER`: the organizer refuses a proposed change.
    DeclineCounter,
    /// `REFRESH`: an attendee asks for the newest version.
    Refresh,
    /// `ADD`: the organizer adds instances.
    Add,
    /// `PUBLISH`: an event with no reply.
    Publish,
}

/// What became of one recipient of an outgoing iTIP message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItipStatus {
    /// The message is in the queue (dav sets `SCHEDULE-STATUS=1.1`).
    Pending,
    /// The message was delivered.
    Delivered,
    /// The send gate refused the message (dav sets `5.1`).
    Refused {
        /// A stable code of the refusal.
        code: String,
    },
    /// The user may not send as the `from` address (dav sets `5.3`).
    NotPermitted,
}

/// An iTIP message that a user of the server sends by iMIP (RFC 6047).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItipOutgoing {
    /// The id of the user: the organizer or the attendee that replies.
    pub user: String,
    /// The calendar user address of the sender (`mailto:`).
    pub from: String,
    /// The outside addresses only.
    pub recipients: Vec<String>,
    /// The method.
    pub method: ItipMethod,
    /// The `UID` of the event.
    pub uid: String,
    /// The summary, for the subject and the text part.
    pub summary: String,
    /// The iCalendar text, with its `METHOD`.
    pub ical: String,
}

/// An iTIP message that arrived by mail for a user of the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItipIncoming {
    /// The id of the user that receives it.
    pub user: String,
    /// The `From` address.
    pub sender: String,
    /// True when DMARC passed, or when SPF or DKIM passed for a domain aligned with the `From` domain.
    pub sender_verified: bool,
    /// The method.
    pub method: ItipMethod,
    /// The iCalendar text.
    pub ical: String,
    /// The id of the mail message, for the link of the app.
    pub message: String,
}

/// Why a receiver did not take an incoming iTIP message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ItipRefusal {
    /// A stable code.
    pub code: String,
    /// What is wrong.
    pub message: String,
}

/// Sends iTIP messages by mail. The `mail` package gives it.
pub trait ItipTransport: Send + Sync {
    /// Sends one iTIP message (RFC 5546) by iMIP (RFC 6047) from a user of the server: the status of each recipient.
    fn send(&self, message: ItipOutgoing) -> PackageFuture<'_, Vec<(String, ItipStatus)>>;
}

/// Takes the iTIP messages that arrive by mail. The `dav` package gives it.
pub trait ItipReceiver: Send + Sync {
    /// Takes an iTIP message that arrived by mail for a user of the server.
    fn receive(&self, message: ItipIncoming) -> PackageFuture<'_, Result<(), ItipRefusal>>;
}
