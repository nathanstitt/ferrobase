//! The text form of the session: the parse of one command line with `smtp-proto` (`Request::parse`), the replies, the
//! EHLO list and the check of a HELO or EHLO name (rulings 4, 9; B3).
//!
//! B3: `Request::parse` parses one line and gives an error kind for each bad line, which [`parse`] maps to `500 5.5.2`
//! (an unknown command), `501 5.5.4` (a bad argument) or `555 5.5.4` (a parameter of an extension that the server does
//! not offer, RFC 5321 4.1.1.11). `Response::write` writes a one-line reply. `EhloResponse::write` is not used: it adds a
//! fixed text after the host name, writes the extensions in the order of its bit values, and writes no last `250 ` line
//! when the list is empty. [`write_ehlo`] writes the list of spec 12.1 in its own order.

use std::borrow::Cow;
use std::net::{Ipv4Addr, Ipv6Addr};

use smtp_proto::{Error, MAIL_BODY_7BIT, MAIL_BODY_8BITMIME, MAIL_SMTPUTF8, MailFrom, RcptTo, Request, Response};

/// One reply of one line: the code, the enhanced status code (RFC 3463) and the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The reply code (RFC 5321 4.2).
    pub code: u16,
    /// The three numbers of the enhanced status code.
    pub status: [u8; 3],
    /// The text after the codes. It holds no text of the client.
    pub text: Cow<'static, str>,
}

impl Reply {
    /// A reply with a fixed text.
    #[must_use]
    pub const fn fixed(code: u16, status: [u8; 3], text: &'static str) -> Reply {
        Reply { code, status, text: Cow::Borrowed(text) }
    }

    /// Adds the reply to `out` (`Response::write` of `smtp-proto`).
    pub fn write_to(&self, out: &mut Vec<u8>) {
        let [class, subject, detail] = self.status;
        // A write to a `Vec` does not fail.
        let _ = Response::new(self.code, class, subject, detail, self.text.as_ref()).write(out);
    }
}

/// `250 2.0.0 Ok`.
pub const OK: Reply = Reply::fixed(250, [2, 0, 0], "Ok");
/// The reply to an accepted `MAIL FROM`.
pub const SENDER_OK: Reply = Reply::fixed(250, [2, 1, 0], "Sender ok");
/// The reply to an accepted `RCPT TO`.
pub const RECIPIENT_OK: Reply = Reply::fixed(250, [2, 1, 5], "Recipient ok");
/// The reply to `QUIT`.
pub const BYE: Reply = Reply::fixed(221, [2, 0, 0], "Bye");
/// The reply to `VRFY`: the server does not tell whether an address exists (RFC 5321 3.5.3).
pub const CANNOT_VERIFY: Reply = Reply::fixed(252, [2, 5, 0], "Cannot verify the address; send the message");
/// The reply to `HELP`.
pub const HELP: Reply = Reply::fixed(214, [2, 0, 0], "See RFC 5321");
/// The reply to `DATA` before the data. It has no enhanced status code: RFC 3463 gives none to a `3xx` reply.
pub const START_DATA: &[u8] = b"354 End data with <CR><LF>.<CR><LF>\r\n";
/// The reply to a command that this server does not serve here (`EXPN`, `AUTH` on port 25, STARTTLS when it is not
/// offered).
pub const NOT_SERVED: Reply = Reply::fixed(502, [5, 5, 1], "Command not implemented");
/// A command out of order (RFC 5321 4.1.4).
pub const BAD_SEQUENCE: Reply = Reply::fixed(503, [5, 5, 1], "Bad sequence of commands");
/// An unknown command.
pub const UNKNOWN: Reply = Reply::fixed(500, [5, 5, 2], "Command not recognized");
/// A command line longer than [`super::MAX_LINE`] (ruling 5): the connection closes after it.
pub const LINE_TOO_LONG: Reply = Reply::fixed(500, [5, 5, 2], "Line too long");
/// A bad argument of a command.
pub const BAD_ARGUMENT: Reply = Reply::fixed(501, [5, 5, 4], "Syntax error in parameters or arguments");
/// A parameter of an extension that the server does not offer.
pub const UNKNOWN_PARAMETER: Reply = Reply::fixed(555, [5, 5, 4], "Parameter not recognized or not implemented");
/// A `SIZE` above `maxMessageBytes` (spec 12.1).
pub const TOO_BIG: Reply = Reply::fixed(552, [5, 3, 4], "Message size exceeds the limit");
/// A header block above `MAX_HEADER_BLOCK_BYTES` at the end of the data (owner answer Q4).
pub const HEADER_TOO_BIG: Reply = Reply::fixed(552, [5, 3, 4], "Header section too large");
/// More `Received` fields than `maxReceivedHeaders` (ruling 13).
pub const MAIL_LOOP: Reply = Reply::fixed(554, [5, 4, 6], "Too many Received header fields (mail loop)");
/// A message with no byte after the strip of our own `Authentication-Results` (ruling 28).
pub const EMPTY_MESSAGE: Reply = Reply::fixed(554, [5, 6, 0], "Message is empty");
/// A failure of this server (the spool, a read, a task): the client tries again later.
pub const LOCAL_ERROR: Reply = Reply::fixed(451, [4, 3, 0], "Temporary local problem, try again later");
/// The spool budget (`spoolBudget`) is used up, or the disk of the files root has less free space than
/// `spoolFreeMargin` (RFC 3463 4.3.1): the client tries again later.
pub const INSUFFICIENT_STORAGE: Reply = Reply::fixed(452, [4, 3, 1], "Insufficient system storage");
/// The reply to a `BDAT` chunk that is not the last.
pub const CHUNK_OK: Reply = Reply::fixed(250, [2, 0, 0], "Chunk received");

/// The reply to an accepted message: `250 2.0.0 Ok <id>`, with the transaction id (ruling 12).
#[must_use]
pub fn accepted(id: &str) -> Reply {
    Reply { code: 250, status: [2, 0, 0], text: Cow::Owned(format!("Ok {id}")) }
}
/// The reply to each command after the stop of the listener (ruling 26).
pub const SHUTTING_DOWN: Reply = Reply::fixed(421, [4, 3, 2], "Service shutting down");
/// The text that the listen layer writes when the client is idle too long (spec 12.1).
pub const IDLE_CLOSE: &[u8] = b"421 4.4.2 Idle timeout\r\n";

/// Adds the greeting `220 <hostname> ESMTP` to `out`.
pub fn write_greeting(out: &mut Vec<u8>, hostname: &str) {
    out.extend_from_slice(b"220 ");
    out.extend_from_slice(hostname.as_bytes());
    out.extend_from_slice(b" ESMTP\r\n");
}

/// Adds the reply to `HELO` to `out`: `250 <hostname>`.
pub fn write_helo(out: &mut Vec<u8>, hostname: &str) {
    out.extend_from_slice(b"250 ");
    out.extend_from_slice(hostname.as_bytes());
    out.extend_from_slice(b"\r\n");
}

/// Adds the reply to `EHLO` to `out`: the host name, then the extensions of spec 12.1 in this order: `PIPELINING`,
/// `SIZE <max_bytes>`, `8BITMIME`, `SMTPUTF8`, `ENHANCEDSTATUSCODES`, `CHUNKING`, and `STARTTLS` when `starttls` is
/// true. No `AUTH` and no `BINARYMIME` (ruling 8).
pub fn write_ehlo(out: &mut Vec<u8>, hostname: &str, max_bytes: u64, starttls: bool) {
    let size = format!("SIZE {max_bytes}");
    let mut lines: Vec<&str> = vec![hostname, "PIPELINING", &size, "8BITMIME", "SMTPUTF8", "ENHANCEDSTATUSCODES", "CHUNKING"];
    if starttls {
        lines.push("STARTTLS");
    }
    let last = lines.len().saturating_sub(1);
    for (index, line) in lines.iter().enumerate() {
        out.extend_from_slice(if index == last { b"250 " } else { b"250-" });
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
}

/// The command of `line` (one line with its `\n`), or the reply to a bad line.
///
/// # Errors
/// `500 5.5.2` for an unknown command, `501 5.5.4` for a bad argument, `555 5.5.4` for a parameter that the server does
/// not know. `STARTTLS` with an argument is `501 5.5.4` (RFC 3207 4: the command has no parameters); `smtp-proto` skips
/// the rest of that line.
pub fn parse(line: &[u8]) -> Result<Request<String>, Reply> {
    match Request::parse(&mut line.iter()) {
        Ok(Request::StartTls) if line.trim_ascii().len() > b"STARTTLS".len() => Err(BAD_ARGUMENT),
        Ok(request) => Ok(request.into_owned()),
        Err(Error::UnknownCommand) => Err(UNKNOWN),
        Err(Error::UnsupportedParameter { .. }) => Err(UNKNOWN_PARAMETER),
        Err(Error::InvalidSenderAddress | Error::InvalidRecipientAddress | Error::SyntaxError { .. } | Error::InvalidParameter { .. }) => {
            Err(BAD_ARGUMENT)
        }
        // A whole line cannot need more data, and the other kinds are of a reply, not of a command.
        Err(Error::NeedsMoreData { .. } | Error::ResponseTooLong | Error::InvalidResponse { .. }) => Err(UNKNOWN),
    }
}

/// True when `MAIL FROM` has only the parameters of the extensions that the server offers: `SIZE`, `BODY=7BIT`,
/// `BODY=8BITMIME` and `SMTPUTF8` (RFC 5321 4.1.1.11). `smtp-proto` also parses the parameters of DSN, DELIVERBY,
/// FUTURERELEASE, MT-PRIORITY, MTRK, REQUIRETLS, BINARYMIME and AUTH, which this server does not offer.
#[must_use]
pub fn mail_parameters_offered(from: &MailFrom<String>) -> bool {
    from.flags & !(MAIL_BODY_7BIT | MAIL_BODY_8BITMIME | MAIL_SMTPUTF8) == 0
        && from.trans_id.is_none()
        && from.by == 0
        && from.env_id.is_none()
        && from.solicit.is_none()
        && from.mtrk.is_none()
        && from.auth.is_none()
        && from.hold_for == 0
        && from.hold_until == 0
        && from.mt_priority == 0
}

/// True when `MAIL FROM` has a parameter of an offered extension (`SIZE`, `BODY`, `SMTPUTF8`). After `HELO` these are
/// refused, as `HELO` offers no extension.
#[must_use]
pub fn mail_has_parameters(from: &MailFrom<String>) -> bool {
    from.size > 0 || from.flags != 0
}

/// True when `RCPT TO` has no parameter: the server offers no extension with a parameter of RCPT (no DSN, no RRVS, no
/// CONNEG).
#[must_use]
pub fn rcpt_parameters_offered(to: &RcptTo<String>) -> bool {
    to.flags == 0 && to.orcpt.is_none() && to.rrvs == 0
}

/// The path of a `RCPT TO:<path>` line whose path is a bare local part: no `@`, only the characters of a dot-atom (RFC
/// 5321 4.1.2) or UTF-8 letters (RFC 6531), and nothing after the `>` but spaces. A quoted local part of the same
/// characters is the same name (`<"Postmaster">` is `Postmaster`); the quotes are removed. `None` for each other line.
///
/// `smtp-proto` gives the address `""` for both `<Postmaster>` and the null path `<>`, and refuses another bare local
/// part as a bad address (B3). The session reads this form from the line before the parse, so that `<Postmaster>`
/// (RFC 5321 4.5.1) reaches the admins, and another bare local part is relay, not a syntax error (ruling 10). A line
/// with a parameter after the path goes to the parse, which checks the parameter.
#[must_use]
pub fn bare_recipient(line: &[u8]) -> Option<String> {
    let line = std::str::from_utf8(line).ok()?.trim_end_matches(['\r', '\n']);
    let (verb, rest) = line.split_at_checked(4)?;
    if !verb.eq_ignore_ascii_case("RCPT") || !rest.starts_with(' ') {
        return None;
    }
    let (to, rest) = rest.trim_start_matches(' ').split_at_checked(2)?;
    if !to.eq_ignore_ascii_case("TO") {
        return None;
    }
    let rest = rest.trim_start_matches(' ').strip_prefix(':')?.trim_start_matches(' ');
    let path = rest.strip_prefix('<')?.trim_end_matches(' ').strip_suffix('>')?;
    let path = path.strip_prefix('"').and_then(|quoted| quoted.strip_suffix('"')).unwrap_or(path);
    let atom = |byte: u8| byte.is_ascii_alphanumeric() || byte >= 0x80 || b"!#$%&'*+-/=?^_`{|}~.".contains(&byte);
    (!path.is_empty() && path.bytes().all(atom)).then(|| path.to_string())
}

/// The most bytes of a HELO or EHLO name (ruling 9).
const MAX_NAME: usize = 255;

/// True when `name` is a HELO or EHLO name of ruling 9: 1 to 255 bytes of a domain name (labels of letters, digits and
/// `-`, with a `.` between, and one `.` at the end at most), or an address literal `[a.b.c.d]` or `[IPv6:…]`.
#[must_use]
pub fn helo_name_ok(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NAME {
        return false;
    }
    if let Some(literal) = name.strip_prefix('[') {
        let Some(literal) = literal.strip_suffix(']') else { return false };
        return match literal.get(..5) {
            Some(tag) if tag.eq_ignore_ascii_case("IPv6:") => literal[5..].parse::<Ipv6Addr>().is_ok(),
            _ => literal.parse::<Ipv4Addr>().is_ok(),
        };
    }
    let name = name.strip_suffix('.').unwrap_or(name);
    !name.is_empty()
        && name.split('.').all(|label| !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(out: &[u8]) -> &str {
        std::str::from_utf8(out).unwrap()
    }

    #[test]
    fn smtp_a_name_is_checked() {
        for good in ["c.test", "C-1.Test.", "localhost", "[192.0.2.1]", "[IPv6:2001:db8::1]", "[ipv6:::1]"] {
            assert!(helo_name_ok(good), "{good}");
        }
        let long = "a".repeat(256);
        for bad in ["", "a_b.test", "a..test", ".a.test", "a.test..", "[192.0.2.1", "[300.0.0.1]", "[IPv6:192.0.2.1]", "a b", long.as_str()]
        {
            assert!(!helo_name_ok(bad), "{bad}");
        }
        assert!(helo_name_ok(&"a".repeat(255)), "255 bytes pass");
    }

    #[test]
    fn smtp_each_parse_error_has_its_reply() {
        assert_eq!(parse(b"FOO bar\r\n"), Err(UNKNOWN));
        assert_eq!(parse(b"EHLO\r\n"), Err(BAD_ARGUMENT));
        assert_eq!(parse(b"MAIL FROM:x@b.test\r\n"), Err(BAD_ARGUMENT));
        assert_eq!(parse(b"MAIL FROM:<x@b.test> SIZE=abc\r\n"), Err(BAD_ARGUMENT));
        assert_eq!(parse(b"MAIL FROM:<x@b.test> FOO=1\r\n"), Err(UNKNOWN_PARAMETER));
        assert_eq!(parse(b"NOOP\r\n"), Ok(Request::Noop { value: String::new() }));
        assert_eq!(parse(b"STARTTLS now\r\n"), Err(BAD_ARGUMENT));
        assert_eq!(parse(b"starttls \r\n"), Ok(Request::StartTls), "white space is not an argument");
    }

    #[test]
    fn smtp_only_offered_parameters_pass() {
        let from = |line: &[u8]| match parse(line) {
            Ok(Request::Mail { from }) => from,
            other => panic!("{other:?}"),
        };
        assert!(mail_parameters_offered(&from(b"MAIL FROM:<x@b.test> SIZE=10 BODY=8BITMIME SMTPUTF8\r\n")));
        assert!(mail_parameters_offered(&from(b"MAIL FROM:<>\r\n")));
        for refused in
            [&b"MAIL FROM:<x@b.test> BODY=BINARYMIME\r\n"[..], b"MAIL FROM:<x@b.test> REQUIRETLS\r\n", b"MAIL FROM:<x@b.test> RET=FULL\r\n"]
        {
            assert!(!mail_parameters_offered(&from(refused)), "{}", text(refused));
        }
        let to = |line: &[u8]| match parse(line) {
            Ok(Request::Rcpt { to }) => to,
            other => panic!("{other:?}"),
        };
        assert!(rcpt_parameters_offered(&to(b"RCPT TO:<u@a.test>\r\n")));
        assert!(!rcpt_parameters_offered(&to(b"RCPT TO:<u@a.test> NOTIFY=NEVER\r\n")));
    }

    #[test]
    fn smtp_a_bare_recipient_is_read_from_the_line() {
        let bare = |line: &str| bare_recipient(line.as_bytes());
        assert_eq!(bare("RCPT TO:<Postmaster>\r\n").as_deref(), Some("Postmaster"));
        assert_eq!(bare("rcpt to : <ann.b> \n").as_deref(), Some("ann.b"), "the spaces that smtp-proto accepts");
        assert_eq!(bare("RCPT TO:<\"Postmaster\">\r\n").as_deref(), Some("Postmaster"), "the quotes are removed");
        assert_eq!(bare("RCPT TO:<jöe>\r\n").as_deref(), Some("jöe"), "UTF-8 letters");
        for other in [
            "RCPT TO:<>\r\n",
            "RCPT TO:<ann@a.test>\r\n",
            "RCPT TO:<Postmaster> NOTIFY=NEVER\r\n",
            "RCPT TO:Postmaster\r\n",
            "RCPTTO:<Postmaster>\r\n",
            "MAIL FROM:<Postmaster>\r\n",
            "RCPT TO:<a b>\r\n",
            "RCPT TO:<\"a b\">\r\n",
            "RCPT TO:<\"\">\r\n",
            "RCPT TO:<\"x@y.test\">\r\n",
        ] {
            assert_eq!(bare(other), None, "{other:?}");
        }
    }

    #[test]
    fn smtp_the_ehlo_list_is_in_order() {
        let mut out = Vec::new();
        write_ehlo(&mut out, "mx.example.test", 100, true);
        assert_eq!(
            text(&out),
            "250-mx.example.test\r\n250-PIPELINING\r\n250-SIZE 100\r\n250-8BITMIME\r\n250-SMTPUTF8\r\n250-ENHANCEDSTATUSCODES\r\n250-CHUNKING\r\n250 STARTTLS\r\n"
        );
        let mut out = Vec::new();
        BAD_SEQUENCE.write_to(&mut out);
        assert_eq!(text(&out), "503 5.5.1 Bad sequence of commands\r\n");
    }
}
