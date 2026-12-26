//! The card that `dav` builds from the index of a row that the web app made (spec 16.2; ruling 7; S11). The form is
//! fixed, so the same values give the same bytes and the same ETag: `BEGIN:VCARD`, `VERSION`, `PRODID`, `UID`, `FN` (the
//! `fullName`, else the given and family names joined by a space, else the email), `N`, `EMAIL`, `TEL`, `ORG`, `TITLE`,
//! `NOTE`, `KIND:group` (4.0) or `X-ADDRESSBOOKSERVER-KIND:group` (3.0) for a group, `REV` (the `objects.modified`
//! value; never the clock) and `END:VCARD`. A property with no value is left out, but for `UID`, `FN` and `N`. Each line
//! ends with CRLF and is folded at 75 octets; each web value is escaped.

use calcard::vcard::VCardVersion;
use chrono::DateTime;
use serde_json::Value;

use super::index::APPLE_KIND;
use crate::caldav::build::PRODID;
use crate::object::build::{escape_text, fold};
use crate::object::{CodecCtx, IndexValues};

/// The text of the index value `key`; empty for none.
pub(crate) fn text_of<'a>(values: &'a IndexValues, key: &str) -> &'a str {
    values.0.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The `VERSION` value of `version`.
pub(crate) fn version_value(version: VCardVersion) -> &'static str {
    match version {
        VCardVersion::V3_0 => "3.0",
        VCardVersion::V2_0 => "2.0",
        VCardVersion::V2_1 => "2.1",
        VCardVersion::V4_0 => "4.0",
    }
}

/// The FN of a built card (ruling 7).
fn full_name(values: &IndexValues) -> String {
    let full = text_of(values, "fullName");
    if !full.is_empty() {
        return full.to_string();
    }
    let joined = [text_of(values, "givenName"), text_of(values, "familyName")]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() { text_of(values, "email").to_string() } else { joined }
}

/// The kind line of a group in `version`.
pub(crate) fn kind_line(version: VCardVersion) -> String {
    if version == VCardVersion::V4_0 { "KIND:group".to_string() } else { format!("{APPLE_KIND}:group") }
}

/// The `REV` value of `ms`: a UTC time in the basic form. `None` for a time out of range.
fn rev_of(ms: i64) -> Option<String> {
    Some(DateTime::from_timestamp_millis(ms)?.format("%Y%m%dT%H%M%SZ").to_string())
}

/// The built card of `values` in `version` (ruling 7).
#[must_use]
pub fn build(values: &IndexValues, version: VCardVersion, ctx: &CodecCtx) -> String {
    let mut lines = vec![
        "BEGIN:VCARD".to_string(),
        format!("VERSION:{}", version_value(version)),
        format!("PRODID:{PRODID}"),
        format!("UID:{}", escape_text(text_of(values, "uid"))),
        format!("FN:{}", escape_text(&full_name(values))),
        format!("N:{};{};;;", escape_text(text_of(values, "familyName")), escape_text(text_of(values, "givenName"))),
    ];
    for (key, name) in [("email", "EMAIL"), ("phone", "TEL"), ("org", "ORG"), ("title", "TITLE"), ("note", "NOTE")] {
        let value = text_of(values, key);
        if !value.is_empty() {
            lines.push(format!("{name}:{}", escape_text(value)));
        }
    }
    if text_of(values, "kind") == "group" {
        lines.push(kind_line(version));
    }
    if let Some(rev) = ctx.modified.and_then(rev_of) {
        lines.push(format!("REV:{rev}"));
    }
    lines.push("END:VCARD".to_string());
    lines.iter().map(|line| fold(line)).collect()
}
