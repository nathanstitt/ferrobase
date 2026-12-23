//! The text rules that the reader and the writers share.

use std::borrow::Cow;

use quick_xml::escape::escape;

/// Whether `c` is a character that XML 1.0 allows in a document.
pub(crate) fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

/// Escapes a text or an attribute value for output. A character that XML 1.0 forbids (a control character that a row
/// holds, for example) becomes U+FFFD: one such character would make the whole body not well-formed for each client.
pub(crate) fn esc(text: &str) -> String {
    let clean: Cow<'_, str> = if text.chars().all(is_xml_char) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(text.chars().map(|c| if is_xml_char(c) { c } else { '\u{FFFD}' }).collect())
    };
    // `escape` of quick-xml 0.42 also writes each CR as `&#13;`: an XML reader changes a bare CR or CRLF to LF but keeps a
    // character reference, so a `calendar-data` text keeps its CRLF (S12, test `dav_cal_query::calendar_data_keeps_cr`).
    escape(clean).into_owned()
}
