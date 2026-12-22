//! The trace headers of a raw blob (spec 10.1).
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

use std::borrow::Cow;

/// The field name of the results header.
const AUTHENTICATION_RESULTS: &[u8] = b"Authentication-Results";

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
    let mut removed: Vec<(usize, usize)> = Vec::new();
    let mut line = 0;
    while let Some(field_start) = field_start(raw, line) {
        let field_end = field_end(raw, field_start);
        match named_line(raw, line, field_start, field_end) {
            Named::Field { line_start, colon } => {
                if is_ours(raw.get(line_start..field_end).unwrap_or_default(), colon, authserv_id.as_bytes()) {
                    removed.push((line_start, field_end));
                }
            }
            Named::BlockEnd => break,
            Named::None => {}
        }
        line = field_end;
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
    let name = field.get(..colon).unwrap_or_default();
    let name = name.trim_ascii_start();
    let end = name.iter().rposition(|byte| !matches!(byte, b' ' | b'\t')).map_or(0, |last| last.saturating_add(1));
    name.get(..end).unwrap_or_default().eq_ignore_ascii_case(AUTHENTICATION_RESULTS)
        && authserv_id(field.get(colon.saturating_add(1)..).unwrap_or_default()).is_some_and(|id| same_id(&id, ours))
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
