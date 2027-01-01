//! The parse of a message into its index fields and its part list (spec 9.4, 10.2, 10.4).
//!
//! Every input is hostile mail. [`parse_message`] never fails and never panics: the size of the input is checked before
//! the parse, the parser has a limit on parts, on depth and on the size of a header block, each text field has its cap
//! of spec 9.4, and each byte range of the part list is made with checked arithmetic and read back with `get(range)`.
//!
//! `mail-parser` 1.0.6 opens a transfer-encoded `message/rfc822` part by default, and the offsets of the parts inside
//! it are then in the decoded bytes, not in the raw input (plan B6). The parser here does not open such a part
//! (`max_encoded_nesting(0)`): it is one leaf entry whose range is its encoded body in the raw input.

use mail_parser::{AddressList, Encoding, HeaderName, MessageParser, MessagePart, MessageRef, PartFlags, PartId, Source};

use crate::http::html::html_text;

/// The most nested containers (multiparts and messages) that the parser opens, the root message included. A deeper
/// container is one leaf entry that covers its bytes. It is lower than the parser's default (64), so that a test can see
/// that the package sets it.
pub const MAX_DEPTH: usize = 60;

/// The most bytes of one header block (256 KiB; the parser's default is 1 MiB). The fields after it are not read (the
/// bytes stay in the blob).
pub const MAX_HEADER_BLOCK_BYTES: usize = 256 * 1024;

/// The most characters of `subject` (spec 9.4).
pub const MAX_SUBJECT_CHARS: usize = 1_000;

/// The most bytes of an id: `message_id`, `in_reply_to`, each reference, a `Content-ID` (spec 9.4; the line limit of
/// RFC 5322). The same cap holds for an address and for each text value of a part entry.
pub const MAX_ID_BYTES: usize = 998;

/// The most characters of `to_text` and of `cc_text` (spec 9.4).
pub const MAX_ADDRESS_TEXT_CHARS: usize = 4_000;

/// The most ids of `references`: the last ones are kept (spec 9.4).
pub const MAX_REFERENCES: usize = 20;

/// The most characters of the snippet (spec 9.4).
pub const SNIPPET_CHARS: usize = 200;

/// The most addresses of `to_addresses` and of `cc_addresses`.
pub const MAX_LIST_ADDRESSES: usize = 1_000;

/// The most domains of [`ParsedMessage::from_domains`]: two show a From of two domains, and the auth checks look up
/// the DMARC policy of each one (ruling 28), so a sender cannot add lookups with more.
pub const MAX_FROM_DOMAINS: usize = 4;

/// The type of a part that the parser could not read: the whole input, or the bytes after the part limit.
const OCTET_STREAM: &str = "application/octet-stream";

/// The limits of one parse.
#[derive(Debug, Clone, Copy)]
pub struct ParseLimits {
    /// The most entries of the part list (`maxIndexedParts`, spec 10.2). A value of 0 counts as 1.
    pub max_parts: usize,
    /// The most bytes of `body_text`; a calendar part above it is not read.
    pub max_text_bytes: usize,
    /// A larger input is not parsed: it is one part (spec 10.4).
    pub max_message_bytes: u64,
}

/// One entry of the part list (spec 10.2).
///
/// A `message/rfc822` part with a transfer encoding (base64 or quoted-printable) is one leaf entry with no inner
/// entries (no `X.1`): its range is the encoded body in the raw blob. IMAP (mail-6) serves it as one body.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PartEntry {
    /// The IMAP part number (RFC 3501, section 6.4.5).
    pub id: String,
    /// The media type, lower case. `application/octet-stream` for bytes that the parser could not read.
    #[serde(rename = "type")]
    pub part_type: String,
    /// The `charset` parameter, lower case.
    pub charset: Option<String>,
    /// The transfer encoding, lower case.
    pub encoding: Option<String>,
    /// The disposition (`attachment`, `inline`), lower case.
    pub disposition: Option<String>,
    /// The file name.
    pub name: Option<String>,
    /// The `Content-ID`, without angle brackets.
    pub cid: Option<String>,
    /// The decoded size: for base64 three quarters of the encoded length less the line ends, else the encoded length
    /// (ruling 17).
    pub size: u64,
    /// The offset and the length of the header block in the raw blob.
    pub header: [u64; 2],
    /// The offset and the length of the encoded body in the raw blob (`BODY[<id>]` of IMAP).
    pub body: [u64; 2],
}

/// The calendar part of an invitation (`text/calendar`).
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarPart {
    /// The iTIP method, upper case (`REQUEST`, `REPLY`, `CANCEL`, ...).
    pub method: String,
    /// The iCalendar text.
    pub ical: String,
}

/// The index fields of a message (spec 9.4).
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedMessage {
    /// The `Message-ID`, without angle brackets, at most [`MAX_ID_BYTES`].
    pub message_id: Option<String>,
    /// The first id of `In-Reply-To`, at most [`MAX_ID_BYTES`].
    pub in_reply_to: Option<String>,
    /// The last [`MAX_REFERENCES`] ids of `References` (the row field `reference_ids`, ruling 43).
    pub references: Vec<String>,
    /// The decoded subject, at most [`MAX_SUBJECT_CHARS`].
    pub subject: String,
    /// The thread key of the subject ([`thread_key`]).
    pub thread_key: String,
    /// The name of the first `From` mailbox.
    pub from_name: String,
    /// The address of the first `From` mailbox, lower case.
    pub from_address: String,
    /// The different domains of the mailboxes of all `From` fields, in order, in A-label form (lower case, punycode for
    /// an IDN) with no last dot, at most
    /// [`MAX_FROM_DOMAINS`]. More than one is the DMARC cause `two_domains` (ruling 28).
    pub from_domains: Vec<String>,
    /// The first `Reply-To` address, lower case.
    pub reply_to: String,
    /// The display form of `To`, at most [`MAX_ADDRESS_TEXT_CHARS`].
    pub to_text: String,
    /// The display form of `Cc`, at most [`MAX_ADDRESS_TEXT_CHARS`].
    pub cc_text: String,
    /// The addresses of `To`, lower case, at most [`MAX_LIST_ADDRESSES`].
    pub to_addresses: Vec<String>,
    /// The addresses of `Cc`, lower case, at most [`MAX_LIST_ADDRESSES`].
    pub cc_addresses: Vec<String>,
    /// The `Date` in milliseconds; `None` when it is missing or bad (the caller then uses the receipt time).
    pub date: Option<i64>,
    /// The part list (spec 10.2): never empty.
    pub parts: Vec<PartEntry>,
    /// The text of the main body (ruling 19, 20), at most `max_text_bytes`.
    pub body_text: String,
    /// The part id of the HTML of the main body.
    pub html_part: Option<String>,
    /// The ids of the other parts: each part of the message that is not the main body (the parts inside a
    /// `message/rfc822` part are in that part).
    pub other_parts: Vec<String>,
    /// The first [`SNIPPET_CHARS`] characters of the body text, white space folded.
    pub snippet: String,
    /// A part with disposition `attachment`, or a named part that is not `text/*` (ruling 16).
    pub has_attachments: bool,
    /// Each file name of each entry of the part list: the `filename` and the `name` of Content-Disposition and of
    /// Content-Type (each one that is given, one time), decoded (RFC 2231, RFC 2047). A name above [`MAX_ID_BYTES`] keeps its
    /// last bytes, so its extension stays. The built-in filter reads them (ruling 14, `executable_attachment`); a client
    /// can show and save either name.
    pub file_names: Vec<String>,
    /// The number of `Received` headers of the message.
    pub received_count: usize,
    /// The first `text/calendar` part of the message, with its method.
    pub calendar: Option<CalendarPart>,
    /// Whether the parser read the message. When false, one part covers the input and the header fields are empty.
    pub parse_ok: bool,
    /// True when the parser skipped a field of the top header block (`PartFlags::HEADER_LIMIT` of the root part: more
    /// than the 65,536 fields of `mail-parser`, or a block over [`MAX_HEADER_BLOCK_BYTES`]). A skipped field can be a
    /// `From` that `mail-auth` still reads, so such a block counts as too large (B-I1 of the final review).
    pub header_limit: bool,
}

/// Never fails. Input above `max_message_bytes` is indexed as one part (no parse). `MessageParser::max_parts` is set from
/// the limits.
pub fn parse_message(raw: &[u8], limits: &ParseLimits) -> ParsedMessage {
    let max_parts = limits.max_parts.max(1);
    if u64::try_from(raw.len()).map_or(true, |len| len > limits.max_message_bytes) {
        return unparsed(raw);
    }
    // One part more than the entries: the root container of a multipart message has no entry. The parser stops in the
    // part after the limit, which then holds the bytes that it did not read.
    let parser = MessageParser::new()
        .max_parts(max_parts.saturating_add(1))
        .max_depth(MAX_DEPTH)
        .max_encoded_nesting(0)
        .max_header_size(MAX_HEADER_BLOCK_BYTES);
    let Some(message) = parser.parse(raw) else {
        return unparsed(raw);
    };
    let root = message.root();
    let headers = root.headers();

    let walked = walk(raw, root.root_part(), max_parts);
    let (plain, html) = main_body(root.root_part());
    let entry_id = |part: Option<PartId>| part.and_then(|id| walked.iter().find(|item| item.part == id)).map(|item| item.entry.id.clone());
    let body_text = body_text(plain.and_then(|id| message.part(id)), html.and_then(|id| message.part(id)), limits.max_text_bytes);
    let other_parts = walked
        .iter()
        .filter(|item| !item.in_message && Some(item.part) != plain && Some(item.part) != html)
        .map(|item| item.entry.id.clone())
        .collect();
    let calendar = walked.iter().filter(|item| !item.in_message && item.entry.part_type == "text/calendar").find_map(|item| {
        let part = message.part(item.part)?;
        calendar_part(part, limits.max_text_bytes)
    });
    let has_attachments = walked.iter().any(|item| is_attachment(&item.entry));
    let file_names = walked.iter().flat_map(|item| item.names.iter().cloned()).collect();
    let html_part = entry_id(html);
    let mut parts: Vec<PartEntry> = walked.into_iter().map(|item| item.entry).collect();
    if parts.is_empty() {
        parts.push(cover(raw, root.root_part()));
    }

    let subject = cut_chars(root.subject().unwrap_or_default(), MAX_SUBJECT_CHARS);
    let from = root.from().and_then(|from| from.first());
    let references = root.references().map_or_default(|list| {
        let ids: Vec<&str> = list.iter().filter(|id| !id.is_empty()).collect();
        let skip = ids.len().saturating_sub(MAX_REFERENCES);
        ids.into_iter().skip(skip).map(|id| cut_bytes(id, MAX_ID_BYTES)).collect()
    });
    ParsedMessage {
        message_id: root.message_id().filter(|id| !id.is_empty()).map(|id| cut_bytes(id, MAX_ID_BYTES)),
        in_reply_to: root.in_reply_to().and_then(|list| list.first()).filter(|id| !id.is_empty()).map(|id| cut_bytes(id, MAX_ID_BYTES)),
        references,
        thread_key: thread_key(&subject),
        subject,
        from_name: from.and_then(|mailbox| mailbox.name()).map_or_default(|name| cut_chars(name, MAX_SUBJECT_CHARS)),
        from_address: from.and_then(|mailbox| mailbox.address()).map_or_default(address_key),
        from_domains: from_domains(root),
        reply_to: root.reply_to().and_then(|list| list.first()).and_then(|mailbox| mailbox.address()).map_or_default(address_key),
        to_text: root.to().map_or_default(display_text),
        cc_text: root.cc().map_or_default(display_text),
        to_addresses: root.to().map_or_default(addresses),
        cc_addresses: root.cc().map_or_default(addresses),
        date: root.date().filter(mail_parser::DateTime::is_valid).and_then(|date| date.to_timestamp().checked_mul(1_000)),
        parts,
        snippet: snippet_of(&body_text),
        body_text,
        html_part,
        other_parts,
        has_attachments,
        file_names,
        received_count: headers.all(HeaderName::Received).count(),
        calendar,
        parse_ok: true,
        header_limit: root.root_part().flags().contains(PartFlags::HEADER_LIMIT),
    }
}

impl ParsedMessage {
    /// The parse of the same bytes after a prefix of `len` bytes (plan mail-3, ruling 28: the trace block above the
    /// received bytes). Each part range moves by `len`; the top-level header block (a range that starts at 0) stays at 0
    /// and grows by `len`, so it holds the prefix.
    #[must_use]
    pub fn with_prefix(mut self, len: u64) -> ParsedMessage {
        for part in &mut self.parts {
            if part.header[0] == 0 {
                part.header[1] = part.header[1].saturating_add(len);
            } else {
                part.header[0] = part.header[0].saturating_add(len);
            }
            part.body[0] = part.body[0].saturating_add(len);
        }
        self
    }
}

/// The thread key of a subject (ruling 15): each reply or forward prefix (`Re:`, `Re[2]:`, `Fwd:`, `Fw:`, `AW:`, `WG:`,
/// `SV:`, `Antw:`) and each `[list]` tag is removed from the front again and again, white space is folded, and the text
/// is lower case. A subject that is only prefixes gives an empty key.
pub fn thread_key(subject: &str) -> String {
    let mut rest = subject.trim_start();
    while let Some(next) = strip_prefix(rest) {
        rest = next.trim_start();
    }
    fold_white_space(rest).to_lowercase()
}

/// The words of a reply or forward prefix, lower case (spec 15.2).
const PREFIXES: [&str; 7] = ["re", "fwd", "fw", "aw", "wg", "sv", "antw"];

/// `text` without one prefix or one `[list]` tag at its front; `None` when it has neither.
fn strip_prefix(text: &str) -> Option<&str> {
    if let Some(tag) = text.strip_prefix('[') {
        let (_, after) = tag.split_once(']')?;
        return Some(after);
    }
    let word_end = text.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(text.len());
    let (word, mut after) = text.split_at(word_end);
    if !PREFIXES.iter().any(|prefix| word.eq_ignore_ascii_case(prefix)) {
        return None;
    }
    // A count: `Re[2]:` or `Re(2):`.
    for (open, close) in [('[', ']'), ('(', ')')] {
        if let Some(count) = after.strip_prefix(open)
            && let Some((digits, tail)) = count.split_once(close)
            && !digits.is_empty()
            && digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            after = tail;
        }
    }
    after.trim_start().strip_prefix(':')
}

/// Each run of white space as one space, with no space at the ends.
fn fold_white_space(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first [`SNIPPET_CHARS`] characters of the text, white space folded.
fn snippet_of(text: &str) -> String {
    let mut out = String::new();
    let mut chars = 0usize;
    for word in text.split_whitespace() {
        if chars > 0 {
            out.push(' ');
        }
        out.push_str(word);
        chars = chars.saturating_add(word.chars().count()).saturating_add(1);
        if chars > SNIPPET_CHARS {
            break;
        }
    }
    cut_chars(&out, SNIPPET_CHARS)
}

/// The text cut to at most `max` characters.
pub(crate) fn cut_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => text.get(..end).unwrap_or_default().to_string(),
        None => text.to_string(),
    }
}

/// The text cut to at most `max` bytes, at a character boundary.
fn cut_bytes(text: &str, max: usize) -> String {
    text.get(..text.floor_char_boundary(max)).unwrap_or_default().to_string()
}

/// An address as the index keeps it: lower case (the local part too, spec security item T6), at most
/// [`MAX_ID_BYTES`].
fn address_key(address: &str) -> String {
    cut_bytes(&address.to_lowercase(), MAX_ID_BYTES)
}

/// The different domains of the mailboxes of all `From` fields of `root` ([`ParsedMessage::from_domains`]).
fn from_domains(root: MessageRef<'_>) -> Vec<String> {
    let mut domains: Vec<String> = Vec::new();
    for list in root.all_from() {
        for address in list.mailboxes().filter_map(|mailbox| mailbox.address()) {
            let Some((_, domain)) = address.rsplit_once('@') else {
                continue;
            };
            // The A-label form, so that the Unicode form and the punycode form of one domain are one domain.
            let domain = cut_bytes(&a_label(domain), MAX_ID_BYTES);
            if domains.len() < MAX_FROM_DOMAINS && !domains.contains(&domain) {
                domains.push(domain);
            }
        }
    }
    domains
}

/// The A-label form of a domain, in lower case, with no last dot (the form of the DMARC names of `mail-auth`). A domain
/// that IDNA refuses is kept in lower case.
pub(crate) fn a_label(domain: &str) -> String {
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    if domain.is_ascii() { domain.to_ascii_lowercase() } else { idna::domain_to_ascii(domain).unwrap_or_else(|_| domain.to_lowercase()) }
}

/// The addresses of a list, lower case.
fn addresses(list: AddressList<'_>) -> Vec<String> {
    list.mailboxes().filter_map(|mailbox| mailbox.address()).take(MAX_LIST_ADDRESSES).map(address_key).collect()
}

/// The display form of a list: `Name <address>` or `address`, with `, ` between, at most [`MAX_ADDRESS_TEXT_CHARS`].
fn display_text(list: AddressList<'_>) -> String {
    let mut out = String::new();
    let mut chars = 0usize;
    for mailbox in list.mailboxes() {
        let one = match (mailbox.name().filter(|name| !name.is_empty()), mailbox.address()) {
            (Some(name), Some(address)) => format!("{} <{address}>", display_name(name)),
            (Some(name), None) => display_name(name),
            (None, Some(address)) => address.to_string(),
            (None, None) => continue,
        };
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&one);
        chars = chars.saturating_add(one.chars().count()).saturating_add(2);
        if chars > MAX_ADDRESS_TEXT_CHARS {
            break;
        }
    }
    cut_chars(&out, MAX_ADDRESS_TEXT_CHARS)
}

/// A display name, quoted when it holds a character that has a meaning in an address list.
fn display_name(name: &str) -> String {
    if name.contains([',', ';', '<', '>', '"', '@', ':', '\\']) {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_string()
    }
}

/// One entry of the part list, with the part that it came from.
struct Walked {
    entry: PartEntry,
    /// The file names of the part ([`ParsedMessage::file_names`]).
    names: Vec<String>,
    part: PartId,
    /// The part is inside a `message/rfc822` part of the message.
    in_message: bool,
}

/// The entries of the tree in order (spec 10.2): one for each leaf part and each `message/rfc822` part, at most
/// `max_parts`. The tree is walked with a stack, not with recursion.
fn walk<'m>(raw: &[u8], root: MessagePart<'m>, max_parts: usize) -> Vec<Walked> {
    let mut out: Vec<Walked> = Vec::new();
    // Each item is a part and its id; a multipart has no entry, and its id is the prefix of the ids of its children.
    let mut stack: Vec<(MessagePart<'m>, String, bool)> = vec![(root, slot(String::new(), root), false)];
    while let Some((part, id, in_message)) = stack.pop() {
        if out.len() >= max_parts {
            break;
        }
        // A part whose offsets are not in the raw input has no range there (B6). The parser does not make one.
        if part.message().source() != Source::Raw {
            continue;
        }
        if part.is_multipart() {
            let children: Vec<MessagePart<'m>> = part.children().collect();
            for (number, child) in children.into_iter().enumerate().rev() {
                stack.push((child, join(&id, number.saturating_add(1)), in_message));
            }
            continue;
        }
        let Some(entry) = entry(raw, part, id.clone()) else {
            continue;
        };
        out.push(Walked { entry, names: file_names(part), part: part.id(), in_message });
        if let Some(nested) = part.nested() {
            let inner = nested.root_part();
            stack.push((inner, slot(id, inner), true));
        }
    }
    out
}

/// The file names of `part`: the `filename` and the `name` of Content-Disposition and of Content-Type (a sender can put
/// either parameter on either header, and a client can show either), each one not empty, each cut to its last
/// [`MAX_ID_BYTES`] bytes (the extension is at the end). The same name two times is kept one time.
fn file_names(part: MessagePart<'_>) -> Vec<String> {
    let disposition = part.content_disposition();
    let content_type = part.content_type();
    let fields = [
        disposition.and_then(|disposition| disposition.attribute("filename")),
        disposition.and_then(|disposition| disposition.attribute("name")),
        content_type.and_then(|content_type| content_type.attribute("name")),
        content_type.and_then(|content_type| content_type.attribute("filename")),
    ];
    let mut names: Vec<String> = Vec::new();
    for name in fields.into_iter().flatten().filter(|name| !name.is_empty()) {
        let name = cut_front(name, MAX_ID_BYTES);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The last at most `max` bytes of the text, from a character boundary.
fn cut_front(text: &str, max: usize) -> String {
    let start = text.ceil_char_boundary(text.len().saturating_sub(max));
    text.get(start..).unwrap_or_default().to_string()
}

/// The id of a part that is the root of a message: the prefix itself for a multipart, else `<prefix>.1` (or `1` at the
/// top).
fn slot(prefix: String, part: MessagePart<'_>) -> String {
    if part.is_multipart() { prefix } else { join(&prefix, 1) }
}

fn join(prefix: &str, number: usize) -> String {
    if prefix.is_empty() { number.to_string() } else { format!("{prefix}.{number}") }
}

/// The byte range `[start, end)` as `[offset, length]`, when it lies inside `raw`.
fn span(raw: &[u8], start: u32, end: u32) -> Option<[u64; 2]> {
    let (start_at, end_at) = (usize::try_from(start).ok()?, usize::try_from(end).ok()?);
    raw.get(start_at..end_at)?;
    Some([u64::from(start), u64::from(end.checked_sub(start)?)])
}

/// The entry of a leaf or message part; `None` when a range of the part is not inside `raw`.
fn entry(raw: &[u8], part: MessagePart<'_>, id: String) -> Option<PartEntry> {
    let header = span(raw, part.offset_header(), part.offset_body())?;
    let body = span(raw, part.offset_body(), part.offset_end())?;
    let content_type = part.content_type();
    let declared = content_type.map(|ct| match ct.subtype() {
        Some(subtype) => format!("{}/{}", ct.ctype(), subtype).to_ascii_lowercase(),
        None if ct.ctype().eq_ignore_ascii_case("text") => "text/plain".to_string(),
        None => OCTET_STREAM.to_string(),
    });
    let part_type = if part.flags().contains(PartFlags::LIMIT_REACHED) {
        // The parser stopped here (the part or depth limit): the part holds bytes that it did not read.
        OCTET_STREAM.to_string()
    } else {
        match declared {
            Some(declared) if !declared.starts_with("multipart/") => cut_bytes(&declared, MAX_ID_BYTES),
            Some(_) => OCTET_STREAM.to_string(),
            None if part.is_message() => "message/rfc822".to_string(),
            None => "text/plain".to_string(),
        }
    };
    let value = |text: &str| cut_bytes(text, MAX_ID_BYTES);
    let encoded = part.raw_body();
    let size = match part.encoding() {
        Encoding::Base64 => {
            let line_ends = encoded.iter().filter(|byte| matches!(byte, b'\r' | b'\n')).count();
            u64::try_from(encoded.len().saturating_sub(line_ends) / 4 * 3).unwrap_or(u64::MAX)
        }
        _ => body[1],
    };
    Some(PartEntry {
        id,
        part_type,
        charset: content_type.and_then(|ct| ct.attribute("charset")).map(|charset| value(&charset.to_ascii_lowercase())),
        encoding: part.content_transfer_encoding().map(|encoding| value(&encoding.trim().to_ascii_lowercase())),
        disposition: part.content_disposition().map(|disposition| value(&disposition.ctype().to_ascii_lowercase())),
        name: part.attachment_name().filter(|name| !name.is_empty()).map(value),
        cid: part.content_id().filter(|cid| !cid.is_empty()).map(value),
        size,
        header,
        body,
    })
}

/// One part that covers the input: the input was not parsed (too large, or nothing to read).
fn unparsed(raw: &[u8]) -> ParsedMessage {
    let len = u64::try_from(raw.len()).unwrap_or(u64::MAX);
    ParsedMessage {
        message_id: None,
        in_reply_to: None,
        references: Vec::new(),
        subject: String::new(),
        thread_key: String::new(),
        from_name: String::new(),
        from_address: String::new(),
        from_domains: Vec::new(),
        reply_to: String::new(),
        to_text: String::new(),
        cc_text: String::new(),
        to_addresses: Vec::new(),
        cc_addresses: Vec::new(),
        date: None,
        parts: vec![octet_stream([0, 0], [0, len])],
        body_text: String::new(),
        html_part: None,
        other_parts: Vec::new(),
        snippet: String::new(),
        has_attachments: false,
        file_names: Vec::new(),
        received_count: 0,
        calendar: None,
        parse_ok: false,
        header_limit: false,
    }
}

/// The one entry of a message whose tree gave no entry (a multipart with no part): its root header and body.
fn cover(raw: &[u8], root: MessagePart<'_>) -> PartEntry {
    let len = u64::try_from(raw.len()).unwrap_or(u64::MAX);
    let header = span(raw, root.offset_header(), root.offset_body()).unwrap_or([0, 0]);
    // The parser keeps its offsets inside the input, so the fallback only guards a parser bug: the body is then the
    // bytes after the header block.
    let body_start = header[0].checked_add(header[1]).filter(|start| *start <= len).unwrap_or(len);
    let body = span(raw, root.offset_body(), root.offset_end()).unwrap_or([body_start, len.saturating_sub(body_start)]);
    octet_stream(header, body)
}

fn octet_stream(header: [u64; 2], body: [u64; 2]) -> PartEntry {
    PartEntry {
        id: "1".to_string(),
        part_type: OCTET_STREAM.to_string(),
        charset: None,
        encoding: None,
        disposition: None,
        name: None,
        cid: None,
        size: body[1],
        header,
        body,
    }
}

/// Ruling 16: a part with disposition `attachment`, or a part with a name whose type is not `text/*`.
fn is_attachment(entry: &PartEntry) -> bool {
    entry.disposition.as_deref() == Some("attachment") || (entry.name.is_some() && !entry.part_type.starts_with("text/"))
}

/// Whether the part is `type_/subtype`, with `text/plain` for a part with no type.
fn is_type(part: MessagePart<'_>, type_: &str, subtype: &str) -> bool {
    match part.content_type() {
        Some(_) => part.is_content_type(type_, subtype),
        None => type_ == "text" && subtype == "plain" && !part.is_message(),
    }
}

fn is_attachment_part(part: MessagePart<'_>) -> bool {
    part.content_disposition().is_some_and(|disposition| disposition.is_attachment())
}

/// A part that can hold the main body: a text or HTML leaf, or a multipart, and not an attachment.
fn holds_body(part: MessagePart<'_>) -> bool {
    !is_attachment_part(part)
        && !part.flags().contains(PartFlags::LIMIT_REACHED)
        && (part.is_multipart() || is_type(part, "text", "plain") || is_type(part, "text", "html"))
}

/// The part where the main body starts: from `part`, down the first part that can hold a body of each multipart, to a
/// leaf or a `multipart/alternative`. The parser's depth limit bounds the loop.
fn descend(mut part: MessagePart<'_>) -> Option<MessagePart<'_>> {
    for _ in 0..MAX_DEPTH {
        if !part.is_multipart() || part.is_content_type("multipart", "alternative") {
            return Some(part);
        }
        part = part.children().find(|child| holds_body(*child))?;
    }
    None
}

/// The main body (ruling 19): the first `text/plain` and the first `text/html` of the first `multipart/alternative` at
/// the top, or the top part itself.
fn main_body(root: MessagePart<'_>) -> (Option<PartId>, Option<PartId>) {
    let Some(top) = descend(root).filter(|part| holds_body(*part)) else {
        return (None, None);
    };
    let candidates: Vec<MessagePart<'_>> = if top.is_multipart() {
        top.children().filter(|child| holds_body(*child)).filter_map(|child| descend(child).filter(|leaf| !leaf.is_multipart())).collect()
    } else {
        vec![top]
    };
    let first = |subtype: &str| candidates.iter().find(|part| is_type(**part, "text", subtype)).map(MessagePart::id);
    (first("plain"), first("html"))
}

/// The text of the main body: the `text/plain` part, else the text of the HTML part (ruling 20), at most `max_bytes`.
fn body_text(plain: Option<MessagePart<'_>>, html: Option<MessagePart<'_>>, max_bytes: usize) -> String {
    if let Some(text) = plain.and_then(|part| part.text_prefix_bytes(max_bytes)) {
        return text.into_owned();
    }
    // Tags take room: read four times the cap of HTML for the cap of text.
    html.and_then(|part| part.text_prefix_bytes(max_bytes.saturating_mul(4))).map_or_default(|html| cut_bytes(&html_text(&html), max_bytes))
}

/// The calendar part: its method from the `method` parameter or the `METHOD` property; `None` when it has no method or
/// is larger than `max_bytes`.
fn calendar_part(part: MessagePart<'_>, max_bytes: usize) -> Option<CalendarPart> {
    if part.decoded_len() > max_bytes {
        return None;
    }
    let ical = part.text()?.into_owned();
    let from_type = part.content_type().and_then(|ct| ct.attribute("method")).map(str::to_string);
    let from_text = || {
        ical.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim().eq_ignore_ascii_case("METHOD").then(|| value.to_string())
        })
    };
    let method = cut_bytes(from_type.or_else(from_text)?.trim(), 64).to_ascii_uppercase();
    (!method.is_empty()).then_some(CalendarPart { method, ical })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

    /// The id, the header range and the body range of each entry.
    fn ranges(parsed: &ParsedMessage) -> Vec<(String, [u64; 2], [u64; 2])> {
        parsed.parts.iter().map(|part| (part.id.clone(), part.header, part.body)).collect()
    }

    /// Ruling 28: the ranges of `with_prefix` are the ranges of a parse of the prefix and the bytes, for a message of one
    /// part (its header block starts at 0 and holds the prefix), a multipart message and a message that does not parse.
    #[test]
    fn with_prefix_gives_the_ranges_of_the_stored_bytes() {
        let prefix = b"Return-Path: <x@b.test>\r\nReceived: from c.test by mx.a.test; 1 Jan 2027 00:00:00 +0000\r\n";
        let len = u64::try_from(prefix.len()).unwrap_or(u64::MAX);
        let single = b"From: a@b.test\r\nSubject: one\r\n\r\nhello\r\n".as_slice();
        let multi = b"From: a@b.test\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\n\
                      one\r\n--b\r\nContent-Type: application/pdf\r\n\r\nPDF\r\n--b--\r\n"
            .as_slice();
        for raw in [single, multi] {
            let moved = parse_message(raw, &LIMITS).with_prefix(len);
            let stored = parse_message(&[prefix.as_slice(), raw].concat(), &LIMITS);
            assert!(!moved.parts.is_empty());
            assert_eq!(ranges(&moved), ranges(&stored), "{}", String::from_utf8_lossy(raw));
        }
        let moved = parse_message(single, &LIMITS).with_prefix(len);
        assert_eq!(moved.parts[0].header[0], 0, "the top-level header block starts at 0");
        assert_eq!(moved.parts[0].header[1], len + 32, "and holds the prefix");

        let unparsed = parse_message(b"no header line\n", &LIMITS).with_prefix(len);
        assert_eq!((unparsed.parts[0].header, unparsed.parts[0].body), ([0, len], [len, 15]));
    }
}
