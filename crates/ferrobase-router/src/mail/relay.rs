//! The relay of one message of the MX front to one org (plan 9-3, Task 8; rulings 22 and 23; checklist 9, 18 and 36).
//!
//! The router opens the org (at most [`OPEN_WAIT`]), connects to the listener socket of its shard, writes the one
//! preamble with the listener of the port, the client's address and the server name `-` (the session is plain: ruling
//! 23), and runs one SMTP client session in at most [`RELAY_TIME`]: the greeting, `EHLO` with the client's name
//! (ruling 22b: [`helo_name`]), `MAIL FROM`, the `RCPT` lines of the org, `DATA`, the bytes of the spool file (stuffed as
//! the client sent them), and `.`. When the outcome is known, the router sends `QUIT`, and a task of its own waits at
//! most [`QUIT_TIME`] for the answer: the client does not wait, and no answer changes the outcome.
//!
//! The outcome of an org ([`Outcome`]): a `2xx` at the end of the data is [`Outcome::Accepted`]; a `4xx` at any step, a
//! time limit, no shard, an org that does not open, or an answer that is not SMTP is [`Outcome::Later`]; a `5xx` is
//! [`Outcome::Refused`] with its line. When each `RCPT` gets a `5xx`, no `DATA` is sent and the first such line is the
//! outcome. A log line names the org and the step only: never an address or a byte of the message.
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use ferrobase_sync::time::Timer;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    net::UnixStream,
    sync::watch,
};

use super::{bounded, spool::SpoolReader};
use crate::lifecycle::Lifecycle;

/// The longest wait for the open of the org of a relay (ruling 22).
pub const OPEN_WAIT: Duration = Duration::from_secs(60);

/// The longest relay session to one org, from the connect to the answer of the end of the data (ruling 22).
pub const RELAY_TIME: Duration = Duration::from_secs(90);

/// The longest wait for the send of `QUIT`, and then for its answer, after the outcome is known (fix round 1, M1).
pub const QUIT_TIME: Duration = Duration::from_secs(5);

/// The longest line of an answer of a shard that the relay reads.
const ANSWER_LINE: usize = 1024;

/// The most lines of one answer of a shard.
const ANSWER_LINES: usize = 64;

/// The longest 5xx line of a shard that the client gets.
const REFUSAL_TEXT: usize = 512;

/// The outcome of the relay to one org.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The org took the message.
    Accepted,
    /// A temporary failure: the whole message gets `451` (the sender tries again).
    Later,
    /// A permanent refusal: the last line of the answer, with no CRLF.
    Refused(String),
}

/// One relay: the org, its recipients, and what each relay of the message shares.
pub(super) struct Job<'a> {
    /// The slug of the org.
    pub slug: &'a str,
    /// The addresses of the recipients of the org, as the client wrote them.
    pub recipients: &'a [String],
    /// The `MAIL FROM` line, with no CRLF.
    pub mail_from: &'a str,
    /// The name of `EHLO`: the client's own name ([`helo_name`]).
    pub helo: &'a str,
    /// The listener of the port (`<package>.<listener>`).
    pub listener: &'a str,
    /// The client's address.
    pub peer: SocketAddr,
    /// The bytes of the message.
    pub message: SpoolReader,
}

/// Relays `job` with the limits on `timer`; `cut` ends it ([`Outcome::Later`]).
pub(super) async fn relay(lifecycle: &Lifecycle, timer: Arc<dyn Timer>, mut cut: watch::Receiver<bool>, job: Job<'_>) -> Outcome {
    let Some(Ok(org)) = bounded(&*timer, OPEN_WAIT, &mut cut, lifecycle.get(job.slug)).await else {
        tracing::warn!(org = job.slug, step = "open", "the MX relay to an org did not run; the message gets 451");
        return Outcome::Later;
    };
    let path = org.shard().listen.clone();
    let session = async {
        let mut shard = UnixStream::connect(&path).await.map_err(|_| Step::Connect)?;
        let line = ferrobase_shard_protocol::preamble(job.slug, job.listener, job.peer, None);
        shard.write_all(line.as_bytes()).await.map_err(|_| Step::Connect)?;
        let mut reads = Reads { shard, buffer: Vec::new(), at: 0 };
        let outcome = session(&mut reads, &job).await?;
        Ok::<_, Step>((reads, outcome))
    };
    match bounded(&*timer, RELAY_TIME, &mut cut, session).await {
        Some(Ok((mut reads, outcome))) => {
            // The outcome is known, and a shard that does not take or answer `QUIT` changes nothing. `QUIT` goes out
            // now; the task waits for the answer, so the client does not. It holds the org until then.
            if let Some(Ok(())) = bounded(&*timer, QUIT_TIME, &mut cut, reads.send("QUIT")).await {
                ferrobase_spawn::spawn(async move {
                    let _ = bounded(&*timer, QUIT_TIME, &mut cut, reads.answer()).await;
                    drop(org);
                });
            }
            outcome
        }
        Some(Err(step)) => {
            tracing::warn!(org = job.slug, step = step.code(), "the MX relay to an org failed; the message gets 451");
            Outcome::Later
        }
        None => {
            tracing::warn!(org = job.slug, step = "time", "the MX relay to an org ended on its time limit; the message gets 451");
            Outcome::Later
        }
    }
}

/// The step of a relay that failed with no SMTP answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The connect or the preamble.
    Connect,
    /// A read of an answer: the end, an error, a line too long, or not SMTP.
    Answer,
    /// A write of a command or of the data.
    Write,
    /// A read of the spool file.
    Spool,
}

impl Step {
    fn code(self) -> &'static str {
        match self {
            Step::Connect => "connect",
            Step::Answer => "answer",
            Step::Write => "write",
            Step::Spool => "spool",
        }
    }
}

/// One answer of the shard: its code and its last line (no CRLF).
struct Answer {
    code: u16,
    last: String,
}

/// The SMTP session of `job` on the shard of `reads`, after the preamble, up to its outcome (the caller sends `QUIT`).
async fn session<S>(reads: &mut Reads<S>, job: &Job<'_>) -> Result<Outcome, Step>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let greeting = reads.answer().await?;
    if let Some(end) = not_ok(&greeting, 2) {
        return Ok(end);
    }
    let steps = [format!("EHLO {}", job.helo), job.mail_from.to_owned()];
    for command in &steps {
        let answer = reads.command(command).await?;
        if let Some(end) = not_ok(&answer, 2) {
            return Ok(end);
        }
    }
    let mut accepted = 0_usize;
    let mut first_refusal: Option<String> = None;
    for recipient in job.recipients {
        let answer = reads.command(&format!("RCPT TO:<{recipient}>")).await?;
        match not_ok(&answer, 2) {
            None => accepted += 1,
            Some(Outcome::Refused(line)) => {
                first_refusal.get_or_insert(line);
            }
            Some(other) => return Ok(other),
        }
    }
    if accepted == 0 {
        return Ok(Outcome::Refused(first_refusal.unwrap_or_else(|| "554 5.0.0 Refused".to_owned())));
    }
    let answer = reads.command("DATA").await?;
    if let Some(end) = not_ok(&answer, 3) {
        return Ok(end);
    }
    let mut at = 0_u64;
    while at < job.message.len() {
        let chunk = job.message.read_at(at).await.map_err(|_| Step::Spool)?;
        if chunk.is_empty() {
            return Err(Step::Spool);
        }
        reads.shard.write_all(&chunk).await.map_err(|_| Step::Write)?;
        at = at.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
    }
    reads.shard.write_all(b".\r\n").await.map_err(|_| Step::Write)?;
    reads.shard.flush().await.map_err(|_| Step::Write)?;
    let end = reads.answer().await?;
    Ok(not_ok(&end, 2).unwrap_or(Outcome::Accepted))
}

/// `None` when `answer` has the class `class` (2 or 3); else the outcome of its code.
fn not_ok(answer: &Answer, class: u16) -> Option<Outcome> {
    match answer.code / 100 {
        found if found == class => None,
        5 => Some(Outcome::Refused(refusal_text(&answer.last))),
        _ => Some(Outcome::Later),
    }
}

/// The name that the relay says to a shard (ruling 22b), from the argument `given` of the client's `EHLO` or `HELO`.
///
/// The name is `given` when it is a DNS name or an address literal (`[192.0.2.1]`, `[IPv6:2001:db8::1]`); else the
/// literal of `client`. It is never the name of the router, as the shard checks SPF of a null sender with this name.
pub(super) fn helo_name(given: &str, client: IpAddr) -> String {
    let literal = given.strip_prefix('[').and_then(|rest| rest.strip_suffix(']'));
    let good = match literal {
        Some(literal) => match literal.get(..5) {
            Some(tag) if tag.eq_ignore_ascii_case("IPv6:") => literal[5..].parse::<Ipv6Addr>().is_ok(),
            _ => literal.parse::<Ipv4Addr>().is_ok(),
        },
        None => ferrobase_shard_protocol::is_dns_name(given),
    };
    match client {
        _ if good => given.to_owned(),
        IpAddr::V4(address) => format!("[{address}]"),
        IpAddr::V6(address) => format!("[IPv6:{address}]"),
    }
}

/// The line of a 5xx answer of a shard for the client: printable ASCII only, at most [`REFUSAL_TEXT`] bytes.
fn refusal_text(line: &str) -> String {
    line.chars().filter(|char| (' '..='~').contains(char)).take(REFUSAL_TEXT).collect()
}

/// The reads and writes of a session on the shard side.
struct Reads<S> {
    shard: S,
    buffer: Vec<u8>,
    at: usize,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Reads<S> {
    /// The next byte of the shard.
    async fn byte(&mut self) -> Result<u8, Step> {
        if self.at >= self.buffer.len() {
            self.buffer.resize(4096, 0);
            let count = self.shard.read(&mut self.buffer).await.map_err(|_| Step::Answer)?;
            if count == 0 {
                return Err(Step::Answer);
            }
            self.buffer.truncate(count);
            self.at = 0;
        }
        let byte = self.buffer.get(self.at).copied().ok_or(Step::Answer)?;
        self.at += 1;
        Ok(byte)
    }

    /// One answer: the lines `ddd-…` up to the line `ddd …` (or `ddd`), each of the same code.
    async fn answer(&mut self) -> Result<Answer, Step> {
        let mut code = None;
        for _ in 0..ANSWER_LINES {
            let mut line = Vec::new();
            loop {
                let byte = self.byte().await?;
                if byte == b'\n' {
                    break;
                }
                if line.len() >= ANSWER_LINE {
                    return Err(Step::Answer);
                }
                line.push(byte);
            }
            let text = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(&line)).into_owned();
            let digits = text.get(..3).filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit())).ok_or(Step::Answer)?;
            let found: u16 = digits.parse().map_err(|_| Step::Answer)?;
            if !(200..600).contains(&found) || code.is_some_and(|code| code != found) {
                return Err(Step::Answer);
            }
            code = Some(found);
            match text.as_bytes().get(3) {
                Some(b'-') => {}
                None | Some(b' ') => return Ok(Answer { code: found, last: text }),
                Some(_) => return Err(Step::Answer),
            }
        }
        Err(Step::Answer)
    }

    /// Writes `command` and its CRLF, and reads its answer.
    async fn command(&mut self, command: &str) -> Result<Answer, Step> {
        self.send(command).await?;
        self.answer().await
    }

    /// Writes `command` and its CRLF.
    async fn send(&mut self, command: &str) -> Result<(), Step> {
        self.shard.write_all(format!("{command}\r\n").as_bytes()).await.map_err(|_| Step::Write)?;
        self.shard.flush().await.map_err(|_| Step::Write)
    }
}

#[cfg(test)]
mod tests {
    use super::helo_name;

    /// Ruling 22b: the literal of an IPv6 client has the `IPv6:` tag, and of an IPv4 client none. Twin: a good name
    /// stays.
    #[test]
    fn the_literal_of_the_client_address() {
        let v6 = "2001:db8::5".parse().unwrap();
        assert_eq!(helo_name("no name", v6), "[IPv6:2001:db8::5]");
        assert_eq!(helo_name("no name", "192.0.2.9".parse().unwrap()), "[192.0.2.9]");
        assert_eq!(helo_name("[ipv6:::1]", v6), "[ipv6:::1]");
        assert_eq!(helo_name("host.example", v6), "host.example");
    }
}
