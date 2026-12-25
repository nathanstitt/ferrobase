//! The MX front: store-and-forward by the domain of each recipient (plan 9-3, Task 8; rulings 22 and 23; checklist 8,
//! 18, 26, 28 and 36; the ruling of the coordinator on suspended orgs).
//!
//! The router serves SMTP itself on a port of kind `mx`: `220 <mxHostname> ESMTP`; `EHLO` with `PIPELINING`, `SIZE`,
//! `8BITMIME`, `SMTPUTF8` and (before TLS) `STARTTLS`, no AUTH; `HELO`, `MAIL`, `RCPT`, `DATA`, `RSET`, `NOOP`, `QUIT`
//! and `STARTTLS` (the router's certificate for `mxHostname`).
//!
//! - The org of a recipient comes only from the table of the verified mail domains (`DomainTable::mx_route`): an
//!   unknown or pending domain and a domain of a hidden, archived or purging org get the one line [`DENIED`]; a domain
//!   of a suspended org gets the temporary [`LATER`].
//! - Limits: a command line of at most [`MAX_LINE`] bytes; [`COMMAND_TIME`] for each command and for each read of the
//!   data; at most [`MAX_RECIPIENTS`] recipients and [`MAX_ORGS`] orgs in one transaction; at most [`MAX_TRANSACTIONS`]
//!   transactions and [`MAX_COMMANDS`] command lines on one connection; a message of at most
//!   `router.mail.maxMessageMb` (also the `SIZE` of `MAIL`); the sum cap of the spool; [`DRAIN_TIME`] in all to read
//!   and drop the rest of a refused message.
//! - Only `CRLF . CRLF` ends the data. A message with a bare CR or a bare LF is read to its end, goes to no org, and
//!   gets [`BARE`] (the ruling of the controller: a shard could read such a line end another way, SMTP smuggling).
//! - `DATA` writes the message to one spool file (`Spool`) in the form of the wire (the dots stay stuffed), then
//!   relays it to each org of the transaction at the same time ([`relay`]). Each org took it: `250`. Any org gave a
//!   `4xx`, a time-out or no shard: [`LATER`] for the whole message. Each org gave a `5xx`: the first `5xx` line in the
//!   order of the orgs. A mix of `5xx` and `250`: `250`. The spool file goes before the answer.
//! - The commands are read with the one line reader of the mail front ([`LineReader`]): a byte that the client sent
//!   after `STARTTLS` goes to the handshake (which fails on it), never into the session after it.
//!
//! No log line holds an address or a byte of a message.
use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use ferrobase_tls::conn_cap::ConnPermit;
use tokio::{
    io::{AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    sync::watch,
};

use super::{
    Inner, LAST_WRITE, MAIL_HANDSHAKE, bounded,
    line::{Line, LineReader, Peek},
    relay::{self, Job, Outcome},
    spool::SpoolFile,
};
use crate::{mail_domains::MxRoute, settings::MailPort};

/// The longest time of one command (from the write of the answer before it), and of one read of the data (ruling 22).
pub const COMMAND_TIME: Duration = Duration::from_secs(60);

/// The longest command line, with its CRLF (ruling 22, RFC 5321 4.5.3.1.4 for a text line).
pub const MAX_LINE: usize = 1000;

/// The most recipients of one transaction (ruling 22).
pub const MAX_RECIPIENTS: usize = 100;

/// The most orgs of one transaction (ruling 22).
pub const MAX_ORGS: usize = 8;

/// The most transactions (`MAIL` commands that passed) of one connection (ruling 22).
pub const MAX_TRANSACTIONS: usize = 10;

/// The most command lines of one connection (fix round 1, M2): ten transactions of [`MAX_RECIPIENTS`] recipients with
/// their `MAIL` and `DATA`, and 100 more.
pub const MAX_COMMANDS: usize = MAX_TRANSACTIONS * (MAX_RECIPIENTS + 2) + 100;

/// The longest time to read and drop the rest of a refused message (over its size or the room of the spool, with a
/// bare CR or LF, or after a failed write), in all (fix round 1, M2).
pub const DRAIN_TIME: Duration = Duration::from_secs(120);

/// The bytes of the message that wait in memory before one write to the spool file.
const WRITE_BATCH: usize = 256 * 1024;

/// The bytes of one read of the data.
const DATA_READ: usize = 64 * 1024;

/// The answer of `NOOP`, `RSET` and an accepted message.
const OK: &[u8] = b"250 2.0.0 OK\r\n";
/// The answer of an accepted `MAIL`.
const MAIL_OK: &[u8] = b"250 2.1.0 OK\r\n";
/// The answer of an accepted `RCPT`.
const RCPT_OK: &[u8] = b"250 2.1.5 OK\r\n";
/// The answer of `DATA`.
const GO_ON: &[u8] = b"354 End data with <CR><LF>.<CR><LF>\r\n";
/// The answer of `STARTTLS`.
const READY: &[u8] = b"220 2.0.0 Ready to start TLS\r\n";
/// The answer of `QUIT`.
const BYE: &[u8] = b"221 2.0.0 Bye\r\n";
/// The one refusal of a recipient whose domain routes to no org (identical for each cause).
pub const DENIED: &[u8] = b"550 5.7.1 Relaying denied\r\n";
/// A temporary failure: a recipient of a suspended org, or a message that an org did not take now.
pub const LATER: &[u8] = b"451 4.3.0 Temporary failure, try again later\r\n";
/// Over the recipients or the orgs of one transaction.
const TOO_MANY: &[u8] = b"452 4.5.3 Too many recipients\r\n";
/// Over the sum cap of the spool.
const NO_ROOM: &[u8] = b"452 4.3.1 Insufficient system storage\r\n";
/// Over the size of a message.
const TOO_BIG: &[u8] = b"552 5.3.4 Message size exceeds fixed limit\r\n";
/// The last line after [`COMMAND_TIME`].
const TIMEOUT: &[u8] = b"421 4.4.2 Timeout, closing the connection\r\n";
/// The last line after [`MAX_TRANSACTIONS`].
const TOO_MANY_TRANSACTIONS: &[u8] = b"421 4.7.0 Too many transactions, closing the connection\r\n";
/// The last line after [`MAX_COMMANDS`].
const TOO_MANY_COMMANDS: &[u8] = b"421 4.7.0 Too many commands, closing the connection\r\n";
/// The last line after [`DRAIN_TIME`].
const DRAIN_ENDED: &[u8] = b"421 4.4.2 The refused message did not end in time, closing the connection\r\n";
/// A message with a bare CR or a bare LF (the ruling of the controller on SMTP smuggling).
const BARE: &[u8] = b"554 5.6.0 Bare CR or LF not allowed\r\n";
/// The last line after a command over [`MAX_LINE`].
const LINE_TOO_LONG: &[u8] = b"500 5.5.2 Line too long\r\n";
/// A command that is not UTF-8.
const BAD_TEXT: &[u8] = b"500 5.5.2 Syntax error\r\n";
/// A command that the router does not take.
const UNKNOWN: &[u8] = b"502 5.5.1 Command not implemented\r\n";
/// A command with a bad argument.
const SYNTAX: &[u8] = b"501 5.5.4 Syntax error in parameters\r\n";
/// A bad address.
const BAD_ADDRESS: &[u8] = b"501 5.1.3 Bad address syntax\r\n";
/// A parameter that the router does not take.
const BAD_PARAMETER: &[u8] = b"555 5.5.4 Parameter not supported\r\n";
/// `MAIL` before `EHLO` or `HELO`.
const HELO_FIRST: &[u8] = b"503 5.5.1 Send EHLO first\r\n";
/// `MAIL` in a transaction.
const NESTED: &[u8] = b"503 5.5.1 Nested MAIL command\r\n";
/// `RCPT` or `DATA` with no transaction.
const MAIL_FIRST: &[u8] = b"503 5.5.1 Send MAIL first\r\n";
/// `DATA` with no recipient.
const NO_RECIPIENTS: &[u8] = b"503 5.5.1 No valid recipients\r\n";
/// `STARTTLS` after TLS.
const TLS_ACTIVE: &[u8] = b"503 5.5.1 TLS already active\r\n";

/// A stream of a connection: plain, or TLS after `STARTTLS`.
trait Stream: Peek + AsyncWrite + Send {}

impl<T: Peek + AsyncWrite + Send> Stream for T {}

/// The reads and writes of one connection.
struct Conn {
    io: Box<dyn Stream>,
    /// The reader of the command lines; it holds the bytes that a read of the data took after the end of the data (the
    /// commands that the client pipelined).
    reader: LineReader,
    tls: bool,
}

impl Conn {
    /// One command line (see the module doc of [`LineReader`] for the STARTTLS boundary).
    async fn command(&mut self) -> Line {
        if self.tls {
            self.reader.line_past_tls(&mut self.io, MAX_LINE, 0).await
        } else {
            self.reader.line(&mut self.io, MAX_LINE, 0).await
        }
    }

    /// The next bytes of the data: the held bytes of the reader first, else one read of at most [`DATA_READ`]; empty
    /// at the end.
    async fn chunk(&mut self) -> Vec<u8> {
        if !self.reader.is_empty() {
            return self.reader.take_held();
        }
        let mut bytes = vec![0_u8; DATA_READ];
        match self.io.read(&mut bytes).await {
            Ok(count) => {
                bytes.truncate(count);
                bytes
            }
            Err(_) => Vec::new(),
        }
    }

    /// Writes `bytes`; false when the write failed.
    async fn write(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        self.io.write_all(bytes).await.is_ok() && self.io.flush().await.is_ok()
    }
}

/// One transaction.
struct Transaction {
    /// The `MAIL FROM` line for the relay (the path and the parameters that the relay passes on).
    mail_from: String,
    /// Each accepted recipient, as the client wrote it, with the slug of its org.
    recipients: Vec<(String, String)>,
    /// The orgs of the recipients, in the order of their first recipient.
    orgs: Vec<String>,
}

/// What a command does next.
enum Next {
    /// The answer, written at the start of the next turn.
    Answer(Vec<u8>),
    /// The last line, then the close.
    Close(Vec<u8>),
    /// `STARTTLS` was accepted.
    StartTls,
    /// `DATA` was accepted.
    Data,
}

/// The state of one connection.
struct Session {
    inner: Arc<Inner>,
    port: MailPort,
    peer: SocketAddr,
    /// The name that the relays say (ruling 22b); `None` before `EHLO` or `HELO`.
    helo: Option<String>,
    transaction: Option<Transaction>,
    transactions: usize,
}

/// One MX connection, from the greeting to its end. `_early` is the place of its address: it stays until the end of the
/// connection (the end of this function), as no org is known from the connection.
pub(super) async fn session<I>(
    inner: Arc<Inner>,
    io: I,
    peer: SocketAddr,
    port: MailPort,
    _early: ConnPermit,
    cut: &mut watch::Receiver<bool>,
) where
    I: Peek + AsyncWrite + Send + 'static,
{
    let peer = SocketAddr::new(peer.ip().to_canonical(), peer.port());
    let mut conn = Conn { io: Box::new(io), reader: LineReader::default(), tls: false };
    let mut answer = format!("220 {} ESMTP\r\n", inner.greeting).into_bytes();
    let mut session = Session { inner, port, peer, helo: None, transaction: None, transactions: 0 };
    let mut commands = 0_usize;
    loop {
        let timer = Arc::clone(&session.inner.timer);
        let turn = async { if conn.write(&answer).await { conn.command().await } else { Line::Ended } };
        let line = match bounded(&*timer, COMMAND_TIME, cut, turn).await {
            Some(Line::Text(line)) => line,
            Some(Line::TooLong) => return last(&mut conn, &*timer, cut, LINE_TOO_LONG).await,
            Some(Line::Ended) => return,
            None if *cut.borrow() => return,
            None => return last(&mut conn, &*timer, cut, TIMEOUT).await,
        };
        commands += 1;
        if commands > MAX_COMMANDS {
            return last(&mut conn, &*timer, cut, TOO_MANY_COMMANDS).await;
        }
        answer = match session.command(&line, conn.tls) {
            Next::Answer(bytes) => bytes,
            Next::Close(bytes) => return last(&mut conn, &*timer, cut, &bytes).await,
            Next::StartTls => match session.start_tls(conn, cut).await {
                Some(next) => {
                    conn = next;
                    Vec::new()
                }
                None => return,
            },
            Next::Data => match session.data(&mut conn, cut).await {
                Next::Answer(bytes) => bytes,
                Next::Close(bytes) => return last(&mut conn, &*timer, cut, &bytes).await,
                Next::StartTls | Next::Data => return,
            },
        };
    }
}

/// Writes the last line `bytes` (none when empty) and closes the connection.
async fn last(conn: &mut Conn, timer: &dyn ferrobase_sync::time::Timer, cut: &mut watch::Receiver<bool>, bytes: &[u8]) {
    let write = async {
        let _ = conn.write(bytes).await;
        let _ = conn.io.shutdown().await;
    };
    let _ = bounded(timer, LAST_WRITE, cut, write).await;
}

impl Session {
    /// The answer of the command `line`.
    fn command(&mut self, line: &[u8], tls: bool) -> Next {
        let Ok(text) = std::str::from_utf8(line) else { return Next::Answer(BAD_TEXT.to_vec()) };
        let (verb, rest) = text.split_once(' ').unwrap_or((text, ""));
        let rest = rest.trim();
        match verb.to_ascii_uppercase().as_str() {
            "EHLO" | "HELO" if rest.is_empty() => Next::Answer(SYNTAX.to_vec()),
            "EHLO" => {
                self.helo = Some(relay::helo_name(rest, self.peer.ip()));
                self.transaction = None;
                Next::Answer(self.ehlo(tls).into_bytes())
            }
            "HELO" => {
                self.helo = Some(relay::helo_name(rest, self.peer.ip()));
                self.transaction = None;
                Next::Answer(format!("250 {}\r\n", self.inner.greeting).into_bytes())
            }
            "MAIL" => self.mail(rest),
            "RCPT" => Next::Answer(self.rcpt(rest).to_vec()),
            "DATA" if !rest.is_empty() => Next::Answer(SYNTAX.to_vec()),
            "DATA" => match &self.transaction {
                None => Next::Answer(MAIL_FIRST.to_vec()),
                Some(transaction) if transaction.recipients.is_empty() => Next::Answer(NO_RECIPIENTS.to_vec()),
                Some(_) => Next::Data,
            },
            "RSET" => {
                self.transaction = None;
                Next::Answer(OK.to_vec())
            }
            "NOOP" => Next::Answer(OK.to_vec()),
            "QUIT" => Next::Close(BYE.to_vec()),
            "STARTTLS" if tls => Next::Answer(TLS_ACTIVE.to_vec()),
            "STARTTLS" if !rest.is_empty() => Next::Answer(SYNTAX.to_vec()),
            "STARTTLS" => Next::StartTls,
            _ => Next::Answer(UNKNOWN.to_vec()),
        }
    }

    /// The answer of `EHLO`.
    fn ehlo(&self, tls: bool) -> String {
        let name = &self.inner.greeting;
        let size = self.inner.max_message;
        let last = if tls { "250 SMTPUTF8\r\n" } else { "250-SMTPUTF8\r\n250 STARTTLS\r\n" };
        format!("250-{name}\r\n250-PIPELINING\r\n250-SIZE {size}\r\n250-8BITMIME\r\n{last}")
    }

    /// `MAIL FROM:<path> [SIZE=n] [BODY=7BIT|8BITMIME] [SMTPUTF8]`.
    fn mail(&mut self, rest: &str) -> Next {
        if self.helo.is_none() {
            return Next::Answer(HELO_FIRST.to_vec());
        }
        if self.transaction.is_some() {
            return Next::Answer(NESTED.to_vec());
        }
        if self.transactions >= MAX_TRANSACTIONS {
            return Next::Close(TOO_MANY_TRANSACTIONS.to_vec());
        }
        let Some((path, params)) = path_of(rest, "FROM:") else { return Next::Answer(BAD_ADDRESS.to_vec()) };
        if !path.is_empty() && !is_address(path) {
            return Next::Answer(BAD_ADDRESS.to_vec());
        }
        let mut mail_from = format!("MAIL FROM:<{path}>");
        for param in params.split_ascii_whitespace() {
            let (key, value) = param.split_once('=').unwrap_or((param, ""));
            match (key.to_ascii_uppercase().as_str(), value.to_ascii_uppercase().as_str()) {
                ("SIZE", size) => match size.parse::<u64>() {
                    Ok(size) if size > self.inner.max_message => return Next::Answer(TOO_BIG.to_vec()),
                    Ok(_) => {}
                    Err(_) => return Next::Answer(SYNTAX.to_vec()),
                },
                ("BODY", "7BIT") => {}
                ("BODY", "8BITMIME") => mail_from.push_str(" BODY=8BITMIME"),
                ("SMTPUTF8", "") => mail_from.push_str(" SMTPUTF8"),
                ("BODY" | "SMTPUTF8", _) => return Next::Answer(SYNTAX.to_vec()),
                _ => return Next::Answer(BAD_PARAMETER.to_vec()),
            }
        }
        self.transactions += 1;
        self.transaction = Some(Transaction { mail_from, recipients: Vec::new(), orgs: Vec::new() });
        Next::Answer(MAIL_OK.to_vec())
    }

    /// `RCPT TO:<local@domain>`: the org comes from the domain only.
    fn rcpt(&mut self, rest: &str) -> &'static [u8] {
        let Some(transaction) = self.transaction.as_mut() else { return MAIL_FIRST };
        let Some((path, params)) = path_of(rest, "TO:") else { return BAD_ADDRESS };
        if !params.trim().is_empty() {
            return BAD_PARAMETER;
        }
        if !is_address(path) {
            return BAD_ADDRESS;
        }
        let Some((_, domain)) = path.rsplit_once('@') else { return BAD_ADDRESS };
        let slug = match self.inner.domains.mx_route(domain) {
            None => return DENIED,
            Some(MxRoute::Suspended(_)) => return LATER,
            Some(MxRoute::Active(slug)) => slug,
        };
        if transaction.recipients.len() >= MAX_RECIPIENTS {
            return TOO_MANY;
        }
        if !transaction.orgs.contains(&slug) {
            if transaction.orgs.len() >= MAX_ORGS {
                return TOO_MANY;
            }
            transaction.orgs.push(slug.clone());
        }
        transaction.recipients.push((path.to_owned(), slug));
        RCPT_OK
    }

    /// `STARTTLS`: `220`, then the handshake in [`MAIL_HANDSHAKE`]. A byte that the client sent after the command stays
    /// in the stream ([`LineReader`]); a byte held from the data ends the connection. After the handshake the client
    /// says `EHLO` again (RFC 3207).
    async fn start_tls(&mut self, mut conn: Conn, cut: &mut watch::Receiver<bool>) -> Option<Conn> {
        let timer = Arc::clone(&self.inner.timer);
        if !conn.reader.is_empty() {
            return None;
        }
        let Some(true) = bounded(&*timer, COMMAND_TIME, cut, conn.write(READY)).await else { return None };
        let accept = self.inner.acceptor.accept(conn.io);
        let Some(Ok(tls)) = bounded(&*timer, MAIL_HANDSHAKE, cut, accept).await else { return None };
        self.helo = None;
        self.transaction = None;
        Some(Conn { io: Box::new(tls), reader: LineReader::default(), tls: true })
    }

    /// `DATA`: the spool file, `354`, the message, then the relays and the one answer.
    async fn data(&mut self, conn: &mut Conn, cut: &mut watch::Receiver<bool>) -> Next {
        let Some(transaction) = self.transaction.take() else { return Next::Answer(MAIL_FIRST.to_vec()) };
        let Some(spool) = self.inner.spool.clone() else { return Next::Answer(LATER.to_vec()) };
        if spool.is_full() {
            return Next::Answer(NO_ROOM.to_vec());
        }
        let mut file = match spool.create() {
            Ok(file) => file,
            Err(error) => {
                tracing::error!(error = %error, "the MX front cannot make a spool file; the message gets 451");
                return Next::Answer(LATER.to_vec());
            }
        };
        let timer = Arc::clone(&self.inner.timer);
        if bounded(&*timer, COMMAND_TIME, cut, conn.write(GO_ON)).await != Some(true) {
            return Next::Close(Vec::new());
        }
        let received = match self.receive(conn, &mut file, cut).await {
            Ok(received) => received,
            Err(last) => {
                file.remove().await;
                return Next::Close(last);
            }
        };
        let answer = match received {
            Received::Whole => self.relay_all(&transaction, &file, cut).await,
            Received::TooBig => TOO_BIG.to_vec(),
            Received::NoRoom => NO_ROOM.to_vec(),
            Received::Bare => BARE.to_vec(),
            Received::Failed => LATER.to_vec(),
        };
        // The file goes before the answer (checklist 26).
        file.remove().await;
        Next::Answer(answer)
    }

    /// Reads the data to its end into `file`. `Err` with the last line for a connection that ends (empty: no line).
    /// After a refusal the rest is read and dropped for at most [`DRAIN_TIME`] in all.
    async fn receive(&self, conn: &mut Conn, file: &mut SpoolFile, cut: &mut watch::Receiver<bool>) -> Result<Received, Vec<u8>> {
        let timer = Arc::clone(&self.inner.timer);
        let mut end = DataEnd::default();
        let mut bare = false;
        let mut size = 0_u64;
        let mut pending: Vec<u8> = Vec::new();
        let mut received = Received::Whole;
        let mut drain: Option<Pin<Box<dyn Future<Output = ()> + Send>>> = None;
        loop {
            let read = bounded(&*timer, COMMAND_TIME, cut, conn.chunk());
            let read = match drain.as_mut() {
                Some(deadline) => tokio::select! {
                    biased;
                    read = read => read,
                    () = deadline.as_mut() => return Err(DRAIN_ENDED.to_vec()),
                },
                None => read.await,
            };
            let chunk = match read {
                Some(chunk) if chunk.is_empty() => return Err(Vec::new()),
                Some(chunk) => chunk,
                None if *cut.borrow() => return Err(Vec::new()),
                None => return Err(TIMEOUT.to_vec()),
            };
            let mut message = Vec::with_capacity(chunk.len());
            let used = end.feed(&chunk, &mut message, &mut bare);
            size = size.saturating_add(u64::try_from(message.len()).unwrap_or(u64::MAX));
            if received == Received::Whole && bare {
                received = Received::Bare;
            }
            if received == Received::Whole && size > self.inner.max_message {
                received = Received::TooBig;
            }
            if received == Received::Whole && !file.reserve(u64::try_from(message.len()).unwrap_or(u64::MAX)) {
                received = Received::NoRoom;
            }
            if received == Received::Whole {
                pending.extend_from_slice(&message);
            } else {
                pending.clear();
            }
            if (pending.len() >= WRITE_BATCH || (used.is_some() && !pending.is_empty()))
                && let Err(error) = file.write(std::mem::take(&mut pending)).await
            {
                tracing::error!(error = %error, "the MX front cannot write a spool file; the message gets 451");
                received = Received::Failed;
            }
            if let Some(used) = used {
                // The bytes after the end of the data are the next commands of the client (PIPELINING).
                conn.reader.give_back(chunk.get(used..).unwrap_or_default());
                return Ok(received);
            }
            if received != Received::Whole && drain.is_none() {
                drain = Some(timer.sleep(DRAIN_TIME));
            }
        }
    }

    /// Relays the message of `file` to each org of `transaction` at the same time, and gives the one answer.
    async fn relay_all(&self, transaction: &Transaction, file: &SpoolFile, cut: &watch::Receiver<bool>) -> Vec<u8> {
        let Some(message) = file.reader() else { return LATER.to_vec() };
        // `MAIL`, which made the transaction, needs `EHLO` or `HELO` first.
        let Some(helo) = self.helo.as_deref() else { return LATER.to_vec() };
        let groups: Vec<(&str, Vec<String>)> = transaction
            .orgs
            .iter()
            .map(|slug| {
                let recipients = transaction.recipients.iter().filter(|(_, of)| of == slug).map(|(address, _)| address.clone()).collect();
                (slug.as_str(), recipients)
            })
            .collect();
        let relays: Vec<Pin<Box<dyn Future<Output = Outcome> + Send + '_>>> = groups
            .iter()
            .map(|group| {
                let job = Job {
                    slug: group.0,
                    recipients: &group.1,
                    mail_from: &transaction.mail_from,
                    helo,
                    listener: &self.port.listener,
                    peer: self.peer,
                    message: message.clone(),
                };
                Box::pin(relay::relay(&self.inner.lifecycle, Arc::clone(&self.inner.timer), cut.clone(), job))
                    as Pin<Box<dyn Future<Output = Outcome> + Send + '_>>
            })
            .collect();
        answer_of(&join_all(relays).await)
    }
}

/// The one answer of a message from the outcome of each org (ruling 22): any [`Outcome::Later`] gives [`LATER`]; each
/// org [`Outcome::Refused`] gives the first refusal line; else `250`.
fn answer_of(outcomes: &[Outcome]) -> Vec<u8> {
    if outcomes.is_empty() || outcomes.contains(&Outcome::Later) {
        return LATER.to_vec();
    }
    let refusals: Vec<&String> = outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            Outcome::Refused(line) => Some(line),
            Outcome::Accepted | Outcome::Later => None,
        })
        .collect();
    match refusals.first() {
        Some(first) if refusals.len() == outcomes.len() => format!("{first}\r\n").into_bytes(),
        _ => OK.to_vec(),
    }
}

/// How the data of a message ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Received {
    /// The message is in the spool file.
    Whole,
    /// Over the size of a message: the rest was read and dropped.
    TooBig,
    /// Over the sum cap of the spool: the rest was read and dropped.
    NoRoom,
    /// A bare CR or a bare LF: the rest was read and dropped, and no org gets the message.
    Bare,
    /// A write of the spool file failed.
    Failed,
}

/// The place of the reader in the lines of the data: it finds the end (`CRLF . CRLF`, or `. CRLF` as the first line).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum DataEnd {
    /// At the start of a line.
    #[default]
    LineStart,
    /// In a line.
    Mid,
    /// After a CR in a line.
    Cr,
    /// After a `.` at the start of a line (not yet in the message).
    Dot,
    /// After `.` and CR at the start of a line (not yet in the message).
    DotCr,
}

impl DataEnd {
    /// Adds the bytes of `chunk` that belong to the message to `message`; `Some(n)` when the end of the data is at the
    /// byte `n - 1` of `chunk` (the bytes from `n` are not data). Only `CRLF . CRLF` ends the data. `bare` becomes true at
    /// an LF with no CR before it or a CR with no LF after it (a shard could read such a line end another way: SMTP
    /// smuggling).
    fn feed(&mut self, chunk: &[u8], message: &mut Vec<u8>, bare: &mut bool) -> Option<usize> {
        for (index, &byte) in chunk.iter().enumerate() {
            *self = match (*self, byte) {
                (DataEnd::DotCr, b'\n') => {
                    *self = DataEnd::LineStart;
                    return Some(index + 1);
                }
                (DataEnd::LineStart, b'.') => DataEnd::Dot,
                (DataEnd::Dot, b'\r') => DataEnd::DotCr,
                (DataEnd::Dot, other) => {
                    *bare |= other == b'\n';
                    message.extend_from_slice(&[b'.', other]);
                    DataEnd::Mid
                }
                (DataEnd::DotCr, other) => {
                    *bare = true;
                    message.extend_from_slice(b".\r");
                    message.push(other);
                    DataEnd::after_cr(other)
                }
                (DataEnd::Cr, other) => {
                    *bare |= other != b'\n';
                    message.push(other);
                    DataEnd::after_cr(other)
                }
                (DataEnd::LineStart | DataEnd::Mid, b'\r') => {
                    message.push(b'\r');
                    DataEnd::Cr
                }
                (DataEnd::LineStart | DataEnd::Mid, b'\n') => {
                    *bare = true;
                    message.push(b'\n');
                    DataEnd::Mid
                }
                (DataEnd::LineStart | DataEnd::Mid, other) => {
                    message.push(other);
                    DataEnd::Mid
                }
            };
        }
        None
    }

    /// The place after the byte `byte` that follows a CR.
    fn after_cr(byte: u8) -> DataEnd {
        match byte {
            b'\n' => DataEnd::LineStart,
            b'\r' => DataEnd::Cr,
            _ => DataEnd::Mid,
        }
    }
}

/// The path and the parameters of `MAIL FROM:<path> params` or `RCPT TO:<path> params` (`word` is `FROM:` or `TO:`, in
/// any case; a space after it is taken).
fn path_of<'a>(rest: &'a str, word: &str) -> Option<(&'a str, &'a str)> {
    let head = rest.get(..word.len())?;
    if !head.eq_ignore_ascii_case(word) {
        return None;
    }
    let after = rest.get(word.len()..)?.trim_start();
    let inside = after.strip_prefix('<')?;
    let (path, params) = inside.split_once('>')?;
    Some((path, params))
}

/// True for an address `local@domain` with no control byte, no space and no `<`: the relay writes it in a command
/// line of its own.
fn is_address(path: &str) -> bool {
    let clean = !path.chars().any(|char| char.is_control() || char == ' ' || char == '<' || char == '>');
    clean && path.rsplit_once('@').is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
}

/// Polls each of `futures` until each one ended; gives their outputs in their order.
async fn join_all<T>(mut futures: Vec<Pin<Box<dyn Future<Output = T> + Send + '_>>>) -> Vec<T> {
    let mut outputs: Vec<Option<T>> = futures.iter().map(|_| None).collect();
    std::future::poll_fn(|context: &mut Context<'_>| {
        let mut open = false;
        for (future, output) in futures.iter_mut().zip(outputs.iter_mut()) {
            if output.is_none() {
                match future.as_mut().poll(context) {
                    Poll::Ready(value) => *output = Some(value),
                    Poll::Pending => open = true,
                }
            }
        }
        if open { Poll::Pending } else { Poll::Ready(()) }
    })
    .await;
    outputs.into_iter().flatten().collect()
}
