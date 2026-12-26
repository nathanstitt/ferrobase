//! The trace headers of a raw blob (spec 10.1), the loop count and the preparation of a received message (plan mail-3
//! rulings 12, 13 and 28).
//!
//! An `Authentication-Results` header that a sender wrote with our `authserv-id` would look like a result of this
//! server, so it is removed before the store (RFC 8601, section 5). It is the only change of the received bytes (spec
//! ruling 4). The scan reads the top header block once, with `get` for each byte; it does not panic on any input.
//!
//! The scan finds the fields as mail-parser 1.0.6 finds them (`parser/header_block.rs`), so that the store, the index
//! and the parse agree on which headers there are:
//! - A line ends at LF only. A CR is white space inside a line.
//! - At the start of a field, SP, HT, CR and FF are skipped. When an LF comes next, the header block ends there.
//! - A field ends at an LF that is not followed by SP or HT.
//! - When the first line of a field has no colon, the name is looked for again at the start of each next line of the
//!   field (after its white space). A line of only white space there ends the header block.
//!
//! The same scan, with no size limit, counts the `Received` fields for the loop check ([`count_received`]) and measures
//! the header block ([`header_block_len`]). mail-parser reads the fields of a header block only up to
//! `MAX_HEADER_BLOCK_BYTES` and skips the fields after it with no error, so its `received_count` does not see a
//! `Received` field after 256 KiB of other fields (ruling 13, pre-flight F4).

use std::borrow::Cow;
use std::fmt::Write as _;
use std::net::IpAddr;
use std::sync::Arc;

use bytes::Bytes;
use ferrobase_listen::TlsInfo;

use crate::instance::MailInstance;
use crate::store::blob::RawError;
use crate::store::parse::{ParseLimits, ParsedMessage, parse_message};

/// The field name of the results header.
const AUTHENTICATION_RESULTS: &[u8] = b"Authentication-Results";

/// The field name of a trace field of a server.
const RECEIVED: &[u8] = b"Received";

/// The facts of the trace block of one transaction (ruling 12).
#[derive(Debug, Clone, Copy)]
pub struct TraceInput<'a> {
    /// The reverse path of `MAIL FROM` (empty for the null sender).
    pub mail_from: &'a str,
    /// The name of `HELO` or `EHLO`.
    pub helo: &'a str,
    /// The PTR name of the client; `None` (or a text that is not a DNS name) is written `unknown`.
    pub ptr: Option<&'a str>,
    /// The address of the client.
    pub client: IpAddr,
    /// The host name of this server (`pkg.mailproto.hostname`).
    pub hostname: &'a str,
    /// The protocol word of RFC 3848: `ESMTP`, `ESMTPS`, `ESMTPA` or `ESMTPSA`.
    pub protocol: &'static str,
    /// The TLS of the connection; `None` for a plain connection.
    pub tls: Option<&'a TlsInfo>,
    /// The transaction id (a ULID; the `250` reply names it).
    pub id: &'a str,
    /// The time of the commit, in milliseconds.
    pub date_ms: i64,
    /// The value of the `Authentication-Results` field, our `authserv-id` first: `AuthResults::header(hostname)`. It
    /// is written as it is (with no second id); a line break in it is written as a fold. Empty is `<hostname>; none`.
    pub auth_results: &'a str,
}

/// The trace block that goes above the received bytes (ruling 12), in this order: `Return-Path`, `Received`,
/// `Authentication-Results`. Each line ends in CRLF. The `Received` field has no `for` clause, and the block has no
/// `Delivered-To` (spec ruling 3: one blob for each transaction).
///
/// A control character of a value is removed, so a value cannot start a new field (the session checks the HELO name
/// and the path before, ruling 9; this is the last guard).
#[must_use]
pub fn trace_block(input: &TraceInput<'_>) -> Vec<u8> {
    let address = match input.client {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("IPv6:{v6}"),
    };
    let ptr = input.ptr.map(|name| name.strip_suffix('.').unwrap_or(name)).filter(|name| crate::settings::dns_name(name).is_ok());
    let tls = match input.tls {
        None => String::new(),
        Some(info) if info.terminated_in_front => " (TLS terminated in front)".to_string(),
        // RFC 8314 writes the version `TLSv1.3`; rustls names it `TLSv1_3`.
        Some(info) => format!(" ({} {})", clean(&info.version.replace('_', ".")), clean(info.cipher_suite)),
    };
    let date = mail_parser::DateTime::from_timestamp(input.date_ms.div_euclid(1_000)).to_rfc822();
    let results: Vec<String> =
        input.auth_results.split('\n').map(|line| clean(line).trim().to_string()).filter(|line| !line.is_empty()).collect();
    let hostname = clean(input.hostname);
    let results = if results.is_empty() { format!("{hostname}; none") } else { results.join("\r\n\t") };
    let mut out = String::new();
    // A write to a `String` does not fail.
    let _ = write!(out, "Return-Path: <{}>\r\n", clean(input.mail_from));
    let _ = write!(
        out,
        "Received: from {} ({} [{address}])\r\n\tby {hostname} with {}{tls} id {};\r\n\t{date}\r\n",
        clean(input.helo),
        ptr.unwrap_or("unknown"),
        clean(input.protocol),
        clean(input.id),
    );
    let _ = write!(out, "Authentication-Results: {results}\r\n");
    out.into_bytes()
}

/// `text` with no control character.
fn clean(text: &str) -> Cow<'_, str> {
    if text.chars().any(char::is_control) { Cow::Owned(text.chars().filter(|c| !c.is_control()).collect()) } else { Cow::Borrowed(text) }
}

/// The number of `Received` header fields of the top header block of `raw`, with the line model of
/// [`strip_own_auth_results`] and no size limit: the loop count of ruling 13.
#[must_use]
pub fn count_received(raw: &[u8]) -> usize {
    Fields::of(raw).filter(|field| field.is_named(raw, RECEIVED)).count()
}

/// The bytes of the top header block of `raw`, from its start to the end of its last field (with the LF of that field),
/// as mail-parser measures a header block for `max_header_size`: a block of more than `MAX_HEADER_BLOCK_BYTES` loses
/// its last fields in the parse (owner answer Q4).
#[must_use]
pub fn header_block_len(raw: &[u8]) -> usize {
    Fields::of(raw).last().map_or(0, |field| field.end)
}

/// The name and the value of each field of the top header block of `raw`, in order, with the line model of
/// [`strip_own_auth_results`]: the input of a `mailproto.filters` entry (plan mail-3, ruling 20). The name is the bytes
/// before the colon, the value the bytes after it to the end of the field, with its folds and its last line end.
pub(crate) fn header_fields(raw: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    Fields::of(raw).map(move |field| {
        let bytes = raw.get(field.start..field.end).unwrap_or_default();
        let name = bytes.get(..field.colon).unwrap_or_default();
        let value = bytes.get(field.colon.saturating_add(1)..).unwrap_or_default();
        (name, value)
    })
}

/// The received bytes with our own `Authentication-Results` removed, and their one parse (ruling 28).
#[derive(Debug, Clone)]
pub struct Prepared {
    /// The bytes after [`strip_own_auth_results`]: the stored bytes come after the trace block.
    pub stripped: Bytes,
    /// The one parse of [`Prepared::stripped`].
    pub parsed: Arc<ParsedMessage>,
    /// The `Received` fields of the message (ruling 13): the larger of the count of the parse and [`count_received`].
    pub received: usize,
    /// The [`header_block_len`] of [`Prepared::stripped`].
    pub header_bytes: usize,
}

impl Prepared {
    /// True when the header block is too large (owner answer Q4): over `MAX_HEADER_BLOCK_BYTES`, or with a field that
    /// the parse skipped (`ParsedMessage::header_limit`, B-I1 of the final review). Port 25 refuses it with `552 5.3.4`;
    /// the webhook path stores it as `junk` with the reason `header_too_large`.
    #[must_use]
    pub fn header_too_large(&self) -> bool {
        self.header_bytes > crate::store::parse::MAX_HEADER_BLOCK_BYTES || self.parsed.header_limit
    }
}

/// Strips our own `Authentication-Results` (the `authserv-id` is the host name of the instance), refuses an empty
/// result, parses once with the limits of the instance, and counts the `Received` fields (rulings 13, 28). Each scan of
/// the bytes (up to `maxMessageBytes`) runs in one `spawn_blocking` task, never on the async thread; the task owns
/// `raw`, so the bytes go when it ends.
///
/// # Errors
/// `Malformed` when no byte is left after the strip (`554 5.6.0`); `Stopped` when the task did not end.
pub async fn prepare(inst: &MailInstance, raw: Vec<u8>) -> Result<Prepared, RawError> {
    prepare_with(raw, inst.settings.hostname.clone(), crate::extract::job::parse_limits(inst)).await
}

/// [`prepare`] with the `authserv-id` `authserv_id` and the parse limits `limits`.
///
/// # Errors
/// As [`prepare`].
pub async fn prepare_with(raw: Vec<u8>, authserv_id: String, limits: ParseLimits) -> Result<Prepared, RawError> {
    ferrobase_spawn::spawn_blocking(move || prepare_now(&raw, &authserv_id, &limits)).await.map_err(|_| RawError::Stopped)?
}

/// The work of [`prepare_with`], on the blocking thread of the caller.
fn prepare_now(raw: &[u8], authserv_id: &str, limits: &ParseLimits) -> Result<Prepared, RawError> {
    let stripped = Bytes::from(strip_own_auth_results(raw, authserv_id).into_owned());
    if stripped.is_empty() {
        return Err(RawError::Malformed);
    }
    let parsed = parse_message(&stripped, limits);
    let received = parsed.received_count.max(count_received(&stripped));
    let header_bytes = header_block_len(&stripped);
    Ok(Prepared { stripped, parsed: Arc::new(parsed), received, header_bytes })
}

/// One field of the top header block that has a name: from the start of the line of its name to the LF that ends it.
struct Field {
    /// The start of the line of the name.
    start: usize,
    /// The offset of the colon of the name from `start`.
    colon: usize,
    /// The offset after the LF that ends the field (the end of the input when there is none).
    end: usize,
}

impl Field {
    /// Whether the name of the field is `name` (ASCII case is ignored; white space around the name does not count).
    fn is_named(&self, raw: &[u8], name: &[u8]) -> bool {
        has_name(raw.get(self.start..self.end).unwrap_or_default(), self.colon, name)
    }
}

/// The fields with a name of the top header block, in order (the line model of the module text).
struct Fields<'a> {
    raw: &'a [u8],
    line: usize,
    done: bool,
}

impl<'a> Fields<'a> {
    fn of(raw: &'a [u8]) -> Fields<'a> {
        Fields { raw, line: 0, done: false }
    }
}

impl Iterator for Fields<'_> {
    type Item = Field;

    fn next(&mut self) -> Option<Field> {
        while !self.done {
            let Some(start) = field_start(self.raw, self.line) else { break };
            // `field_end` is after `start`, so each turn moves on.
            let end = field_end(self.raw, start);
            let named = named_line(self.raw, self.line, start, end);
            self.line = end;
            match named {
                Named::Field { line_start, colon } => return Some(Field { start: line_start, colon, end }),
                Named::BlockEnd => break,
                Named::None => {}
            }
        }
        self.done = true;
        None
    }
}

/// The raw message without each `Authentication-Results` header of its top header block whose `authserv-id` is
/// `authserv_id` (ASCII case is ignored; a folded header is one header). Each removal is a whole field, from the start
/// of its line to its final LF, so no CR is left next to the bytes after it. The body and every other header stay as
/// they are. Input with no such header is given back borrowed, not copied.
///
/// The caller stores, hashes and parses the output only, never the input: a removal can bring a header that the header
/// limits of the parse hid into view, so a parse of the input would not match the stored blob. The output can be empty
/// (a message of only our header); [`crate::store::parse::parse_message`] gives one empty part for it.
pub fn strip_own_auth_results<'a>(raw: &'a [u8], authserv_id: &str) -> Cow<'a, [u8]> {
    if authserv_id.is_empty() {
        return Cow::Borrowed(raw);
    }
    let removed: Vec<(usize, usize)> = Fields::of(raw)
        .filter(|field| is_ours(raw.get(field.start..field.end).unwrap_or_default(), field.colon, authserv_id.as_bytes()))
        .map(|field| (field.start, field.end))
        .collect();
    if removed.is_empty() {
        return Cow::Borrowed(raw);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut from = 0;
    for (start, end) in removed {
        out.extend_from_slice(raw.get(from..start).unwrap_or_default());
        from = end;
    }
    out.extend_from_slice(raw.get(from..).unwrap_or_default());
    Cow::Owned(out)
}

/// Whether the byte is white space at the start of a field line (mail-parser's `is_line_space`).
fn is_line_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\x0c')
}

/// The offset of the first byte after the white space at `line`; `None` at the end of the input or of the header block
/// (an LF after the white space).
fn field_start(raw: &[u8], line: usize) -> Option<usize> {
    let rest = raw.get(line..)?;
    let skip = rest.iter().take_while(|byte| is_line_space(**byte)).count();
    match rest.get(skip) {
        None | Some(b'\n') => None,
        Some(_) => Some(line.saturating_add(skip)),
    }
}

/// The offset after the LF that ends the field at `from` (an LF not followed by SP or HT); the end of the input when
/// there is none.
fn field_end(raw: &[u8], from: usize) -> usize {
    let mut at = from;
    while let Some(lf) = raw.get(at..).and_then(|rest| rest.iter().position(|byte| *byte == b'\n')) {
        let after = at.saturating_add(lf).saturating_add(1);
        if !matches!(raw.get(after), Some(b' ' | b'\t')) {
            return after;
        }
        at = after;
    }
    raw.len()
}

/// Where the name of a field is.
enum Named {
    /// A name at `colon` bytes after `line_start` (the start of its line).
    Field { line_start: usize, colon: usize },
    /// A line of only white space in a field with no name: the header block ends.
    BlockEnd,
    /// No name in the field: the field is skipped.
    None,
}

/// The name of the field `field_start..field_end`, whose first line starts at `line`.
fn named_line(raw: &[u8], line: usize, field_start: usize, field_end: usize) -> Named {
    let mut next = match colon(raw.get(field_start..field_end).unwrap_or_default()) {
        Ok(colon) => return Named::Field { line_start: line, colon: colon.saturating_add(field_start.saturating_sub(line)) },
        Err(next_line) => field_start.saturating_add(next_line),
    };
    while next < field_end {
        let rest = raw.get(next..field_end).unwrap_or_default();
        let skip = rest.iter().take_while(|byte| is_line_space(**byte)).count();
        match rest.get(skip) {
            None => return Named::None,
            Some(b'\n') => return Named::BlockEnd,
            Some(_) => {}
        }
        let start = next.saturating_add(skip);
        match colon(raw.get(start..field_end).unwrap_or_default()) {
            Ok(colon) => return Named::Field { line_start: next, colon: colon.saturating_add(skip) },
            Err(next_line) => next = start.saturating_add(next_line),
        }
    }
    Named::None
}

/// The offset of the colon after the name at the start of `field` (leading colons belong to the name); else the offset
/// after the first LF (an LF comes before any colon), or the length of `field`.
fn colon(field: &[u8]) -> Result<usize, usize> {
    let lead = field.iter().take_while(|byte| **byte == b':').count();
    let rest = field.get(lead..).unwrap_or_default();
    match rest.iter().position(|byte| matches!(byte, b':' | b'\n')) {
        Some(at) if rest.get(at) == Some(&b':') => Ok(lead.saturating_add(at)),
        Some(at) => Err(lead.saturating_add(at).saturating_add(1)),
        None => Err(field.len()),
    }
}

/// Whether the field (from the start of its line, with the name's colon at `colon`) is `Authentication-Results` with
/// the id `ours`.
fn is_ours(field: &[u8], colon: usize, ours: &[u8]) -> bool {
    has_name(field, colon, AUTHENTICATION_RESULTS)
        && authserv_id(field.get(colon.saturating_add(1)..).unwrap_or_default()).is_some_and(|id| same_id(&id, ours))
}

/// Whether the name of the field (from the start of its line, with the name's colon at `colon`) is `name`: ASCII case is
/// ignored, and white space before and after the name does not count.
fn has_name(field: &[u8], colon: usize, name: &[u8]) -> bool {
    let found = field.get(..colon).unwrap_or_default().trim_ascii_start();
    let end = found.iter().rposition(|byte| !matches!(byte, b' ' | b'\t')).map_or(0, |last| last.saturating_add(1));
    found.get(..end).unwrap_or_default().eq_ignore_ascii_case(name)
}

/// Whether two ids are the same host: ASCII case is folded, and one trailing dot does not count.
fn same_id(id: &[u8], ours: &[u8]) -> bool {
    let trim = |id: &[u8]| id.strip_suffix(b".").map_or(id.to_vec(), <[u8]>::to_vec);
    trim(id).eq_ignore_ascii_case(&trim(ours))
}

/// The `authserv-id` at the start of a results value (RFC 8601, section 2.2): after white space, line ends and comments,
/// a quoted string without its quoted pairs, or a token (RFC 2045). A token ends at a tspecial, a control, a space or a
/// byte that is not ASCII: an id read too short can only remove more forged headers, never fewer.
fn authserv_id(value: &[u8]) -> Option<Cow<'_, [u8]>> {
    let mut at = 0;
    let mut depth = 0usize;
    // Skip white space and comments; a comment can hold another, and `\` quotes the next byte.
    while let Some(byte) = value.get(at) {
        match (depth, byte) {
            (_, b'(') => depth = depth.saturating_add(1),
            (1.., b')') => depth -= 1,
            (1.., b'\\') => at = at.saturating_add(1),
            (1.., _) | (0, b' ' | b'\t' | b'\r' | b'\n') => {}
            (0, _) => break,
        }
        at = at.saturating_add(1);
    }
    let rest = value.get(at..)?;
    if let Some(quoted) = rest.strip_prefix(b"\"") {
        // A quoted string with no end is read to the end of the value.
        let mut id = Vec::new();
        let mut bytes = quoted.iter();
        while let Some(byte) = bytes.next() {
            match byte {
                b'"' => break,
                b'\\' => id.extend(bytes.next()),
                _ => id.push(*byte),
            }
        }
        return Some(Cow::Owned(id));
    }
    let end = rest.iter().position(|byte| !is_token_byte(*byte)).unwrap_or(rest.len());
    rest.get(..end).filter(|id| !id.is_empty()).map(Cow::Borrowed)
}

/// Whether the byte can be in a token (RFC 2045, section 5.1): ASCII, not a space, a control or a tspecial.
fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(&byte)
}

#[cfg(test)]
mod tests {
    //! The trace block, the loop count and the preparation (plan mail-3, Task 6: T3, T8; rulings 12, 13, 28; Q4).
    use super::*;
    use crate::store::parse::MAX_HEADER_BLOCK_BYTES;

    const HOST: &str = "mx.example.test";
    const ID: &str = "01JFZ8M9T6Q4W2X3Y5Z7A8B9C0";
    const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

    fn input<'a>(tls: Option<&'a TlsInfo>) -> TraceInput<'a> {
        TraceInput {
            mail_from: "x@b.test",
            helo: "c.test",
            ptr: Some("mx.c.test"),
            client: "192.0.2.9".parse().expect("an address"),
            hostname: HOST,
            protocol: if tls.is_some() { "ESMTPS" } else { "ESMTP" },
            tls,
            id: ID,
            date_ms: 1_766_400_000_000,
            auth_results: "mx.example.test; spf=pass smtp.mailfrom=b.test",
        }
    }

    /// The names of the fields of the top header block of `raw`, in order.
    fn names(raw: &[u8]) -> Vec<String> {
        Fields::of(raw).map(|field| String::from_utf8_lossy(&raw[field.start..field.start + field.colon]).trim().to_string()).collect()
    }

    /// Header fields of `X-F` that fill exactly `bytes` bytes.
    fn filler(bytes: usize) -> String {
        let mut out = String::new();
        let mut left = bytes;
        while left > 0 {
            let mut line = left.min(1000);
            if (1..8).contains(&(left - line)) {
                line = left - 8;
            }
            out.push_str(&format!("X-F: {}\r\n", "f".repeat(line - 7)));
            left -= line;
        }
        assert_eq!(out.len(), bytes);
        out
    }

    /// T3 (Review Focus 2, C16): our own `Authentication-Results` with `dmarc=pass` is removed and another host's stays;
    /// the stored form is the trace block (three fields in the order of ruling 12, `with ESMTP`, no `for`, no
    /// `Delivered-To`), then the received bytes with ours removed.
    #[tokio::test]
    async fn the_trace_block_is_on_top_and_ours_is_stripped() {
        let raw = b"Authentication-Results: mx.example.test; dmarc=pass\r\nAuthentication-Results: other.test; spf=pass\r\nSubject: x\r\n\r\nbody\r\n";
        let prepared = prepare_with(raw.to_vec(), HOST.to_string(), LIMITS).await.expect("prepared");
        let trace = trace_block(&input(None));
        let stored = [trace.clone(), prepared.stripped.to_vec()].concat();
        assert_eq!(names(&stored), ["Return-Path", "Received", "Authentication-Results", "Authentication-Results", "Subject"]);
        assert_eq!(names(&trace), ["Return-Path", "Received", "Authentication-Results"], "three fields in the trace block");
        let date = mail_parser::DateTime::from_timestamp(1_766_400_000).to_rfc822();
        let expected = format!(
            "Return-Path: <x@b.test>\r\nReceived: from c.test (mx.c.test [192.0.2.9])\r\n\tby mx.example.test with ESMTP id {ID};\r\n\t{date}\r\nAuthentication-Results: mx.example.test; spf=pass smtp.mailfrom=b.test\r\n"
        );
        assert_eq!(String::from_utf8_lossy(&trace), expected);
        let text = String::from_utf8_lossy(&stored);
        assert!(!text.contains(" for ") && !text.contains("Delivered-To"), "no for clause and no Delivered-To: {text}");
        assert!(!text.contains("dmarc=pass"), "our own forged result is gone: {text}");
        assert_eq!(&stored[trace.len()..], b"Authentication-Results: other.test; spf=pass\r\nSubject: x\r\n\r\nbody\r\n");
        assert_eq!(prepared.parsed.subject, "x", "the one parse is of the stripped bytes");
    }

    /// T8 (pre-flight F3): the TLS clause of the `Received` line.
    #[test]
    fn the_trace_names_tls() {
        let received = |tls: Option<&TlsInfo>| {
            let trace = String::from_utf8(trace_block(&input(tls))).expect("UTF-8");
            trace.lines().find(|line| line.starts_with("\tby ")).expect("the by line").to_string()
        };
        let tls = TlsInfo {
            server_name: Some("mx.a.test".into()),
            version: "TLSv1_3",
            cipher_suite: "TLS13_AES_128_GCM_SHA256",
            terminated_in_front: false,
            started_in_front: false,
        };
        assert_eq!(received(Some(&tls)), format!("\tby {HOST} with ESMTPS (TLSv1.3 TLS13_AES_128_GCM_SHA256) id {ID};"));
        let front =
            TlsInfo { server_name: None, version: "unknown", cipher_suite: "unknown", terminated_in_front: true, started_in_front: false };
        assert_eq!(received(Some(&front)), format!("\tby {HOST} with ESMTPS (TLS terminated in front) id {ID};"));
        assert_eq!(received(None), format!("\tby {HOST} with ESMTP id {ID};"), "no TLS: no clause");
    }

    /// A value cannot start a field: control characters are removed, a bad PTR name is `unknown`, an IPv6 client is an
    /// `IPv6:` literal, and a line break of the results is a fold. Twin: the clean input of T3 is written as it is.
    #[test]
    fn a_value_cannot_start_a_field() {
        let mut bad = input(None);
        bad.mail_from = "x@b.test>\r\nX-Evil: 1";
        bad.ptr = Some("bad name\r\nX-Evil: 2");
        bad.client = "2001:db8::1".parse().expect("an address");
        bad.auth_results = "mx.example.test; spf=pass\r\ndkim=none\nX";
        let trace = String::from_utf8(trace_block(&bad)).expect("UTF-8");
        assert_eq!(names(trace.as_bytes()), ["Return-Path", "Received", "Authentication-Results"], "{trace}");
        assert!(trace.contains("(unknown [IPv6:2001:db8::1])"), "{trace}");
        assert!(trace.contains("Authentication-Results: mx.example.test; spf=pass\r\n\tdkim=none\r\n\tX\r\n"), "{trace}");
        let mut none = input(None);
        none.ptr = None;
        none.auth_results = "";
        let trace = String::from_utf8(trace_block(&none)).expect("UTF-8");
        assert!(trace.contains("(unknown [192.0.2.9])") && trace.ends_with("; none\r\n"), "{trace}");
    }

    /// The value of `AuthResults::header` is the field value as it is: our `authserv-id` once, first, then each result
    /// on its own folded line.
    #[test]
    fn the_auth_results_value_is_written_as_it_is() {
        let results: crate::auth_results::AuthResults = serde_json::from_value(serde_json::json!({
            "spf": { "result": "pass", "domain": "b.test" },
            "dkim": [],
            "dmarc": { "result": "none", "policy": "none", "domain": "b.test", "aligned": "spf" },
            "arc": { "result": "none", "sealers": [] },
            "iprev": { "result": "pass", "name": "mx.c.test" },
        }))
        .expect("the results");
        let value = results.header(HOST);
        let mut with = input(None);
        with.auth_results = &value;
        let trace = String::from_utf8(trace_block(&with)).expect("UTF-8");
        assert!(trace.ends_with(&format!("Authentication-Results: {value}\r\n")), "{trace}");
        assert_eq!(trace.matches(HOST).count(), 2, "the id once, and the by clause: {trace}");
    }

    /// Ruling 13: the count reads the top header block only (a folded field is one field, case is ignored, a `Received`
    /// line of the body does not count) and has no size limit.
    #[test]
    fn received_fields_are_counted_with_no_limit() {
        let raw = b"Received: a\r\n\tfolded\r\nreceived : b\r\nX-Received: c\r\nSubject: s\r\n\r\nReceived: body\r\n";
        assert_eq!(count_received(raw), 2);
        let late = format!("{}Received: a\r\nReceived: b\r\n\r\nbody\r\n", filler(MAX_HEADER_BLOCK_BYTES + 10_000));
        assert_eq!(count_received(late.as_bytes()), 2, "no size limit");
        assert_eq!(parse_message(late.as_bytes(), &LIMITS).received_count, 0, "the parse does not see them");
    }

    /// Q4: `header_block_len` measures the block as mail-parser does for `max_header_size`: a last field that ends at
    /// exactly the limit is read, one byte more is not.
    #[test]
    fn the_header_block_is_measured_as_the_parse_does() {
        let last = "Subject: late\r\n";
        let at = |len: usize| format!("{}{last}\r\nbody\r\n", filler(len - last.len()));
        let exact = at(MAX_HEADER_BLOCK_BYTES);
        assert_eq!(header_block_len(exact.as_bytes()), MAX_HEADER_BLOCK_BYTES);
        assert_eq!(parse_message(exact.as_bytes(), &LIMITS).subject, "late", "the limit itself is read");
        let over = at(MAX_HEADER_BLOCK_BYTES + 1);
        assert_eq!(header_block_len(over.as_bytes()), MAX_HEADER_BLOCK_BYTES + 1);
        assert_eq!(parse_message(over.as_bytes(), &LIMITS).subject, "", "one byte more is not read");
    }

    /// T5c (ruling 28, pre-flight F10): a message of only our own field is empty after the strip. Twin: one more field.
    #[tokio::test]
    async fn an_empty_message_after_the_strip_is_malformed() {
        let ours = b"Authentication-Results: mx.example.test; dmarc=pass\r\n";
        assert_eq!(prepare_with(ours.to_vec(), HOST.to_string(), LIMITS).await.map(|_| ()), Err(RawError::Malformed));
        let twin = [&ours[..], b"X: 1\r\n"].concat();
        let prepared = prepare_with(twin, HOST.to_string(), LIMITS).await.expect("the twin is prepared");
        assert_eq!(&prepared.stripped[..], b"X: 1\r\n");
    }
}
