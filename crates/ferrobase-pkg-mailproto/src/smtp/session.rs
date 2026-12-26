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
//! the routing, and the quota of the mailboxes that the recipient reaches.
//!
//! `DATA` and `BDAT` write the message to a [`Spool`] (rulings 7, 8): a file of mode 0600 in the temp area of the files
//! root (owner answer Q1), removed on drop. `DATA` removes the dot of a line that starts with a dot (RFC 5321 4.5.2).
//! Each byte counts against `maxMessageBytes`: over it, the spool goes, the session reads and drops the rest of the data
//! to the end mark, and answers `552 5.3.4`. A `BDAT` chunk above the limit alone is not read: the session answers
//! `552 5.3.4` and closes, since it cannot skip the bytes of a chunk with no read. At the end of the data, the session
//! takes one of the [`MAX_PARALLEL_DATA`] places of the instance (in [`DATA_PLACE_WAIT`]), reads the spool, and checks
//! the message in this order:
//! empty after the strip of our own `Authentication-Results` (`554 5.6.0`), the loop count (`554 5.4.6`), the header
//! block (`552 5.3.4`, owner answer Q4). Task 11 then stores the message; until then it answers `250 2.0.0 Ok <id>`.
//!
//! The DNSBL lookups of the client address start at the first accepted `MAIL FROM` of the connection, and the first
//! `RCPT` waits for them (ruling 11, [`crate::dnsbl`]). Their answer holds for each later transaction of the connection,
//! also after `STARTTLS`: the client address does not change.

use std::borrow::Cow;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use ferrobase_data::files::TempBlob;
use ferrobase_listen::{Conn, ListenError};
use ferrobase_packages::package_data::PackageFiles;
use smtp_proto::{MAIL_BODY_8BITMIME, MAIL_SMTPUTF8, MailFrom, Request};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, BufWriter};
use tokio::sync::watch;

use super::codec::{self, Reply};
use super::{Envelope, MAX_LINE, SessionLimits, SessionMode, Transaction};
use crate::ids::{ClockIds, RowIds};
use crate::instance::MailInstance;
use ferrobase_packages::package_data::DataError;

use crate::dnsbl::{DnsblLookup, DnsblResult};
use crate::filters::InboundPath;
use crate::model::Verdict;
use crate::quota::{QuotaRoom, room};
use crate::route::{Recipient, RouteError, is_role_address, resolve, targets};
use crate::settings::DnsblAction;
use crate::store::blob::RawError;
use crate::store::trace::prepare;

/// The most messages of one instance whose bytes are in memory at the end of their data, for the auth checks, the parse,
/// the filters and the store (ruling 7). Another end of data waits for a place, in [`DATA_PLACE_WAIT`].
pub const MAX_PARALLEL_DATA: usize = 4;

/// The longest wait of an end of data for one of the [`MAX_PARALLEL_DATA`] places: half of the time that a client waits
/// for the reply to the end of the data (RFC 5321 4.5.3.2.6, 10 minutes). The other half is for the work after the
/// wait: the auth checks (30 s), ClamAV, rspamd, the registry and the store. A client that times out while the server
/// still stores tries again, and a message with no DKIM key then becomes a duplicate (M3 of the final review). At the
/// bound the answer is `451 4.3.0`; a stop of the listener ends the wait with `421 4.3.2`.
pub const DATA_PLACE_WAIT: Duration = Duration::from_secs(300);

/// The end of the data of a transaction: the reply, or a stop of the listener in the wait for a place.
enum Ended {
    Reply(Reply),
    Stop,
}

/// The bytes of all the spool files of one instance at one time (`spoolBudget`; A-I1 of the final review). Each
/// [`Spool::write`] reserves its bytes first, and the drop of the [`Spool`] gives them back. Without it, the open
/// sessions (`listen.maxConnections` × `maxMessageBytes`, about 25 GiB with the defaults) could fill the disk of the
/// files root, which also holds the database.
#[derive(Debug)]
pub struct SpoolBudget {
    /// The most bytes.
    limit: u64,
    /// The bytes that the spools hold now. A watch, so a test can wait for a count with no poll.
    used: watch::Sender<u64>,
    /// The spools that were dropped with their file still on disk (feature `test-support`): the drop removes the file on
    /// the thread of the drop, which is only the fallback for a cancel and an unwind (A-I2 of the final review).
    #[cfg(feature = "test-support")]
    sync_drops: watch::Sender<u64>,
}

impl SpoolBudget {
    /// A budget of `limit` bytes with none used.
    #[must_use]
    pub fn new(limit: u64) -> Arc<SpoolBudget> {
        Arc::new(SpoolBudget {
            limit,
            used: watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            sync_drops: watch::Sender::new(0),
        })
    }

    /// Takes `bytes` of the budget. False, and nothing taken, when they do not fit.
    fn reserve(&self, bytes: u64) -> bool {
        let limit = self.limit;
        self.used.send_if_modified(|used| match used.checked_add(bytes) {
            Some(next) if next <= limit => {
                *used = next;
                true
            }
            _ => false,
        })
    }

    /// Gives `bytes` back to the budget.
    fn give_back(&self, bytes: u64) {
        if bytes > 0 {
            self.used.send_modify(|used| *used = used.saturating_sub(bytes));
        }
    }

    /// True when no byte of the budget is free.
    #[must_use]
    pub fn used_up(&self) -> bool {
        *self.used.borrow() >= self.limit
    }

    /// The bytes that the spools hold now: a test waits on it.
    #[must_use]
    pub fn used(&self) -> watch::Receiver<u64> {
        self.used.subscribe()
    }

    /// The spools that were dropped with their file on disk (feature `test-support`).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn sync_drops(&self) -> watch::Receiver<u64> {
        self.sync_drops.subscribe()
    }
}

/// The bytes of one transaction on disk (mode 0600, in the temp area of the files root; owner answer Q1), removed on
/// drop. The session writes to it, then [`Spool::finish`] flushes it, and [`Spool::read_all`] reads it. Its bytes count
/// against the [`SpoolBudget`] until the drop.
pub struct Spool {
    /// The guard of the file: its drop removes the file. `None` after [`Spool::discard`].
    temp: Option<TempBlob>,
    /// The open file; `None` after [`Spool::finish`].
    file: Option<BufWriter<tokio::fs::File>>,
    /// The bytes written (and reserved in `budget`).
    len: u64,
    /// The budget of the instance.
    budget: Arc<SpoolBudget>,
}

impl std::fmt::Debug for Spool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spool").field("path", &self.path()).field("len", &self.len).finish_non_exhaustive()
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        self.budget.give_back(self.len);
        #[cfg(feature = "test-support")]
        if self.temp.as_ref().is_some_and(|temp| temp.path().is_some()) {
            self.budget.sync_drops.send_modify(|drops| *drops = drops.saturating_add(1));
        }
    }
}

impl Spool {
    /// A new empty spool in the temp area of `files`, whose bytes count against `budget`.
    ///
    /// # Errors
    /// The file cannot be made.
    pub async fn create(files: &PackageFiles, budget: Arc<SpoolBudget>) -> std::io::Result<Spool> {
        let (temp, file) = files.temp().await?;
        Ok(Spool { temp: Some(temp), file: Some(BufWriter::new(file)), len: 0, budget })
    }

    /// The path of the file while it exists.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.temp.as_ref().and_then(TempBlob::path)
    }

    /// The bytes written.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// True when no byte is written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reserves `bytes` in the budget, then adds them to the end of the file.
    ///
    /// # Errors
    /// [`SpoolError::NoRoom`] when the bytes do not fit in the budget (nothing is written); [`SpoolError::Io`] when the
    /// write failed (a full disk is `ErrorKind::StorageFull`), or the spool is finished.
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), SpoolError> {
        let file = self.file.as_mut().ok_or_else(|| SpoolError::Io(std::io::Error::other("the spool is finished")))?;
        let count = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if !self.budget.reserve(count) {
            return Err(SpoolError::NoRoom);
        }
        // The bytes count from the reserve: a failed write still holds them until the drop gives them back.
        self.len = self.len.saturating_add(count);
        file.write_all(bytes).await.map_err(SpoolError::Io)
    }

    /// Flushes and closes the file. A second call does nothing.
    ///
    /// # Errors
    /// The flush failed.
    pub async fn finish(&mut self) -> std::io::Result<()> {
        if let Some(mut file) = self.file.take() {
            file.flush().await?;
        }
        Ok(())
    }

    /// The bytes of the file, after [`Spool::finish`].
    ///
    /// # Errors
    /// The read failed, the spool is not finished, or the file does not hold the bytes that were written.
    pub async fn read_all(&self) -> std::io::Result<Vec<u8>> {
        if self.file.is_some() {
            return Err(std::io::Error::other("the spool is not finished"));
        }
        let path = self.path().ok_or_else(|| std::io::Error::other("the spool has no file"))?;
        let bytes = tokio::fs::read(path).await?;
        if u64::try_from(bytes.len()).ok() != Some(self.len) {
            return Err(std::io::Error::other("the spool file changed"));
        }
        Ok(bytes)
    }

    /// Closes the file and removes it on a blocking thread (`TempBlob::discard`). The drop of a spool also removes the
    /// file, on the thread of the drop: that is the fallback for a cancel and an unwind.
    pub async fn discard(mut self) {
        drop(self.file.take());
        if let Some(temp) = self.temp.take() {
            temp.discard().await;
        }
    }
}

/// A failed [`Spool::write`].
#[derive(Debug)]
pub enum SpoolError {
    /// The bytes do not fit in the [`SpoolBudget`]; nothing is written.
    NoRoom,
    /// The write of the file failed.
    Io(std::io::Error),
}

/// How the end of a body answers after a failed write of its spool.
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    /// `452 4.3.1`.
    NoRoom,
    /// `451 4.3.0`.
    Failed,
}

/// Writes the log line of `error` and gives the answer of the body. The budget is a `debug` line: it is a normal
/// load limit. A full disk (`ErrorKind::StorageFull`) is also `452 4.3.1`, but it is a fault of the host, so it is a
/// `warn` line with a code, as each other failed write is (Minor 3 of the final re-review).
fn log_spool_error(ids: &LogIds, error: &SpoolError) -> Refusal {
    let error = match error {
        SpoolError::NoRoom => {
            tracing::debug!(
                event = "mail_smtp_spool_full",
                id = ids.session.as_str(),
                transaction = ids.transaction.as_str(),
                "the spool budget has no room for the data"
            );
            return Refusal::NoRoom;
        }
        SpoolError::Io(error) => error,
    };
    tracing::warn!(
        event = "mail_smtp_spool_failed",
        id = ids.session.as_str(),
        transaction = ids.transaction.as_str(),
        code = %error.kind(),
        "a write of the spool failed"
    );
    if error.kind() == std::io::ErrorKind::StorageFull { Refusal::NoRoom } else { Refusal::Failed }
}

/// Finishes `spool`. The flush is the last write of the file, so its error answers as a failed write does.
async fn finish_spool(ids: &LogIds, spool: &mut Spool) -> Result<(), Refusal> {
    spool.finish().await.map_err(|error| log_spool_error(ids, &SpoolError::Io(error)))
}

/// The body of one transaction while its bytes come: the spool and the count of each byte (ruling 7, M4 of the Task 2
/// review: each byte counts, also the bytes that the session drops).
struct Body {
    /// The spool; `None` when it could not be made, after a failed write, and over the limit.
    spool: Option<Spool>,
    /// The bytes of the message (after the removal of the stuffed dots).
    total: u64,
    /// True after a failure of the spool: the end answers `451 4.3.0`.
    failed: bool,
    /// True when a write did not fit in the [`SpoolBudget`]: the end answers `452 4.3.1`.
    no_room: bool,
    /// The ids of the log lines of the body.
    ids: LogIds,
}

/// The ids of a log line of a transaction (ruling 12): the session id and the transaction id (empty when no transaction
/// is open).
#[derive(Debug, Clone)]
struct LogIds {
    session: String,
    transaction: String,
}

impl Body {
    /// The body of `spool` with the log ids `ids`; `None` is a spool that could not be made.
    fn new(spool: Option<Spool>, ids: LogIds) -> Body {
        let failed = spool.is_none();
        Body { spool, total: 0, failed, no_room: false, ids }
    }

    /// True when the bytes are more than `max`.
    fn too_large(&self, max: u64) -> bool {
        self.total > max
    }

    /// True when the body cannot go on: over `max`, a failure of the spool, or no room in the budget.
    fn ended(&self, max: u64) -> bool {
        self.too_large(max) || self.failed || self.no_room
    }

    /// Counts `bytes` and writes them to the spool while the count is in `max`. Over `max` the spool goes at once (its
    /// file is removed), and later bytes are only counted. A write that does not fit in the [`SpoolBudget`] also
    /// removes the spool.
    async fn take(&mut self, bytes: &[u8], max: u64) {
        self.total = self.total.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        if self.too_large(max) {
            self.discard().await;
            return;
        }
        if let Some(spool) = self.spool.as_mut()
            && let Err(error) = spool.write(bytes).await
        {
            self.discard().await;
            match log_spool_error(&self.ids, &error) {
                Refusal::NoRoom => self.no_room = true,
                Refusal::Failed => self.failed = true,
            }
        }
    }

    /// Removes the spool file on a blocking thread, when there is one.
    async fn discard(&mut self) {
        if let Some(spool) = self.spool.take() {
            spool.discard().await;
        }
    }
}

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
    pub(crate) fn as_reply(&self) -> Reply {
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
    /// True when the last name came with `EHLO`: only then are the extensions offered (`BDAT`, the parameters of
    /// `MAIL FROM`), and the `Received` line says `ESMTP` (RFC 3848).
    extended: bool,
    /// The open transaction, from an accepted `MAIL FROM`.
    transaction: Option<Transaction>,
    /// The id of the session in its log lines.
    id: String,
    /// The replies that are not written yet.
    out: Vec<u8>,
    /// The DNSBL lookups of the client address.
    dnsbl: DnsblState,
    /// The `BDAT` chunks of the open transaction, from its first chunk to its `LAST` chunk (ruling 8).
    chunks: Option<Body>,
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
        SmtpSession {
            inst,
            conn,
            mode,
            limits,
            helo: None,
            extended: false,
            transaction: None,
            id,
            out: Vec::new(),
            dnsbl: DnsblState::NotStarted,
            chunks: None,
        }
    }

    /// Ends the open transaction and its chunks (the spool file is removed on a blocking thread).
    async fn reset(&mut self) {
        self.transaction = None;
        if let Some(mut chunks) = self.chunks.take() {
            chunks.discard().await;
        }
    }

    /// The log ids of the open transaction (ruling 12): the transaction id is empty when no transaction is open.
    fn log_ids(&self) -> LogIds {
        LogIds {
            session: self.id.clone(),
            transaction: self.transaction.as_ref().map_or_else(String::new, |transaction| transaction.id.clone()),
        }
    }

    /// The transaction id of the open transaction, for a log line; empty when none is open.
    fn transaction_id(&self) -> &str {
        self.transaction.as_ref().map_or("", |transaction| transaction.id.as_str())
    }

    /// Runs to QUIT, the idle limit, a protocol close or the stop.
    pub async fn run(mut self) {
        tracing::debug!(event = "mail_smtp_session", id = self.id.as_str(), peer = %self.conn.peer(), "an SMTP session starts");
        self.conn.read_idle(self.limits.idle, codec::IDLE_CLOSE);
        let mut stopping = self.conn.stopping();
        if !self.conn.tls().is_some_and(|tls| tls.started_in_front) {
            self.greet();
        }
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
        // The spool of an open `BDAT` goes before the end line, so a test that reads the end line sees no file.
        self.reset().await;
        log_end(&self.inst, &self.id, reason);
    }

    /// The greeting `220 <hostname> ESMTP`. This is the one place that writes it. [`SmtpSession::run`] skips the call
    /// for a connection whose TLS started in a front with `STARTTLS`: the front sent the greeting.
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
            Request::Ehlo { host } => self.hello(host, true).await,
            Request::Helo { host } => self.hello(host, false).await,
            Request::Mail { from } => self.mail(from),
            Request::Rcpt { to } => {
                let offered = codec::rcpt_parameters_offered(&to);
                self.rcpt(RcptPath::Address(to.address), offered).await
            }
            Request::Data => self.data().await,
            Request::Bdat { chunk_size, is_last } => self.bdat(chunk_size, is_last).await,
            Request::Rset => {
                self.reset().await;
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
    async fn hello(&mut self, host: String, extended: bool) -> Then {
        if !codec::helo_name_ok(&host) {
            return self.answer(&codec::BAD_ARGUMENT);
        }
        self.helo = Some(host);
        self.extended = extended;
        self.reset().await;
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
        // After `HELO` no extension is offered, so each parameter is unknown (RFC 5321 4.1.1.11).
        if !codec::mail_parameters_offered(&from) || (!self.extended && codec::mail_has_parameters(&from)) {
            return self.answer(&codec::UNKNOWN_PARAMETER);
        }
        let size = u64::try_from(from.size).unwrap_or(u64::MAX);
        if size > self.limits.max_message_bytes {
            return self.answer(&codec::TOO_BIG);
        }
        let Ok(id) = ClockIds::new(self.inst.cx.clock()).new_id() else {
            tracing::warn!(event = "mail_smtp_id_failed", id = self.id.as_str(), "no transaction id can be made");
            return self.answer(&codec::LOCAL_ERROR);
        };
        let envelope = Envelope {
            mail_from: from.address,
            rcpts: Vec::new(),
            helo,
            extended: self.extended,
            client: self.conn.peer().ip(),
            tls: self.conn.tls().cloned(),
            size_hint: (size > 0).then_some(size),
            dnsbl: DnsblResult::default(),
        };
        let eight_bit = from.flags & MAIL_BODY_8BITMIME != 0;
        let smtp_utf8 = from.flags & MAIL_SMTPUTF8 != 0;
        self.transaction = Some(Transaction { id, envelope, eight_bit, smtp_utf8 });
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
                    result = self.inst.dnsbl_finish(lookup) => result,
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
        let (id, transaction) = (self.id.as_str(), self.transaction_id());
        let Some(users) = self.inst.cx.users() else {
            tracing::warn!(event = "mail_smtp_admins_failed", id, transaction, code = "no_users", "the admins cannot be read");
            return Err(RcptRefusal::Lookup);
        };
        users.admins().await.map_err(|error| {
            tracing::warn!(event = "mail_smtp_admins_failed", id, transaction, code = error.code, "the admins cannot be read");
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
            tracing::warn!(
                event = "mail_smtp_quota_failed",
                id = self.id.as_str(),
                transaction = self.transaction_id(),
                code = "no_data",
                "the quota cannot be read"
            );
            return Err(RcptRefusal::Lookup);
        };
        let settings = Arc::clone(&self.inst.settings);
        let LogIds { session: id, transaction } = self.log_ids();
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
                        tracing::warn!(
                            event = "mail_smtp_quota_failed",
                            id = id.as_str(),
                            transaction = transaction.as_str(),
                            code = error.code(),
                            "a quota read failed"
                        );
                        failed = true;
                    }
                }
            }
            Err(if failed { RcptRefusal::Lookup } else { RcptRefusal::Full })
        };
        ferrobase_spawn::spawn_blocking(check).await.unwrap_or_else(|_| {
            tracing::warn!(
                event = "mail_smtp_quota_failed",
                id = self.id.as_str(),
                transaction = self.transaction_id(),
                code = "task_failed",
                "the quota task failed"
            );
            Err(RcptRefusal::Lookup)
        })
    }

    /// A refused recipient: one `debug` line with the reply code only (ruling 27), and the reply.
    fn refuse(&mut self, refusal: &RcptRefusal) -> Then {
        let reply = refusal.as_reply();
        tracing::debug!(
            event = "mail_smtp_rcpt_refused",
            id = self.id.as_str(),
            transaction = self.transaction_id(),
            code = reply.code,
            "a recipient was refused"
        );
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

    /// A new spool for the open transaction; `None` when the files service is missing or the file cannot be made (one
    /// `warn` line with the code). The probe of the instance gets the path.
    async fn new_spool(&self) -> Option<Spool> {
        let Some(files) = self.inst.cx.files() else {
            tracing::warn!(
                event = "mail_smtp_spool_failed",
                id = self.id.as_str(),
                transaction = self.transaction_id(),
                code = "no_files",
                "no spool can be made"
            );
            return None;
        };
        match Spool::create(&files, Arc::clone(&self.inst.spool_budget)).await {
            Ok(spool) => {
                if let Some(path) = spool.path() {
                    self.inst.note_spool(path);
                }
                Some(spool)
            }
            Err(error) => {
                tracing::warn!(
                    event = "mail_smtp_spool_failed",
                    id = self.id.as_str(),
                    transaction = self.transaction_id(),
                    code = %error.kind(),
                    "no spool can be made"
                );
                None
            }
        }
    }

    /// The refusal of a new spool for lack of storage, or `None` when it can start: `452 4.3.1` when the
    /// [`SpoolBudget`] is used up or the disk of the spool has less free space than `spoolFreeMargin`, `451 4.3.0` when
    /// the free space cannot be read (one `warn` line).
    async fn storage_refusal(&self, spool: &Spool) -> Option<Reply> {
        let dir = spool.path().and_then(Path::parent)?.to_path_buf();
        match self.inst.free_space(dir).await {
            Ok(free) if free < self.inst.settings.spool_free_margin => Some(codec::INSUFFICIENT_STORAGE),
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(
                    event = "mail_smtp_spool_failed",
                    id = self.id.as_str(),
                    transaction = self.transaction_id(),
                    code = %error.kind(),
                    "the free space of the spool disk cannot be read"
                );
                Some(codec::LOCAL_ERROR)
            }
        }
    }

    /// A new spool for the open transaction that may start, or the reply when it may not: no spool (`451 4.3.0`), or
    /// a [`SmtpSession::storage_refusal`].
    async fn start_spool(&self) -> Result<Spool, Reply> {
        // A used-up budget refuses before the spool file is made (Minor 6 of the final re-review).
        if self.inst.spool_budget.used_up() {
            return Err(self.refuse_spool(codec::INSUFFICIENT_STORAGE));
        }
        let Some(spool) = self.new_spool().await else { return Err(codec::LOCAL_ERROR) };
        if let Some(reply) = self.storage_refusal(&spool).await {
            spool.discard().await;
            return Err(self.refuse_spool(reply));
        }
        Ok(spool)
    }

    /// Writes the log line of a refused spool and gives `reply` back.
    fn refuse_spool(&self, reply: Reply) -> Reply {
        tracing::debug!(
            event = "mail_smtp_data_refused",
            id = self.id.as_str(),
            transaction = self.transaction_id(),
            code = reply.code,
            "no storage for a new spool"
        );
        reply
    }

    /// `DATA`: inside a transaction with a recipient and no `BDAT` chunk (ruling 8). The session makes the spool before
    /// the `354` reply (a spool that cannot be made is `451 4.3.0`, no storage is `452 4.3.1`, and the transaction
    /// stays), reads the data to its end mark, then answers the message ([`SmtpSession::end_message`]). On each close in
    /// the data the spool file is removed on a blocking thread before the end line (A-I2 of the final review).
    async fn data(&mut self) -> Then {
        if matches!(self.mode, SessionMode::Submission { .. }) {
            return self.answer(&codec::NOT_SERVED);
        }
        if self.chunks.is_some() || !self.has_recipients() {
            return self.answer(&codec::BAD_SEQUENCE);
        }
        let spool = match self.start_spool().await {
            Ok(spool) => spool,
            Err(reply) => return self.answer(&reply),
        };
        self.out.extend_from_slice(codec::START_DATA);
        if let Err(reason) = self.flush().await {
            spool.discard().await;
            return Then::Close(reason);
        }
        let mut body = Body::new(Some(spool), self.log_ids());
        if let Err(reason) = self.read_data(&mut body).await {
            body.discard().await;
            return Then::Close(reason);
        }
        self.end_data(body).await
    }

    /// The end of the data of the open transaction, whose bytes are in `body`: the reply, or at a stop of the listener in
    /// the wait for a place, `421 4.3.2` and the close.
    async fn end_data(&mut self, mut body: Body) -> Then {
        let Some(transaction) = self.transaction.take() else {
            body.discard().await;
            return self.answer(&codec::BAD_SEQUENCE);
        };
        match self.end_message(&transaction, body).await {
            Ended::Reply(reply) => self.answer(&reply),
            Ended::Stop => Then::Close(self.close_with(&codec::SHUTTING_DOWN, "stop").await),
        }
    }

    /// Reads the data of `DATA` into `body` to its end mark, a line `.` after a CRLF, and removes the first dot of each
    /// other line that starts with a dot after a CRLF (RFC 5321 4.5.2). The reads stop at the end of the mark, so a
    /// command that the client pipelined after the data stays in the buffer of the connection. Each byte counts, also
    /// over the limit, where the bytes are dropped.
    async fn read_data(&mut self, body: &mut Body) -> Result<(), &'static str> {
        let max = self.limits.max_message_bytes;
        // The data starts after the CRLF of the `DATA` line.
        let mut after_crlf = true;
        let mut last = b'\n';
        loop {
            match self.conn.read_line(MAX_LINE).await {
                Ok(Some(line)) => {
                    if after_crlf && line == b".\r\n" {
                        return Ok(());
                    }
                    let bytes = match line.split_first() {
                        Some((b'.', rest)) if after_crlf => rest,
                        _ => &line[..],
                    };
                    body.take(bytes, max).await;
                    after_crlf = line.ends_with(b"\r\n") || (line == b"\n" && last == b'\r');
                    last = b'\n';
                }
                Err(ListenError::LineTooLong) => {
                    // The first `MAX_LINE` bytes of the buffer hold no `\n`: they are read as they are.
                    let mut part = vec![0_u8; MAX_LINE];
                    self.conn.read_exact(&mut part).await.map_err(|_| "socket_error")?;
                    let bytes = match part.split_first() {
                        Some((b'.', rest)) if after_crlf => rest,
                        _ => &part[..],
                    };
                    body.take(bytes, max).await;
                    after_crlf = false;
                    last = part.last().copied().unwrap_or(0);
                }
                Ok(None) | Err(ListenError::Closed) => return Err("client_closed"),
                Err(ListenError::Idle) => return Err("idle"),
                Err(_) => return Err("socket_error"),
            }
        }
    }

    /// `BDAT` (RFC 3030, ruling 8). A chunk above `maxMessageBytes` alone is not read: `552 5.3.4` and the close. The
    /// bytes of each other chunk are always read, also when the command is refused, so that they never reach the parser
    /// as commands (RFC 3030 2). Outside a transaction with a recipient the answer is `503 5.5.1`. In a transaction each
    /// chunk goes to the spool and counts against `maxMessageBytes`: over it, or after a failure of the spool, the
    /// transaction ends with `552 5.3.4` or `451 4.3.0` (the client then sends `RSET`, RFC 3030 2). The `LAST` chunk
    /// (also `BDAT 0 LAST`) ends the message ([`SmtpSession::end_message`]).
    async fn bdat(&mut self, size: usize, last: bool) -> Then {
        if let Err(reason) = self.flush().await {
            return Then::Close(reason);
        }
        let max = self.limits.max_message_bytes;
        if u64::try_from(size).map_or(true, |size| size > max) {
            tracing::debug!(
                event = "mail_smtp_data_refused",
                id = self.id.as_str(),
                transaction = self.transaction_id(),
                code = 552,
                "a BDAT chunk is above the limit"
            );
            self.reset().await;
            let reason = self.close_with(&codec::TOO_BIG, "chunk_too_large").await;
            // The bytes of the chunk that came are read, so the close does not reset the connection and lose the reply.
            self.discard_ready().await;
            return reason.into();
        }
        let submission = matches!(self.mode, SessionMode::Submission { .. });
        // `CHUNKING` is offered only after `EHLO` (RFC 3030 2): after `HELO`, `BDAT` is out of order.
        if submission || !self.has_recipients() || !self.extended {
            let reply = if submission { codec::NOT_SERVED } else { codec::BAD_SEQUENCE };
            return self.drop_chunk(size, &reply).await;
        }
        let mut body = match self.chunks.take() {
            Some(body) => body,
            None => match self.start_spool().await {
                Ok(spool) => Body::new(Some(spool), self.log_ids()),
                // No spool (`451 4.3.0`) or no storage (`452 4.3.1`): the chunk is read and dropped, and the transaction
                // ends, so a later chunk does not start a message with no first chunk.
                Err(reply) => {
                    self.reset().await;
                    return self.drop_chunk(size, &reply).await;
                }
            },
        };
        if let Err(reason) = self.read_chunk(&mut body, size).await {
            body.discard().await;
            return Then::Close(reason);
        }
        if !last && !body.ended(max) {
            self.chunks = Some(body);
            return self.answer(&codec::CHUNK_OK);
        }
        self.end_data(body).await
    }

    /// Reads and drops the `size` bytes of a refused chunk, then answers `reply`.
    async fn drop_chunk(&mut self, size: usize, reply: &Reply) -> Then {
        let mut dropped = Body::new(None, self.log_ids());
        if let Err(reason) = self.read_chunk(&mut dropped, size).await {
            return Then::Close(reason);
        }
        self.answer(reply)
    }

    /// Reads the `size` bytes of a chunk into `body`, at most [`CHUNK_READ`] bytes at a time.
    async fn read_chunk(&mut self, body: &mut Body, size: usize) -> Result<(), &'static str> {
        let max = self.limits.max_message_bytes;
        let mut left = size;
        let mut part = vec![0_u8; CHUNK_READ.min(size)];
        while left > 0 {
            let take = left.min(part.len());
            match self.conn.read(&mut part[..take]).await {
                Ok(0) => return Err("client_closed"),
                Ok(read) => {
                    body.take(&part[..read], max).await;
                    left -= read;
                }
                Err(_) => return Err("socket_error"),
            }
        }
        Ok(())
    }

    /// The reply to the message of `transaction` whose bytes are in `body`, in the order of the module text. The place
    /// of [`MAX_PARALLEL_DATA`] is held until the bytes in memory are dropped. Each refusal writes one `debug` line with
    /// the transaction id and the reply code only (ruling 27).
    async fn end_message(&mut self, transaction: &Transaction, mut body: Body) -> Ended {
        self.inst.note_smtp_envelope(&transaction.envelope);
        let (session, id) = (self.id.as_str(), transaction.id.as_str());
        let refuse = |reply: Reply, why: &'static str, bytes: u64| {
            tracing::debug!(
                event = "mail_smtp_data_refused",
                id = session,
                transaction = id,
                code = reply.code,
                why,
                bytes,
                "a message was refused"
            );
            Ended::Reply(reply)
        };
        let total = body.total;
        if body.too_large(self.limits.max_message_bytes) {
            body.discard().await;
            return refuse(codec::TOO_BIG, "too_large", total);
        }
        if body.no_room {
            body.discard().await;
            return refuse(codec::INSUFFICIENT_STORAGE, "no_storage", total);
        }
        if body.failed {
            body.discard().await;
            return refuse(codec::LOCAL_ERROR, "spool", total);
        }
        let Some(mut spool) = body.spool.take() else { return refuse(codec::LOCAL_ERROR, "spool", total) };
        if let Err(refusal) = finish_spool(&body.ids, &mut spool).await {
            spool.discard().await;
            return match refusal {
                Refusal::NoRoom => refuse(codec::INSUFFICIENT_STORAGE, "no_storage", total),
                Refusal::Failed => refuse(codec::LOCAL_ERROR, "spool", total),
            };
        }
        let mut stopping = self.conn.stopping();
        // The place comes first: a free place is taken at the first poll, so a stop that came during the data does not
        // refuse the data (ruling 26). Only a wait for a place ends at a stop.
        let place = tokio::select! {
            biased;
            place = tokio::time::timeout(self.inst.data_place_wait(), self.inst.data_place()) => Some(place),
            // A closed watch is a stop too: the listener is gone.
            _ = stopping.wait_for(|stopped| *stopped) => None,
        };
        let _place = match place {
            Some(Ok(Some(place))) => place,
            None => {
                spool.discard().await;
                return Ended::Stop;
            }
            Some(Ok(None) | Err(_)) => {
                spool.discard().await;
                return refuse(codec::LOCAL_ERROR, "place", total);
            }
        };
        self.inst.data_gate().await;
        let read = spool.read_all().await;
        // The file goes as soon as its bytes are in memory.
        spool.discard().await;
        let raw = match read {
            Ok(raw) => raw,
            Err(error) => {
                tracing::warn!(event = "mail_smtp_spool_failed", id = session, transaction = id, code = %error.kind(), "a read of the spool failed");
                return refuse(codec::LOCAL_ERROR, "spool", total);
            }
        };
        self.inst.note_smtp_message(&raw);
        let prepared = prepare(&self.inst, raw).await;
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(RawError::Malformed) => return refuse(codec::EMPTY_MESSAGE, "empty", total),
            Err(_) => return refuse(codec::LOCAL_ERROR, "parse", total),
        };
        if prepared.received > self.limits.max_received {
            return refuse(codec::MAIL_LOOP, "loop", total);
        }
        if prepared.header_too_large() {
            return refuse(codec::HEADER_TOO_BIG, "header_too_large", total);
        }
        let outcome = crate::inbound::deliver(
            &self.inst,
            id,
            transaction.envelope.clone(),
            prepared,
            (InboundPath::Smtp, crate::inbound::HeaderBlock::InLimit),
        )
        .await;
        let reply = outcome.reply(id);
        if reply.code >= 400 {
            return refuse(reply, "delivery", total);
        }
        tracing::debug!(event = "mail_smtp_data_accepted", id = session, transaction = id, bytes = total, "a message was accepted");
        Ended::Reply(reply)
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
        // TLS ends the transaction (RFC 3207 4.2). The reset here removes the spool of open `BDAT` chunks on a blocking
        // thread, before the destructure below drops them (A-I2 of the final review).
        self.reset().await;
        if let Err(reason) = self.flush().await {
            log_end(&self.inst, &self.id, reason);
            return Err(());
        }
        let SmtpSession { inst, conn, mode, limits, id, dnsbl, .. } = self;
        match tokio::time::timeout(limits.idle, conn.start_tls(TLS_GO)).await {
            // A new reply buffer: no reply of the plain part reaches the TLS part, also when a later change does not
            // flush first (RFC 3207 4.2). The DNSBL lookups are of the client address, which TLS does not change.
            Ok(Ok(conn)) => Ok(SmtpSession {
                inst,
                conn,
                mode,
                limits,
                helo: None,
                extended: false,
                transaction: None,
                id,
                out: Vec::new(),
                dnsbl,
                chunks: None,
            }),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Minor 3 of the final re-review: the budget refusal and a full disk both give `452 4.3.1`, but only the full disk
    /// writes the `warn` line `mail_smtp_spool_failed` with a code. Another write error is `451 4.3.0` with the line.
    #[test]
    fn a_full_disk_is_not_the_budget() {
        let ids = LogIds { session: "01JSESSION".to_string(), transaction: "01JTX".to_string() };
        let cases = [
            (SpoolError::NoRoom, Refusal::NoRoom, ("mail_smtp_spool_full", tracing::Level::DEBUG, false)),
            (
                SpoolError::Io(std::io::Error::from(std::io::ErrorKind::StorageFull)),
                Refusal::NoRoom,
                ("mail_smtp_spool_failed", tracing::Level::WARN, true),
            ),
            (
                SpoolError::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
                Refusal::Failed,
                ("mail_smtp_spool_failed", tracing::Level::WARN, true),
            ),
        ];
        for (error, refusal, (event, level, has_code)) in cases {
            let (log, answer) = ferrobase_testlog::capture(|| log_spool_error(&ids, &error));
            assert_eq!(answer, refusal, "{error:?}");
            let lines: Vec<_> =
                log.events.iter().map(|line| (line.field("event"), line.level, line.field("code").is_some(), line.field("id"))).collect();
            assert_eq!(lines, [(Some(event), level, has_code, Some("01JSESSION"))], "{error:?}");
        }
    }

    /// A full disk that shows only at the flush answers and logs as a full disk at a write does. `/dev/full` gives
    /// `ENOSPC` for each write, and the bytes stay in the buffers until [`Spool::finish`].
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_full_disk_at_the_flush_is_a_failed_write() {
        let ids = LogIds { session: "01JSESSION".to_string(), transaction: "01JTX".to_string() };
        let file = tokio::fs::OpenOptions::new().write(true).open("/dev/full").await.expect("/dev/full opens");
        let mut spool = Spool { temp: None, file: Some(BufWriter::new(file)), len: 0, budget: SpoolBudget::new(1024) };
        spool.write(b"data").await.expect("the bytes stay in the buffer");
        let (log, answer) = ferrobase_testlog::capture_async(finish_spool(&ids, &mut spool)).await;
        assert_eq!(answer, Err(Refusal::NoRoom));
        let lines: Vec<_> =
            log.events.iter().map(|line| (line.field("event"), line.level, line.field("code").is_some(), line.field("id"))).collect();
        assert_eq!(lines, [(Some("mail_smtp_spool_failed"), tracing::Level::WARN, true, Some("01JSESSION"))]);
    }
}
