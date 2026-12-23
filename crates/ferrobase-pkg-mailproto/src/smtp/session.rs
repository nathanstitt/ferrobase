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
//! In this part of the plan, `RCPT` stores each recipient of a domain of the app with inbound mail, and `DATA` and `BDAT`
//! read and drop their bytes and answer `554 5.3.0` (Tasks 4 and 6 replace both).

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use ferrobase_listen::{Conn, ListenError};
use smtp_proto::{MAIL_BODY_8BITMIME, MAIL_SMTPUTF8, MailFrom, RcptTo, Request};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::watch;

use super::codec::{self, Reply};
use super::{Envelope, MAX_LINE, SessionLimits, SessionMode, Transaction};
use crate::ids::{ClockIds, RowIds};
use crate::instance::MailInstance;
use crate::route::{Recipient, RouteError, resolve};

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
        SmtpSession { inst, conn, mode, limits, helo: None, transaction: None, id, out: Vec::new() }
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
        let request = match codec::parse(line) {
            Ok(request) => request,
            Err(reply) => return self.answer(&reply),
        };
        match request {
            Request::Ehlo { host } => self.hello(host, true),
            Request::Helo { host } => self.hello(host, false),
            Request::Mail { from } => self.mail(from),
            Request::Rcpt { to } => self.rcpt(to).await,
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
        };
        let eight_bit = from.flags & MAIL_BODY_8BITMIME != 0;
        let smtp_utf8 = from.flags & MAIL_SMTPUTF8 != 0;
        self.transaction = Some(Transaction { envelope, eight_bit, smtp_utf8 });
        self.answer(&codec::SENDER_OK)
    }

    /// `RCPT TO`: inside a transaction. A recipient of a domain of the app with inbound mail is stored; another domain
    /// is `550 5.7.1`; a failed read is `451 4.3.0`.
    async fn rcpt(&mut self, to: RcptTo<String>) -> Then {
        if self.transaction.is_none() {
            return self.answer(&codec::BAD_SEQUENCE);
        }
        if !codec::rcpt_parameters_offered(&to) {
            return self.answer(&codec::UNKNOWN_PARAMETER);
        }
        let address = to.address;
        let resolved = match self.resolve(address.clone()).await {
            Ok(recipient) => recipient,
            // A placeholder until Task 4 of mail-3, which answers `550 5.1.1` here: an address of one of our domains with
            // no row is stored. The `DATA` of this part stores nothing, so no mail reaches the admins by it.
            Err(RouteError::Unknown) => Recipient::Admins,
            Err(RouteError::NotOurs) => return self.refuse(&codec::RELAY_DENIED),
            Err(RouteError::Lookup(_)) => return self.refuse(&codec::LOOKUP_FAILED),
        };
        if let Some(transaction) = self.transaction.as_mut() {
            transaction.envelope.rcpts.push((address, resolved));
        }
        self.answer(&codec::RECIPIENT_OK)
    }

    /// A refused recipient: one `debug` line with the reply code only (ruling 27), and the reply.
    fn refuse(&mut self, reply: &Reply) -> Then {
        tracing::debug!(event = "mail_smtp_rcpt_refused", id = self.id.as_str(), code = reply.code, "a recipient was refused");
        self.answer(reply)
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
        let SmtpSession { inst, conn, mode, limits, id, out, .. } = self;
        match tokio::time::timeout(limits.idle, conn.start_tls(TLS_GO)).await {
            Ok(Ok(conn)) => Ok(SmtpSession { inst, conn, mode, limits, helo: None, transaction: None, id, out }),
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
