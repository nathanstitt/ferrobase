//! The SMTP session of the package (spec 7.1, 12.1; plan mail-3 rulings 4-9, 26, 27): one state machine for port 25
//! ([`SessionMode::Inbound`]) and, from mail-6, for submission ([`SessionMode::Submission`]).
//!
//! `smtp-proto` parses each command line and writes each reply ([`codec`]). The order of the commands, the limits and the
//! replies are the package's ([`session::SmtpSession`]). The session reads the commands with `Conn::read_line` and
//! [`MAX_LINE`], so the STARTTLS check of the listen layer sees each byte that the session did not read.
//!
//! No log line of the session holds an address, a subject or a byte of a message (ruling 27). A peer address is in
//! `debug` lines only.

use std::net::IpAddr;
use std::time::Duration;

use ferrobase_listen::TlsInfo;

use crate::dnsbl::DnsblResult;
use crate::route::Recipient;
use crate::settings::MailSettings;

pub mod codec;
pub mod inbound;
pub mod session;

pub use inbound::InboundHandler;
pub use session::SmtpSession;

/// The most bytes of one command line, with its CRLF (ruling 5). RFC 5321 4.5.3.1.4 gives 512; the SMTPUTF8 addresses
/// and the ESMTP parameters need more. A longer line gets `500 5.5.2 Line too long` and the connection closes, because
/// the end of that line cannot be found again.
pub const MAX_LINE: usize = 4096;

/// The kind of listener that a session serves (ruling 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMode {
    /// Port 25: mail from other servers to the domains of the app. No AUTH.
    Inbound,
    /// Port 587 (`implicit_tls` false) or 465 (`implicit_tls` true): mail from the users of the app. Until mail-6 the
    /// session answers `502 5.5.1` to each mail command.
    Submission {
        /// True when the connection starts with a TLS handshake.
        implicit_tls: bool,
    },
}

/// The limits of a session, from the settings of the package (spec 27).
#[derive(Debug, Clone)]
pub struct SessionLimits {
    /// The most bytes of one message (`maxMessageBytes`).
    pub max_message_bytes: u64,
    /// The most recipients of one transaction (`maxRecipients`).
    pub max_recipients: usize,
    /// The most `Received` header fields of one message (`maxReceivedHeaders`, the loop check).
    pub max_received: usize,
    /// The longest wait for the next byte of the client (`smtpIdle`).
    pub idle: Duration,
}

impl SessionLimits {
    /// The limits of `settings`. A value above the range of `usize` is `usize::MAX`.
    #[must_use]
    pub fn of(settings: &MailSettings) -> SessionLimits {
        let cap = |value: u64| usize::try_from(value).unwrap_or(usize::MAX);
        SessionLimits {
            max_message_bytes: settings.max_message_bytes,
            max_recipients: cap(settings.max_recipients),
            max_received: cap(settings.max_received_headers),
            idle: settings.smtp_idle,
        }
    }
}

/// The envelope of one transaction (sheet).
#[derive(Debug, Clone)]
pub struct Envelope {
    /// The reverse path of `MAIL FROM` (empty for the null sender `<>`).
    pub mail_from: String,
    /// Each accepted recipient, in RCPT order: the address as the client sent it, and what it resolves to.
    pub rcpts: Vec<(String, Recipient)>,
    /// The name of the last `HELO` or `EHLO`.
    pub helo: String,
    /// True when the name came with `EHLO`, false for `HELO` (RFC 3848: the protocol word).
    pub extended: bool,
    /// The address of the client (`Conn::peer`; for a connection that a front relays, the client of the preamble).
    pub client: IpAddr,
    /// The TLS of the connection when the transaction started.
    pub tls: Option<TlsInfo>,
    /// The `SIZE` parameter of `MAIL FROM`; `None` when the client sent none (or `SIZE=0`).
    pub size_hint: Option<u64>,
    /// The DNSBL zones that list [`Envelope::client`] (ruling 11), set at the first `RCPT`. With `dnsbl.action = score`
    /// the filter adds `dnsbl.score` for a listing (ruling 14).
    pub dnsbl: DnsblResult,
}

impl Envelope {
    /// The protocol word of the `Received` line (ruling 12, RFC 3848): `SMTP` after `HELO` (RFC 3848 has no TLS word
    /// for it; the TLS clause of the line still names the TLS), `ESMTPS` after `EHLO` on a TLS connection (after
    /// `STARTTLS`, or TLS that a front ended), else `ESMTP`.
    #[must_use]
    pub fn protocol(&self) -> &'static str {
        match (self.extended, self.tls.is_some()) {
            (false, _) => "SMTP",
            (true, true) => "ESMTPS",
            (true, false) => "ESMTP",
        }
    }
}

/// One transaction: from an accepted `MAIL FROM` to the end of its data, a `RSET` or a new `EHLO`.
#[derive(Debug, Clone)]
pub struct Transaction {
    /// The transaction id: a ULID, made at `MAIL FROM`. The `250` reply of the data names it (ruling 12).
    pub id: String,
    /// The envelope.
    pub envelope: Envelope,
    /// True when `MAIL FROM` had `BODY=8BITMIME`.
    pub eight_bit: bool,
    /// True when `MAIL FROM` had `SMTPUTF8`.
    pub smtp_utf8: bool,
}
