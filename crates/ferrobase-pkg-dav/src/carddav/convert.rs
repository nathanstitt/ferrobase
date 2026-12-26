//! The conversion of a card between vCard 3.0 and 4.0 (spec 15; ruling 5; B1, R-C6). The writer of `calcard` writes the
//! version line and the form of binary values, dates and the charset of a version, but it keeps each property and
//! parameter name as parsed (B1). So the conversion first maps, in both directions:
//!
//! - `KIND` (4.0) ↔ `X-ADDRESSBOOKSERVER-KIND` (3.0, Apple);
//! - `MEMBER` (4.0) ↔ `X-ADDRESSBOOKSERVER-MEMBER` (3.0, Apple);
//! - on EMAIL and TEL, `PREF=1` (4.0) ↔ `TYPE=pref` (3.0). A `PREF` of another value has no 3.0 form and goes.
//!
//! A conversion to the version of the text gives the text byte for byte. The work is linear in the count of properties.

use axum::http::{HeaderMap, header};
use calcard::vcard::{VCard, VCardEntry, VCardParameter, VCardParameterName, VCardParameterValue, VCardProperty, VCardValue, VCardVersion};

use super::address_data::AddressDataRequest;
use super::index::{APPLE_KIND, APPLE_MEMBER, is_named, is_pref};

/// The vCard version of a `version` parameter value: `3.0` or `4.0` (quoted or not); `None` for another.
fn version_of(text: &str) -> Option<VCardVersion> {
    match text.trim().trim_matches('"') {
        "3.0" => Some(VCardVersion::V3_0),
        "4.0" => Some(VCardVersion::V4_0),
        _ => None,
    }
}

/// The version that a request asks for (ruling 5): the `version` of its `address-data` element, else the `version`
/// parameter of the first `text/vcard` media range of `Accept` (RFC 6352 section 6.3.2.1). `None`: the stored version.
#[must_use]
pub fn asked_version(headers: &HeaderMap, request: Option<&AddressDataRequest>) -> Option<VCardVersion> {
    if let Some(version) = request.and_then(|request| request.version) {
        return Some(version);
    }
    let accept = headers.get(header::ACCEPT).and_then(|value| value.to_str().ok())?;
    accept.split(',').find_map(|range| {
        let mut parts = range.split(';');
        let media = parts.next()?.trim();
        if !media.eq_ignore_ascii_case("text/vcard") {
            return None;
        }
        parts.find_map(|param| {
            let (name, value) = param.split_once('=')?;
            if name.trim().eq_ignore_ascii_case("version") { version_of(value) } else { None }
        })
    })
}

/// True when the parameter is `TYPE=pref` (any case).
fn is_pref_type(param: &VCardParameter) -> bool {
    param.name == VCardParameterName::Type
        && matches!(&param.value, VCardParameterValue::Text(text) if text.trim().eq_ignore_ascii_case("pref"))
}

/// The entry `entry` in the names and parameters of `to`.
fn mapped(entry: &VCardEntry, to: VCardVersion) -> VCardEntry {
    let mut entry = entry.clone();
    let four = to == VCardVersion::V4_0;
    if four {
        if is_named(&entry, APPLE_KIND) {
            entry.name = VCardProperty::Kind;
        } else if is_named(&entry, APPLE_MEMBER) {
            entry.name = VCardProperty::Member;
        }
    } else if entry.name == VCardProperty::Kind {
        entry.name = VCardProperty::Other(APPLE_KIND.to_string());
        let kind = entry.values.first().and_then(VCardValue::as_text).unwrap_or_default().to_ascii_lowercase();
        entry.values = vec![VCardValue::Text(kind)];
    } else if entry.name == VCardProperty::Member {
        entry.name = VCardProperty::Other(APPLE_MEMBER.to_string());
    }
    if matches!(entry.name, VCardProperty::Email | VCardProperty::Tel) {
        let pref = is_pref(&entry);
        entry.params.retain(|param| param.name != VCardParameterName::Pref && !is_pref_type(param));
        if pref {
            entry.params.push(if four {
                VCardParameter { name: VCardParameterName::Pref, value: VCardParameterValue::Integer(1) }
            } else {
                VCardParameter { name: VCardParameterName::Type, value: VCardParameterValue::Text("pref".to_string()) }
            });
        }
    }
    entry
}

/// The GET text `bytes` of a card in the version `to` (ruling 5). The text stays as it is when it has the version `to`,
/// and when it does not parse as one card: the client then gets the stored version, which its `VERSION` line names.
/// Call it in `resolve::blocking` (it parses the card).
#[must_use]
pub fn in_version(bytes: Vec<u8>, to: VCardVersion) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(&bytes) else { return bytes };
    match super::index::parse_card(text) {
        Ok(card) if card.version() != Some(to) => convert(text, &card, to).into_bytes(),
        Ok(_) => bytes,
        Err(_) => {
            tracing::warn!(event = "dav_card_unconverted", "a stored card does not parse: the GET gives its stored version");
            bytes
        }
    }
}

/// The text of `card` (the parse of `raw`) in the version `to`: `raw` itself when the card has that version.
#[must_use]
pub fn convert(raw: &str, card: &VCard, to: VCardVersion) -> String {
    if card.version() == Some(to) {
        return raw.to_string();
    }
    let converted = VCard { entries: card.entries.iter().map(|entry| mapped(entry, to)).collect() };
    let mut out = String::with_capacity(raw.len() + 64);
    // A write to a `String` does not fail.
    let _ = converted.write_to(&mut out, to);
    out
}
