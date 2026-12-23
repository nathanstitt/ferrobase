//! One SMTP session over one connection of the listen layer (rulings 4-9, 26, 27).
//!
//! The session reads each command line with `Conn::read_line` and [`MAX_LINE`], and answers each command of a pipelined
//! group in order. Its replies wait in a buffer, which it writes when the read buffer of the connection has no full line
//! left, and before a command that waits for a reply (`DATA`, `BDAT`, `STARTTLS`, `QUIT`), as RFC 2920 3.1 allows
//! (ruling 6). Between two commands it reads the stop watch of the connection: after the stop of the listener it answers
//! `421 4.3.2` and closes (ruling 26).
//!
//! A client that pipelines and does not read cannot hold the server: the replies that wait are written when they reach
//! [`OUT_CAP`] bytes, and each write of the session has the idle limit (`smtpIdle`). A write that is not done in that
//! time ends the session.
//!
//! A bare LF ends a command line (`read_line` splits at `\n`, and `smtp-proto` ignores a CR). The end mark of `DATA` is
//! CRLF-strict: only a line `.\r\n` after a line that ends in `\r\n` ends the data, so `.\n` and `\n.\r\n` do not (SMTP
//! smuggling; ruling 5).
//!
//! `RCPT` checks each recipient in the order of ruling 10 ([`RcptRefusal`]): the recipient limit, the DNSBL listing,
//! the routing, and the quota of the mailboxes that the recipient reaches. In this part of the plan, `DATA` and `BDAT`
//! read and drop their bytes and answer `554 5.3.0` (Task 6 replaces both).
//!
//! The DNSBL lookups of the client address start at the first accepted `MAIL FROM` of the connection, and the first
//! `RCPT` waits for them (ruling 11, [`crate::dnsbl`]). Their answer holds for each later transaction of the connection,
//! also after `STARTTLS`: the client address does not change.

use std::borrow::Cow;
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use ferrobase_listen::{Conn, ListenError};
use smtp_proto::{MAIL_BODY_8BITMIME, MAIL_SMTPUTF8, MailFrom, Request};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::watch;

use super::codec::{self, Reply};
use super::{Envelope, MAX_LINE, SessionLimits, SessionMode, Transaction};
use crate::ids::{ClockIds, RowIds};
use crate::instance::MailInstance;
use ferrobase_packages::package_data::DataError;

use crate::dnsbl::{DnsblLookup, DnsblResult};
use crate::model::Verdict;
use crate::quota::{QuotaRoom, room};
use crate::route::{Recipient, RouteError, is_role_address, resolve, targets};
use crate::settings::DnsblAction;

/// The reply to `STARTTLS` before the handshake (RFC 3207).
const TLS_GO: &[u8] = b"220 2.0.0 Ready to start TLS\r\n";

/// The most bytes of one read of the bytes of a `BDAT` chunk.
const CHUNK_READ: usize = 64 * 1024;

/// The most bytes that the session drops with no wait before it closes after a line that is too long.
const DISCARD: usize = 64 * 1024;

/// The bytes of replies that wait, at which the session writes them also when the connection has more full lines. A
/// client that pipelines commands and does not read would else make the buffer grow with no limit (RFC 2920 3.1 lets a
/// server write its replies at any time). One command adds at most one EHLO list, so the buffer holds less than this
/// value and the replies of one command.
pub const OUT_CAP: usize = 8 * 1024;

/// Why `RCPT` refuses a recipient (ruling 10). The checks run in the order of the variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RcptRefusal {
    /// The transaction has `maxRecipients` recipients: `452 4.5.3`.
    TooMany,
    /// The client address is listed by the DNSBL `zone` and `dnsbl.action` is `reject`: `550 5.7.1`. `postmaster@` and
    /// `abuse@` are not refused by this check (spec 12.3).
    Listed {
        /// The zone that lists the client (a value of the settings, not of the client).
        zone: String,
    },
    /// The domain is not a domain of the app with `inbound = true`, or the path has no domain: `550 5.7.1`.
    NotOurs,
    /// No row and no catch-all, a group with no member that can receive, or `postmaster@` or `abuse@` with no admin
    /// that has a personal mailbox: `550 5.1.1`.
    Unknown,
    /// Each mailbox that the recipient reaches is full, or has no room for the `SIZE` of `MAIL FROM`: `452 4.2.2`.
    Full,
    /// A read of the routing, the admins or a quota failed: `451 4.3.0`, so the sender tries again.
    Lookup,
}

impl RcptRefusal {
    /// The reply: the code, the enhanced status code (RFC 3463) and the text. The text holds no text of the client.
    #[must_use]
    pub fn reply(&self) -> (u16, &'static str, String) {
        let (code, _, status, text) = self.parts();
        (code, status, text.into_owned())
    }

    /// The reply in the form of the codec.
    fn as_reply(&self) -> Reply {
        let (code, status, _, text) = self.parts();
        Reply { code, status, text }
    }

    /// The code, the enhanced status code as numbers and as text, and the text.
    fn parts(&self) -> (u16, [u8; 3], &'static str, Cow<'static, str>) {
        match self {
            RcptRefusal::TooMany => (452, [4, 5, 3], "4.5.3", Cow::Borrowed("Too many recipients")),
            RcptRefusal::Listed { zone } => (550, [5, 7, 1], "5.7.1", Cow::Owned(format!("Client address listed by {zone}"))),
            RcptRefusal::NotOurs => (550, [5, 7, 1], "5.7.1", Cow::Borrowed("Relay access denied")),
            RcptRefusal::Unknown => (550, [5, 1, 1], "5.1.1", Cow::Borrowed("No such user")),
            RcptRefusal::Full => (452, [4, 2, 2], "4.2.2", Cow::Borrowed("Mailbox full")),
            RcptRefusal::Lookup => (451, [4, 3, 0], "4.3.0", Cow::Borrowed("Temporary lookup failure")),
        }
    }
}

/// The path of one `RCPT TO`.
enum RcptPath {
    /// An address as `smtp-proto` parsed it (`""` for the null path `<>`).
    Address(String),
    /// A local part with no domain, read from the line ([`codec::bare_recipient`]).
    Bare(String),
}

impl RcptPath {
    /// The path as the client sent it, for the envelope.
    fn text(&self) -> &str {
        match self {
            RcptPath::Address(text) | RcptPath::Bare(text) => text,
        }
    }
}

/// One SMTP session (see the module text).
pub struct SmtpSession {
    inst: Arc<MailInstance>,
    conn: Conn,
    mode: SessionMode,
    limits: SessionLimits,
    /// The name of the last `HELO` or `EHLO`; `None` before the first one and after `STARTTLS`.
    helo: Option<String>,
    /// The open transaction, from an accepted `MAIL FROM`.
    transaction: Option<Transaction>,
    /// The id of the session in its log lines.
    id: String,
    /// The replies that are not written yet.
    out: Vec<u8>,
    /// The DNSBL lookups of the client address.
    dnsbl: DnsblState,
}

/// The DNSBL lookups of a session (ruling 11).
#[derive(Debug)]
enum DnsblState {
    /// Before the first accepted `MAIL FROM`.
    NotStarted,
    /// The lookups run.
    Running(DnsblLookup),
    /// The answer.
    Done(DnsblResult),
}

impl std::fmt::Debug for SmtpSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpSession").field("id", &self.id).field("mode", &self.mode).finish_non_exhaustive()
    }
}

/// What the read of the next command gave.
enum Next {
    /// A command line, with its `\n`.
    Line(Vec<u8>),
    /// The listener stops.
    Stop,
    /// A line longer than [`MAX_LINE`].
    TooLong,
    /// The connection ended: the client closed it, a socket error, or the idle limit (the listen layer wrote the close
    /// text).
    End(&'static str),
}

/// What the session does after one command.
enum Then {
    /// It reads the next command.
    Go,
    /// It starts TLS.
    StartTls,
    /// It closes the connection.
    Close(&'static str),
}

impl SmtpSession {
    /// A session of `mode` on `conn`, with the limits of the settings of `inst`.
    #[must_use]
    pub fn new(inst: Arc<MailInstance>, conn: Conn, mode: SessionMode) -> SmtpSession {
        let limits = SessionLimits::of(&inst.settings);
        let id = ClockIds::new(inst.cx.clock()).new_id().unwrap_or_else(|_| "unknown".to_string());
        SmtpSession { inst, conn, mode, limits, helo: None, transaction: None, id, out: Vec::new(), dnsbl: DnsblState::NotStarted }
    }

    /// Runs to QUIT, the idle limit, a protocol close or the stop.
    pub async fn run(mut self) {
        tracing::debug!(event = "mail_smtp_session", id = self.id.as_str(), peer = %self.conn.peer(), "an SMTP session starts");
        self.conn.read_idle(self.limits.idle, codec::IDLE_CLOSE);
        let mut stopping = self.conn.stopping();
        self.greet();
        let reason = loop {
            if *stopping.borrow() {
                break self.close_with(&codec::SHUTTING_DOWN, "stop").await;
            }
            let line = match self.next_line(&mut stopping).await {
                Next::Line(line) => line,
                Next::Stop => break self.close_with(&codec::SHUTTING_DOWN, "stop").await,
                Next::TooLong => {
                    let reason = self.close_with(&codec::LINE_TOO_LONG, "line_too_long").await;
                    self.discard_ready().await;
                    break reason;
                }
                Next::End(reason) => break reason,
            };
            match self.command(&line).await {
                Then::Go => {}
                Then::Close(reason) => break reason,
                Then::StartTls => match self.start_tls().await {
                    Ok(next) => self = next,
                    Err(()) => return,
                },
            }
            if self.out.len() >= OUT_CAP
                && let Err(reason) = self.flush().await
            {
                break reason;
            }
        };
        log_end(&self.inst, &self.id, reason);
    }

    /// The greeting `220 <hostname> ESMTP`. This is the one place that writes it: a connection that a later change
    /// serves with no greeting (TLS that started in a front, after the front's own greeting) skips this call.
    fn greet(&mut self) {
        codec::write_greeting(&mut self.out, &self.inst.settings.hostname);
    }

    /// True when `EHLO` offers `STARTTLS` and the session accepts it: a plain connection of a listener that can start
    /// TLS. This is the one place that decides it.
    fn offers_starttls(&self) -> bool {
        self.conn.can_start_tls()
    }

    /// The next command line. The replies that wait are written first when the connection holds no full line, so a
    /// pipelined group gets its replies together, and the client that waits gets them before the session waits.
    async fn next_line(&mut self, stopping: &mut watch::Receiver<bool>) -> Next {
        if !self.out.is_empty() {
            // The one poll has no idle limit: with a short limit the poll could start the idle close, whose text would
            // then come before the replies that wait.
            self.conn.read_idle(Duration::MAX, codec::IDLE_CLOSE);
            let ready = {
                let mut read = pin!(self.conn.read_line(MAX_LINE));
                // One poll: a line in the buffer of the connection is ready at once. `read_line` keeps the bytes that a
                // dropped read took from the socket, so the next read gets them.
                std::future::poll_fn(|context| Poll::Ready(read.as_mut().poll(context))).await
            };
            self.conn.read_idle(self.limits.idle, codec::IDLE_CLOSE);
            if let Poll::Ready(read) = ready {
                // A client that closed its side after a pipelined group still gets the replies of the group.
                if matches!(read, Ok(None) | Err(ListenError::Closed)) {
                    let _ = self.flush().await;
                }
                return Self::next_of(read);
            }
            if let Err(reason) = self.flush().await {
                return Next::End(reason);
            }
        }
        tokio::select! {
            biased;
            // A closed watch is a stop too: the listener is gone.
            _ = stopping.wait_for(|stopped| *stopped) => Next::Stop,
            read = self.conn.read_line(MAX_LINE) => Self::next_of(read),
        }
    }

    fn next_of(read: Result<Option<Vec<u8>>, ListenError>) -> Next {
        match read {
            Ok(Some(line)) => Next::Line(line),
            Ok(None) => Next::End("client_closed"),
            Err(ListenError::LineTooLong) => Next::TooLong,
            Err(ListenError::Idle) => Next::End("idle"),
            Err(ListenError::Closed) => Next::End("client_closed"),
            Err(_) => Next::End("socket_error"),
        }
    }

    /// Writes the replies that wait, in the idle limit: a client that does not read cannot hold the session in a write.
    async fn flush(&mut self) -> Result<(), &'static str> {
        self.inst.note_smtp_write(self.out.len());
        let limit = self.limits.idle;
        let written = async {
            self.conn.write_all(&self.out).await?;
            self.conn.flush().await
        };
        let result = match tokio::time::timeout(limit, written).await {
            Ok(written) => written.map_err(|_| "socket_error"),
            Err(_) => {
                tracing::debug!(
                    event = "mail_smtp_write_idle",
                    id = self.id.as_str(),
                    "a write of the session took longer than the idle limit"
                );
                Err("write_idle")
            }
        };
        self.out.clear();
        result
    }

    /// Writes the replies that wait and `reply`, then closes the connection, each in the idle limit. Gives `reason`.
    async fn close_with(&mut self, reply: &Reply, reason: &'static str) -> &'static str {
        reply.write_to(&mut self.out);
        if self.flush().await.is_ok() {
            let _ = tokio::time::timeout(self.limits.idle, self.conn.shutdown()).await;
        }
        reason
    }

    /// Reads and drops the bytes that the connection has now, at most [`DISCARD`] bytes, with no wait. A socket that
    /// closes with bytes that it did not read resets the connection, and the client can then lose the last reply.
    async fn discard_ready(&mut self) {
        let mut part = [0_u8; 4096];
        let mut left = DISCARD;
        while left > 0 {
            let mut read = pin!(self.conn.read(&mut part));
            match std::future::poll_fn(|context| Poll::Ready(read.as_mut().poll(context))).await {
                Poll::Ready(Ok(count)) if count > 0 => left = left.saturating_sub(count),
                _ => break,
            }
        }
    }

    /// Answers one command line.
    async fn command(&mut self, line: &[u8]) -> Then {
        if let Some(local) = codec::bare_recipient(line) {
            return self.rcpt(RcptPath::Bare(local), true).await;
        }
        let request = match codec::parse(line) {
            Ok(request) => request,
            Err(reply) => return self.answer(&reply),
        };
        match request {
            Request::Ehlo { host } => self.hello(host, true),
            Request::Helo { host } => self.hello(host, false),
            Request::Mail { from } => self.mail(from),
            Request::Rcpt { to } => {
                let offered = codec::rcpt_parameters_offered(&to);
                self.rcpt(RcptPath::Address(to.address), offered).await
            }
            Request::Data => self.data().await,
            Request::Bdat { chunk_size, is_last } => self.bdat(chunk_size, is_last).await,
            Request::Rset => {
                self.transaction = None;
                self.answer(&codec::OK)
            }
            Request::Noop { .. } => self.answer(&codec::OK),
            Request::Quit => self.close_with(&codec::BYE, "quit").await.into(),
            Request::Vrfy { .. } => self.answer(&codec::CANNOT_VERIFY),
            Request::Help { .. } => self.answer(&codec::HELP),
            Request::StartTls => self.starttls(),
            // Port 25 has no AUTH (spec 12.1); submission gets it in mail-6.
            Request::Auth { .. } | Request::Expn { .. } | Request::Etrn { .. } | Request::Atrn { .. } | Request::Burl { .. } => {
                self.answer(&codec::NOT_SERVED)
            }
            Request::Lhlo { .. } => self.answer(&codec::UNKNOWN),
        }
    }

    /// Adds `reply` to the replies that wait.
    fn answer(&mut self, reply: &Reply) -> Then {
        reply.write_to(&mut self.out);
        Then::Go
    }

    /// `STARTTLS` (RFC 3207 4): on a TLS connection `503 5.5.1`; where the session does not offer it `502 5.5.1`; else
    /// the session starts TLS. `codec::parse` refuses an argument with `501 5.5.4` before this call.
    fn starttls(&mut self) -> Then {
        if self.conn.tls().is_some() {
            return self.answer(&codec::BAD_SEQUENCE);
        }
        if !self.offers_starttls() {
            return self.answer(&codec::NOT_SERVED);
        }
        Then::StartTls
    }

    /// `EHLO` or `HELO` (ruling 9): a valid name starts a new state with no transaction.
    fn hello(&mut self, host: String, extended: bool) -> Then {
        if !codec::helo_name_ok(&host) {
            return self.answer(&codec::BAD_ARGUMENT);
        }
        self.helo = Some(host);
        self.transaction = None;
        let hostname = &self.inst.settings.hostname;
        if extended {
            let starttls = self.offers_starttls();
            codec::write_ehlo(&mut self.out, hostname, self.limits.max_message_bytes, starttls);
        } else {
            codec::write_helo(&mut self.out, hostname);
        }
        Then::Go
    }

    /// `MAIL FROM`: after `HELO` or `EHLO`, with no open transaction, and with a `SIZE` in the limit.
    fn mail(&mut self, from: MailFrom<String>) -> Then {
        let Some(helo) = self.helo.clone() else { return self.answer(&codec::BAD_SEQUENCE) };
        if self.transaction.is_some() {
            return self.answer(&codec::BAD_SEQUENCE);
        }
        if matches!(self.mode, SessionMode::Submission { .. }) {
            return self.answer(&codec::NOT_SERVED);
        }
        if !codec::mail_parameters_offered(&from) {
            return self.answer(&codec::UNKNOWN_PARAMETER);
        }
        let size = u64::try_from(from.size).unwrap_or(u64::MAX);
        if size > self.limits.max_message_bytes {
            return self.answer(&codec::TOO_BIG);
        }
        let envelope = Envelope {
            mail_from: from.address,
            rcpts: Vec::new(),
            helo,
            client: self.conn.peer().ip(),
            tls: self.conn.tls().cloned(),
            size_hint: (size > 0).then_some(size),
            dnsbl: DnsblResult::default(),
        };
        let eight_bit = from.flags & MAIL_BODY_8BITMIME != 0;
        let smtp_utf8 = from.flags & MAIL_SMTPUTF8 != 0;
        self.transaction = Some(Transaction { envelope, eight_bit, smtp_utf8 });
        self.start_dnsbl();
        self.answer(&codec::SENDER_OK)
    }

    /// Starts the DNSBL lookups of the client address at the first accepted `MAIL FROM` (ruling 11). With no zone there
    /// is no lookup.
    fn start_dnsbl(&mut self) {
        if !matches!(self.dnsbl, DnsblState::NotStarted) {
            return;
        }
        self.dnsbl = if self.inst.dnsbl.has_zones() {
            DnsblState::Running(self.inst.dnsbl.start(self.conn.peer().ip(), self.inst.dnsbl_wait()))
        } else {
            DnsblState::Done(DnsblResult::default())
        };
    }

    /// The answer of the DNSBL lookups: the first call after the start waits for them, in their bound. `None` when the
    /// listener stops in the wait (ruling 26): the drop of the lookup stops its tasks.
    async fn dnsbl_result(&mut self) -> Option<DnsblResult> {
        let state = std::mem::replace(&mut self.dnsbl, DnsblState::NotStarted);
        let result = match state {
            DnsblState::Running(lookup) => {
                let mut stopping = self.conn.stopping();
                self.inst.note_dnsbl_wait();
                tokio::select! {
                    biased;
                    // A closed watch is a stop too: the listener is gone.
                    _ = stopping.wait_for(|stopped| *stopped) => return None,
                    result = lookup.finish() => result,
                }
            }
            DnsblState::Done(result) => result,
            DnsblState::NotStarted => DnsblResult::default(),
        };
        self.dnsbl = DnsblState::Done(result.clone());
        Some(result)
    }

    /// `RCPT TO`: inside a transaction, with no parameter (`offered`). The checks of ruling 10 run in order
    /// ([`SmtpSession::check_recipient`]); an accepted recipient is added to the envelope, so the envelope never holds
    /// more than `maxRecipients` recipients.
    async fn rcpt(&mut self, path: RcptPath, offered: bool) -> Then {
        if self.transaction.is_none() {
            return self.answer(&codec::BAD_SEQUENCE);
        }
        if !offered {
            return self.answer(&codec::UNKNOWN_PARAMETER);
        }
        let Some(dnsbl) = self.dnsbl_result().await else { return self.close_with(&codec::SHUTTING_DOWN, "stop").await.into() };
        let Some(transaction) = self.transaction.as_mut() else { return self.answer(&codec::BAD_SEQUENCE) };
        let count = transaction.envelope.rcpts.len();
        let add = transaction.envelope.size_hint.unwrap_or(0);
        let listed = dnsbl.listed.first().cloned();
        transaction.envelope.dnsbl = dnsbl;
        match self.check_recipient(&path, count, add, listed).await {
            Ok(recipient) => {
                if let Some(transaction) = self.transaction.as_mut() {
                    transaction.envelope.rcpts.push((path.text().to_string(), recipient));
                }
                self.answer(&codec::RECIPIENT_OK)
            }
            Err(refusal) => self.refuse(&refusal),
        }
    }

    /// The checks of ruling 10 for one recipient of a transaction that has `count` recipients, for a message of `add`
    /// bytes (the `SIZE` of `MAIL FROM`, 0 with none), from a client that the DNSBL zone `listed` lists (the first
    /// zone of the settings that lists it): the limit, the DNSBL listing, the routing, then the quota.
    async fn check_recipient(&self, path: &RcptPath, count: usize, add: u64, listed: Option<String>) -> Result<Recipient, RcptRefusal> {
        if count >= self.limits.max_recipients {
            return Err(RcptRefusal::TooMany);
        }
        if let Some(refusal) = self.listing(path, listed) {
            return Err(refusal);
        }
        let recipient = self.route(path).await?;
        let admins = if recipient == Recipient::Admins { self.admins().await? } else { Vec::new() };
        self.room(recipient.clone(), admins, add).await?;
        Ok(recipient)
    }

    /// The DNSBL step of ruling 10 (2): with `dnsbl.action = reject`, a client that the zone `listed` lists is refused,
    /// except for `postmaster@` and `abuse@` (and a sub-address of one, as `route::resolve` reads it) and the bare
    /// `<Postmaster>` (spec 12.3). The exemption does not check the domain: the routing step after it refuses a
    /// domain that is not ours as relay.
    fn listing(&self, path: &RcptPath, listed: Option<String>) -> Option<RcptRefusal> {
        if self.inst.settings.dnsbl_action != DnsblAction::Reject {
            return None;
        }
        let zone = listed?;
        let exempt = match path {
            RcptPath::Bare(local) => local.eq_ignore_ascii_case("postmaster"),
            RcptPath::Address(address) => is_role_address(address, &self.inst.settings),
        };
        if exempt { None } else { Some(RcptRefusal::Listed { zone }) }
    }

    /// The routing of `path` (ruling 10 (3)). A bare `<Postmaster>` in any case (RFC 5321 4.5.1) is `Admins`; another
    /// bare local part has no domain, so it is relay.
    async fn route(&self, path: &RcptPath) -> Result<Recipient, RcptRefusal> {
        let address = match path {
            RcptPath::Bare(local) if local.eq_ignore_ascii_case("postmaster") => return Ok(Recipient::Admins),
            RcptPath::Bare(_) => return Err(RcptRefusal::NotOurs),
            RcptPath::Address(address) => address.clone(),
        };
        // The null path `<>` has no `@`, so `resolve` gives `NotOurs` for it.
        self.resolve(address).await.map_err(|error| match error {
            RouteError::NotOurs => RcptRefusal::NotOurs,
            RouteError::Unknown => RcptRefusal::Unknown,
            RouteError::Lookup(_) => RcptRefusal::Lookup,
        })
    }

    /// The enabled users of the manager roles (`PackageUsers::admins`). A failed read is `Lookup`, never `Unknown`.
    async fn admins(&self) -> Result<Vec<String>, RcptRefusal> {
        let Some(users) = self.inst.cx.users() else {
            tracing::warn!(event = "mail_smtp_admins_failed", id = self.id.as_str(), code = "no_users", "the admins cannot be read");
            return Err(RcptRefusal::Lookup);
        };
        users.admins().await.map_err(|error| {
            tracing::warn!(event = "mail_smtp_admins_failed", id = self.id.as_str(), code = error.code, "the admins cannot be read");
            RcptRefusal::Lookup
        })
    }

    /// The quota step of ruling 10 (4), on a blocking thread: the mailboxes that `recipient` reaches (`route::targets`,
    /// with `admins` for `Admins`), and room for `add` bytes in one of them. No mailbox is `Unknown` (the admins with no
    /// personal mailbox). A group is full only when each member mailbox is full; a full member mailbox is left out at the
    /// end of the data.
    ///
    /// The answer does not depend on the order of the mailboxes: a mailbox with room gives `Ok` (the end of the data
    /// checks the room again), also when the read of another mailbox failed. With no mailbox with room, a failed read
    /// gives `Lookup` (`451 4.3.0`, the sender tries again), and else the answer is `Full`.
    async fn room(&self, recipient: Recipient, admins: Vec<String>, add: u64) -> Result<(), RcptRefusal> {
        // A system() handle, as for the routing: the reads are of the group members, the mailboxes and their quota;
        // nothing is written.
        let Some(data) = self.inst.cx.system() else {
            tracing::warn!(event = "mail_smtp_quota_failed", id = self.id.as_str(), code = "no_data", "the quota cannot be read");
            return Err(RcptRefusal::Lookup);
        };
        let settings = Arc::clone(&self.inst.settings);
        let id = self.id.clone();
        let inst = Arc::clone(&self.inst);
        let check = move || {
            // `targets` gives no error but `Lookup`, and it logs the code of the failure.
            let copies = targets(&data, &admins, &[(String::new(), recipient)], Verdict::Accept).map_err(|_| RcptRefusal::Lookup)?;
            if copies.is_empty() {
                return Err(RcptRefusal::Unknown);
            }
            let mut failed = false;
            for copy in &copies {
                let room = if inst.quota_fault(&copy.mailbox) { Err(DataError::Busy) } else { room(&data, &settings, &copy.mailbox, add) };
                match room {
                    Ok(QuotaRoom::Fits) => return Ok(()),
                    Ok(QuotaRoom::Full | QuotaRoom::OverAfter) => {}
                    Err(error) => {
                        tracing::warn!(event = "mail_smtp_quota_failed", id = id.as_str(), code = error.code(), "a quota read failed");
                        failed = true;
                    }
                }
            }
            Err(if failed { RcptRefusal::Lookup } else { RcptRefusal::Full })
        };
        ferrobase_spawn::spawn_blocking(check).await.unwrap_or_else(|_| {
            tracing::warn!(event = "mail_smtp_quota_failed", id = self.id.as_str(), code = "task_failed", "the quota task failed");
            Err(RcptRefusal::Lookup)
        })
    }

    /// A refused recipient: one `debug` line with the reply code only (ruling 27), and the reply.
    fn refuse(&mut self, refusal: &RcptRefusal) -> Then {
        let reply = refusal.as_reply();
        tracing::debug!(event = "mail_smtp_rcpt_refused", id = self.id.as_str(), code = reply.code, "a recipient was refused");
        self.answer(&reply)
    }

    /// `route::resolve` of `address` on a blocking thread.
    async fn resolve(&self, address: String) -> Result<Recipient, RouteError> {
        // A system() handle: the routing decides who gets a message, and a user handle reads only the rows that its rules
        // show (`route` module text). The read is of the domains and the addresses; nothing is written.
        let Some(data) = self.inst.cx.system() else { return Err(RouteError::Lookup("no_data".to_string())) };
        let settings = Arc::clone(&self.inst.settings);
        ferrobase_spawn::spawn_blocking(move || resolve(&data, &settings, &address))
            .await
            .unwrap_or_else(|_| Err(RouteError::Lookup("task_failed".to_string())))
    }

    /// True when the open transaction has a recipient.
    fn has_recipients(&self) -> bool {
        self.transaction.as_ref().is_some_and(|transaction| !transaction.envelope.rcpts.is_empty())
    }

    /// `DATA`: inside a transaction with a recipient. The data is read to its end and dropped (Task 6 stores it).
    async fn data(&mut self) -> Then {
        if matches!(self.mode, SessionMode::Submission { .. }) {
            return self.answer(&codec::NOT_SERVED);
        }
        if !self.has_recipients() {
            return self.answer(&codec::BAD_SEQUENCE);
        }
        self.out.extend_from_slice(codec::START_DATA);
        if let Err(reason) = self.flush().await {
            return Then::Close(reason);
        }
        if let Err(reason) = self.drop_data().await {
            return Then::Close(reason);
        }
        if let Some(transaction) = self.transaction.take() {
            self.inst.note_smtp_envelope(&transaction.envelope);
        }
        self.answer(&codec::DATA_NOT_YET)
    }

    /// Reads the data of `DATA` to its end mark, a line `.` after a CRLF, and drops it. The reads stop at the end of
    /// the mark, so a command that the client pipelined after the data stays in the buffer of the connection.
    async fn drop_data(&mut self) -> Result<(), &'static str> {
        // The data starts after the CRLF of the `DATA` line.
        let mut after_crlf = true;
        let mut last = b'\n';
        loop {
            match self.conn.read_line(MAX_LINE).await {
                Ok(Some(line)) => {
                    if after_crlf && line == b".\r\n" {
                        return Ok(());
                    }
                    after_crlf = line.ends_with(b"\r\n") || (line == b"\n" && last == b'\r');
                    last = b'\n';
                }
                Err(ListenError::LineTooLong) => {
                    // The first `MAX_LINE` bytes of the buffer hold no `\n`: they are read and dropped as they are.
                    let mut part = vec![0_u8; MAX_LINE];
                    self.conn.read_exact(&mut part).await.map_err(|_| "socket_error")?;
                    after_crlf = false;
                    last = part.last().copied().unwrap_or(0);
                }
                Ok(None) | Err(ListenError::Closed) => return Err("client_closed"),
                Err(ListenError::Idle) => return Err("idle"),
                Err(_) => return Err("socket_error"),
            }
        }
    }

    /// `BDAT`: its bytes are always read and dropped, also when the command is refused, so that they never reach the
    /// parser as commands (RFC 3030 2). Inside a transaction with a recipient, the answer is `554 5.3.0` (Task 6 stores
    /// the data).
    async fn bdat(&mut self, size: usize, _last: bool) -> Then {
        let reply = if matches!(self.mode, SessionMode::Submission { .. }) {
            codec::NOT_SERVED
        } else if self.has_recipients() {
            self.transaction = None;
            codec::DATA_NOT_YET
        } else {
            codec::BAD_SEQUENCE
        };
        if let Err(reason) = self.flush().await {
            return Then::Close(reason);
        }
        let mut left = size;
        let mut part = vec![0_u8; CHUNK_READ.min(size)];
        while left > 0 {
            let take = left.min(part.len());
            match self.conn.read(&mut part[..take]).await {
                Ok(0) => return Then::Close("client_closed"),
                Ok(read) => left -= read,
                Err(_) => return Then::Close("socket_error"),
            }
        }
        self.answer(&reply)
    }

    /// `STARTTLS` (RFC 3207): the replies that wait are written, the listen layer drops each byte that the client sent
    /// after the command, writes the go reply and runs the handshake. The session then starts again with no name and no
    /// transaction (RFC 3207 4.2).
    ///
    /// The write of the go reply, the wait for a handshake place and the handshake have one limit, the idle limit, as
    /// each other write of the session: the listen layer writes the go reply with no limit of its own, so a client that
    /// does not read could else hold the session. The handshake also has the shorter handshake limit of the listener.
    ///
    /// On an error the session ended, and this call wrote its end line.
    async fn start_tls(mut self) -> Result<SmtpSession, ()> {
        if let Err(reason) = self.flush().await {
            log_end(&self.inst, &self.id, reason);
            return Err(());
        }
        let SmtpSession { inst, conn, mode, limits, id, dnsbl, .. } = self;
        match tokio::time::timeout(limits.idle, conn.start_tls(TLS_GO)).await {
            // A new reply buffer: no reply of the plain part reaches the TLS part, also when a later change does not
            // flush first (RFC 3207 4.2). The DNSBL lookups are of the client address, which TLS does not change.
            Ok(Ok(conn)) => Ok(SmtpSession { inst, conn, mode, limits, helo: None, transaction: None, id, out: Vec::new(), dnsbl }),
            Ok(Err(error)) => {
                tracing::debug!(event = "mail_smtp_tls_failed", id = id.as_str(), error = %error, "a STARTTLS handshake failed");
                log_end(&inst, &id, "tls_failed");
                Err(())
            }
            Err(_) => {
                tracing::debug!(
                    event = "mail_smtp_starttls_idle",
                    id = id.as_str(),
                    "the go reply or the handshake of STARTTLS took longer than the idle limit"
                );
                log_end(&inst, &id, "starttls_idle");
                Err(())
            }
        }
    }
}

/// Writes the end line of the session `id` of `inst`.
fn log_end(inst: &MailInstance, id: &str, reason: &'static str) {
    tracing::debug!(event = "mail_smtp_session_end", id, reason, "an SMTP session ended");
    inst.note_smtp_end(reason);
}

impl From<&'static str> for Then {
    fn from(reason: &'static str) -> Then {
        Then::Close(reason)
    }
}
