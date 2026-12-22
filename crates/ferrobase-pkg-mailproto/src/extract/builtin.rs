//! The built-in extractors of the server process (spec 10.6, ruling 20): `text/*` that is not HTML, changed to UTF-8;
//! `text/html`, through the text of the sanitizer's parser (`html_text`); and `message/rfc822`, one level: the `From`,
//! `To`, `Subject` and `Date` lines of the inner message and the text of its main body. The parts of an inner message
//! are not read. No other type is read here: a document goes to the convert worker (ruling 21).

use crate::http::decode::TextDecoder;
use crate::http::html::html_text;
use crate::store::parse::{ParseLimits, PartEntry, parse_message};

/// The most bytes of the HTML source of a part, as a multiple of `maxIndexedTextBytes`: the tags and the attributes go,
/// so the source is longer than its text (the HTML read uses the same cap).
const HTML_SOURCE_FACTOR: usize = 4;

/// The media type of a `message/rfc822` part.
const RFC822: &str = "message/rfc822";

/// True when a built-in extractor of this module reads the media type `part_type` (lower case, as the part list has it).
#[must_use]
pub fn is_builtin(part_type: &str) -> bool {
    part_type.starts_with("text/") || part_type == RFC822
}

/// The text of one part: `bytes` is the body of the part with its transfer encoding decoded. `None` for a type that no
/// built-in extractor reads. The text is at most `limits.max_text_bytes` bytes, cut at a character boundary.
#[must_use]
pub fn builtin_text(part: &PartEntry, bytes: &[u8], limits: &ParseLimits) -> Option<String> {
    let cap = limits.max_text_bytes;
    let text = match part.part_type.as_str() {
        "text/html" => html_text(&charset_text(part, bytes, cap.saturating_mul(HTML_SOURCE_FACTOR))),
        RFC822 => rfc822_text(bytes, limits),
        other if other.starts_with("text/") => charset_text(part, bytes, cap),
        _ => return None,
    };
    Some(cut_text(text, cap))
}

/// `text` cut to at most `max` bytes, at a character boundary.
#[must_use]
pub fn cut_text(mut text: String, max: usize) -> String {
    if text.len() > max {
        let end = text.floor_char_boundary(max);
        text.truncate(end);
    }
    text
}

/// The first `cap` bytes of `bytes` in the charset of the part, as UTF-8 (a bad byte is replaced).
fn charset_text(part: &PartEntry, bytes: &[u8], cap: usize) -> String {
    let bytes = bytes.get(..cap).unwrap_or(bytes);
    let mut text = String::with_capacity(bytes.len());
    let mut decoder = TextDecoder::new(part.charset.as_deref());
    decoder.push(bytes, &mut text);
    decoder.finish(&mut text);
    text
}

/// The header lines and the body text of an inner message, one level. The parse has the limits of the outer message.
fn rfc822_text(bytes: &[u8], limits: &ParseLimits) -> String {
    let inner = parse_message(bytes, limits);
    let mut lines = Vec::new();
    let from = match (inner.from_name.is_empty(), inner.from_address.is_empty()) {
        (true, true) => String::new(),
        (false, true) => inner.from_name.clone(),
        (true, false) => inner.from_address.clone(),
        (false, false) => format!("{} <{}>", inner.from_name, inner.from_address),
    };
    if !from.is_empty() {
        lines.push(format!("From: {from}"));
    }
    if !inner.to_text.is_empty() {
        lines.push(format!("To: {}", inner.to_text));
    }
    if !inner.subject.is_empty() {
        lines.push(format!("Subject: {}", inner.subject));
    }
    if let Some(date) = inner.date {
        lines.push(format!("Date: {}", mail_parser::DateTime::from_timestamp(date.div_euclid(1_000)).to_rfc822()));
    }
    let mut text = lines.join("\n");
    if !inner.body_text.is_empty() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&inner.body_text);
    }
    text
}
