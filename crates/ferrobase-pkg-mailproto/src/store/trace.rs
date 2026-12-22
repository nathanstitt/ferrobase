//! The trace headers of a raw blob (spec 10.1).
//!
//! An `Authentication-Results` header that a sender wrote with our `authserv-id` would look like a result of this
//! server, so it is removed before the store (RFC 8601, section 5). It is the only change of the received bytes (spec
//! ruling 4). The scan reads the top header block once, with `get` for each byte; it does not panic on any input.

use std::borrow::Cow;

/// The field name of the results header.
const AUTHENTICATION_RESULTS: &[u8] = b"Authentication-Results";

/// The raw message without each `Authentication-Results` header of its top header block whose `authserv-id` is
/// `authserv_id` (ASCII case is ignored; a folded header is one header). The body and every other header stay as they
/// are. Input with no such header is given back borrowed, not copied.
pub fn strip_own_auth_results<'a>(raw: &'a [u8], authserv_id: &str) -> Cow<'a, [u8]> {
    if authserv_id.is_empty() {
        return Cow::Borrowed(raw);
    }
    let mut removed: Vec<(usize, usize)> = Vec::new();
    // The SMTP DATA path (mail-3) gives CRLF lines. A bare CR also ends a line here, so that a sender cannot hide a
    // header with our id behind a bare CR from a reader that splits lines at CR.
    let mut at = 0;
    while at < raw.len() {
        let line_end = next_line(raw, at);
        let line = raw.get(at..line_end).unwrap_or_default();
        if line == b"\n" || line == b"\r\n" {
            break;
        }
        // The field goes on over each next line that starts with white space (RFC 5322, section 2.2.3).
        let mut field_end = line_end;
        while matches!(raw.get(field_end), Some(b' ' | b'\t')) {
            field_end = next_line(raw, field_end);
        }
        if let Some(field) = raw.get(at..field_end)
            && is_ours(field, authserv_id.as_bytes())
        {
            removed.push((at, field_end));
        }
        at = field_end;
    }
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

/// The offset after the line end (LF, CRLF or a bare CR) of the line that starts at `at` (the end of the input when the
/// line has none).
fn next_line(raw: &[u8], at: usize) -> usize {
    let Some(end) = raw.get(at..).and_then(|rest| rest.iter().position(|byte| matches!(byte, b'\n' | b'\r'))) else {
        return raw.len();
    };
    let end = at.saturating_add(end);
    match (raw.get(end), raw.get(end.saturating_add(1))) {
        (Some(b'\r'), Some(b'\n')) => end.saturating_add(2),
        _ => end.saturating_add(1),
    }
}

/// Whether the field is `Authentication-Results` with the id `ours`.
fn is_ours(field: &[u8], ours: &[u8]) -> bool {
    let Some(colon) = field.iter().position(|byte| *byte == b':') else {
        return false;
    };
    let name = field.get(..colon).unwrap_or_default().trim_ascii();
    name.eq_ignore_ascii_case(AUTHENTICATION_RESULTS)
        && authserv_id(field.get(colon.saturating_add(1)..).unwrap_or_default()).is_some_and(|id| id.eq_ignore_ascii_case(ours))
}

/// The `authserv-id` at the start of a results value (RFC 8601, section 2.2): after white space, line ends and comments,
/// a token up to white space, `;` or `(`, or a quoted string.
fn authserv_id(value: &[u8]) -> Option<&[u8]> {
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
        let end = quoted.iter().position(|byte| *byte == b'"')?;
        return quoted.get(..end);
    }
    let end = rest.iter().position(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b';' | b'(')).unwrap_or(rest.len());
    rest.get(..end).filter(|id| !id.is_empty())
}
