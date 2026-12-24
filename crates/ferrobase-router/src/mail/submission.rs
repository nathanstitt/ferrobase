//! The plain SMTP dialog of a `submission` port up to `STARTTLS` (ruling 19, checklist 17).
//!
//! The router greets `220 <mxHostname> ESMTP`, answers `EHLO` with `250-<mxHostname>` and `250 STARTTLS` (no AUTH and
//! no other extension), `HELO` with `250 <mxHostname>`, `NOOP` and `RSET` with `250`, `QUIT` with `221` and the close,
//! `STARTTLS` with `220 2.0.0 Ready`, and each other command with `530`. At most [`PLAIN_COMMANDS`] commands of at most
//! [`PLAIN_LINE`] bytes in [`PLAIN_TIME`]; more gives `421` and the close.
//!
//! The dialog reads one byte at a time, so it never reads past the CRLF of `STARTTLS`: a byte that the client sent after
//! it goes to the TLS handshake (which fails on it), never to the shard as plain text.
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    sync::watch,
};

use super::{LAST_WRITE, PLAIN_COMMANDS, PLAIN_LINE, PLAIN_TIME, bounded, stopped};
use ferrobase_sync::time::Timer;

/// The answer of a command other than those that the dialog takes.
const MUST: &[u8] = b"530 5.7.0 Must issue a STARTTLS command first\r\n";

/// The answer of `NOOP` and `RSET`.
const OK: &[u8] = b"250 2.0.0 OK\r\n";

/// The answer of `STARTTLS`.
const READY: &[u8] = b"220 2.0.0 Ready\r\n";

/// The answer of `QUIT`.
const BYE: &[u8] = b"221 2.0.0 Bye\r\n";

/// The answer of `STARTTLS` with a parameter.
const SYNTAX: &[u8] = b"501 5.5.4 Syntax error\r\n";

/// The last line of a dialog over a limit: too many commands, a line too long, or the time.
const LIMIT: &[u8] = b"421 4.7.0 Too many commands, bytes or seconds before STARTTLS\r\n";

/// One line of the client.
enum Line {
    /// The text, with no CRLF.
    Text(String),
    /// More than [`PLAIN_LINE`] bytes with no LF.
    TooLong,
    /// The end of the connection, or a read error.
    Ended,
}

/// How the dialog ends.
enum End {
    /// `STARTTLS`: the TLS handshake follows.
    Tls,
    /// The close, after the last line (if any).
    Close,
    /// Over the count of commands or the length of a line: `421`, then the close.
    Limit,
}

/// Runs the dialog on `io` with the greeting name `name`. Gives `io` after `STARTTLS`; `None` when the connection
/// ends (after `421` for a limit, or after `221`).
pub(super) async fn dialog<I>(mut io: I, name: &str, timer: &dyn Timer, cut: &mut watch::Receiver<bool>) -> Option<I>
where
    I: AsyncRead + AsyncWrite + Unpin,
{
    let deadline = timer.sleep(PLAIN_TIME);
    let end = tokio::select! {
        biased;
        end = steps(&mut io, name) => end,
        () = deadline => End::Limit,
        () = stopped(cut) => End::Close,
    };
    match end {
        End::Tls => Some(io),
        End::Close => None,
        End::Limit => {
            let _ = bounded(timer, LAST_WRITE, cut, io.write_all(LIMIT)).await;
            None
        }
    }
}

/// The commands of the dialog, up to its end.
async fn steps<I>(io: &mut I, name: &str) -> End
where
    I: AsyncRead + AsyncWrite + Unpin,
{
    let greeting = format!("220 {name} ESMTP\r\n");
    if io.write_all(greeting.as_bytes()).await.is_err() {
        return End::Close;
    }
    let ehlo = format!("250-{name}\r\n250 STARTTLS\r\n");
    let helo = format!("250 {name}\r\n");
    for index in 0..=PLAIN_COMMANDS {
        let text = match read_line(io).await {
            Line::Text(text) => text,
            Line::TooLong => return End::Limit,
            Line::Ended => return End::Close,
        };
        // The command after the last one that the limit allows is read whole (so the close leaves no byte unread), and
        // gets `421` in place of its answer.
        if index == PLAIN_COMMANDS {
            return End::Limit;
        }
        let (verb, rest) = text.split_once(' ').unwrap_or((text.as_str(), ""));
        let (answer, end): (&[u8], Option<End>) = match verb.to_ascii_uppercase().as_str() {
            "EHLO" => (ehlo.as_bytes(), None),
            "HELO" => (helo.as_bytes(), None),
            "NOOP" | "RSET" => (OK, None),
            "QUIT" => (BYE, Some(End::Close)),
            "STARTTLS" if rest.trim().is_empty() => (READY, Some(End::Tls)),
            "STARTTLS" => (SYNTAX, None),
            _ => (MUST, None),
        };
        if io.write_all(answer).await.is_err() {
            return End::Close;
        }
        if let Some(end) = end {
            return end;
        }
    }
    End::Limit
}

/// Reads one line, one byte at a time: never a byte past its LF. A line of more than [`PLAIN_LINE`] bytes is read to
/// its LF (at most [`PLAIN_LINE`] more bytes), so the close after `421` leaves no byte unread.
async fn read_line<I: AsyncRead + Unpin>(io: &mut I) -> Line {
    let mut line = Vec::with_capacity(64);
    let mut byte = [0_u8; 1];
    loop {
        if !matches!(io.read(&mut byte).await, Ok(1)) {
            return Line::Ended;
        }
        line.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
        if line.len() >= PLAIN_LINE {
            for _ in 0..PLAIN_LINE {
                if !matches!(io.read(&mut byte).await, Ok(1)) || byte[0] == b'\n' {
                    break;
                }
            }
            return Line::TooLong;
        }
    }
    let text = line.strip_suffix(b"\n").unwrap_or(&line);
    let text = text.strip_suffix(b"\r").unwrap_or(text);
    Line::Text(String::from_utf8_lossy(text).into_owned())
}
