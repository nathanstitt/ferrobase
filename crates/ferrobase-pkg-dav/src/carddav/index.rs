//! The index of a card (spec 9.3; ruling 3; the seed of Task 1):
//!
//! - `uid` = UID (required: a card with none is 400 `valid-address-data`, ruling 4); `fullName` = FN; `familyName` and
//!   `givenName` = the first and the second part of N; `org` = the first part of ORG; `title` = TITLE; `note` = NOTE, cut
//!   to 4,000 characters at a character boundary.
//! - `email` = the EMAIL with `PREF=1` (4.0) or `TYPE=pref` (3.0), else the first, in lower case; `phone` = the TEL that
//!   the same rule chooses, as written. A parameter value is compared without case (Apple writes `type=pref`).
//! - `kind` = `group` for `KIND:group` (4.0) or `X-ADDRESSBOOKSERVER-KIND:group` (3.0), else `individual`.
//!
//! An absent value is null, and so is an empty value or an empty part of N.

use std::collections::{BTreeMap, BTreeSet};

use calcard::common::IanaString;
use calcard::vcard::{VCard, VCardEntry, VCardParameterName, VCardParameterValue, VCardProperty, VCardValue, VCardVersion};
use serde_json::Value;

use super::home::{MAX_MEMBERS, group_member_invalid};
use super::scan::invalid_card;
use crate::caldav::index::TEXT_CHARS;
use crate::object::IndexValues;
use crate::{DavError, Precondition};

/// The Apple name of `KIND` in vCard 3.0.
pub const APPLE_KIND: &str = "X-ADDRESSBOOKSERVER-KIND";
/// The Apple name of `MEMBER` in vCard 3.0.
pub const APPLE_MEMBER: &str = "X-ADDRESSBOOKSERVER-MEMBER";

/// The index of a card: its index values, its UID and its version.
#[derive(Debug, Clone, PartialEq)]
pub struct CardIndex {
    /// The index values by the spec's keys.
    pub values: IndexValues,
    /// The UID.
    pub uid: String,
    /// The vCard version of the text.
    pub version: VCardVersion,
}

/// 415 `supported-address-data` (`dav_unsupported_version`): a card with no version, or one that `dav` does not serve.
#[must_use]
pub fn unsupported_version() -> DavError {
    DavError::Status { status: 415, precondition: Some(Precondition::carddav("supported-address-data")), code: "dav_unsupported_version" }
}

/// 400 `valid-address-data` (`dav_missing_uid`): a card with no UID (ruling 4).
fn missing_uid() -> DavError {
    DavError::Status { status: 400, precondition: Some(Precondition::carddav("valid-address-data")), code: "dav_missing_uid" }
}

/// True when the property of `entry` is `name`: a known property or an `X-` name (any case).
pub(crate) fn is_named(entry: &VCardEntry, name: &str) -> bool {
    entry.name.as_str().eq_ignore_ascii_case(name)
}

/// The text of a parameter value, for a compare without case.
fn param_text(value: &VCardParameterValue) -> Option<String> {
    match value {
        VCardParameterValue::Text(text) => Some(text.clone()),
        VCardParameterValue::Type(kind) => Some(kind.as_str().to_string()),
        VCardParameterValue::Integer(number) => Some(number.to_string()),
        _ => None,
    }
}

/// True when `entry` is marked as preferred: `PREF=1` or `TYPE=pref` (any case).
pub(crate) fn is_pref(entry: &VCardEntry) -> bool {
    entry.params.iter().any(|param| {
        let text = param_text(&param.value).unwrap_or_default();
        match &param.name {
            VCardParameterName::Pref => text.trim() == "1",
            VCardParameterName::Type => text.split(',').any(|kind| kind.trim().eq_ignore_ascii_case("pref")),
            _ => false,
        }
    })
}

/// The position, among the entries of `card` whose property is `property`, of the entry that ruling 3 chooses: the
/// first preferred one, else the first. `None` when the card has no such entry.
pub(crate) fn chosen(card: &VCard, property: &VCardProperty) -> Option<usize> {
    let mut entries = card.entries.iter().filter(|entry| entry.name == *property).enumerate();
    let mut first = None;
    for (at, entry) in entries.by_ref() {
        if is_pref(entry) {
            return Some(at);
        }
        first.get_or_insert(at);
    }
    first
}

/// The text of one value: a list of a structured part joined by commas.
fn value_text(value: &VCardValue) -> Option<String> {
    match value {
        VCardValue::Component(parts) => Some(parts.join(",")),
        other => other.as_text().map(str::to_string),
    }
}

/// A JSON text, or null for an empty text.
fn text_or_null(text: Option<String>) -> Value {
    match text {
        Some(text) if !text.is_empty() => Value::String(text),
        _ => Value::Null,
    }
}

/// The first value of the first entry of `property`.
fn first_text(card: &VCard, property: &VCardProperty) -> Option<String> {
    card.property(property).and_then(|entry| entry.values.first()).and_then(value_text)
}

/// The part `at` of the first entry of `property` (a structured value: N, ORG).
fn part(card: &VCard, property: &VCardProperty, at: usize) -> Option<String> {
    card.property(property).and_then(|entry| entry.values.get(at)).and_then(value_text)
}

/// The value of the entry of `property` that ruling 3 chooses.
fn chosen_text(card: &VCard, property: &VCardProperty) -> Option<String> {
    let at = chosen(card, property)?;
    card.entries.iter().filter(|entry| entry.name == *property).nth(at).and_then(|entry| entry.values.first()).and_then(value_text)
}

/// True when the card is a group: `KIND:group` or `X-ADDRESSBOOKSERVER-KIND:group`.
pub(crate) fn is_group(card: &VCard) -> bool {
    card.entries.iter().any(|entry| {
        (entry.name == VCardProperty::Kind || is_named(entry, APPLE_KIND))
            && entry.values.first().and_then(VCardValue::as_text).is_some_and(|kind| kind.trim().eq_ignore_ascii_case("group"))
    })
}

/// The UIDs that the members of a group card name (`MEMBER` and `X-ADDRESSBOOKSERVER-MEMBER`; ruling 11): the value
/// with no `urn:uuid:` (any case). Each UID once, in the order of the text. The card is a group when its text has a
/// kind line of a group, or when `column_group` is true: the stored `kind` column of its row is `group` (a web write can
/// set it with no kind line in the text, and GET then adds the line). A card that is not a group has no members to
/// check: the list is empty. The work is linear in the count of properties (S3): a set finds a UID that came
/// before, and the read stops at the first UID past [`MAX_MEMBERS`].
///
/// # Errors
/// 403 `dav_group_member_invalid` for more than [`MAX_MEMBERS`] distinct UIDs (R-C5): the answer of a member that names
/// no card.
pub fn checked_members(card: &VCard, column_group: bool) -> Result<Vec<String>, DavError> {
    if !column_group && !is_group(card) {
        return Ok(Vec::new());
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<String> = Vec::new();
    for entry in card.entries.iter().filter(|entry| entry.name == VCardProperty::Member || is_named(entry, APPLE_MEMBER)) {
        let value = entry.values.first().and_then(value_text).unwrap_or_default();
        let value = value.trim();
        let uid = match value.get(..9) {
            Some(prefix) if prefix.eq_ignore_ascii_case("urn:uuid:") => &value[9..],
            _ => value,
        };
        if seen.insert(uid.to_string()) {
            if out.len() == MAX_MEMBERS {
                return Err(group_member_invalid());
            }
            out.push(uid.to_string());
        }
    }
    Ok(out)
}

/// A text cut to `TEXT_CHARS` characters at a character boundary.
fn cut(value: String) -> String {
    if value.chars().count() <= TEXT_CHARS { value } else { value.chars().take(TEXT_CHARS).collect() }
}

/// The index of `card` (ruling 3).
///
/// # Errors
/// 415 `supported-address-data` for a card with no version that `calcard` knows; 400 `valid-address-data` for a card
/// with no UID.
pub fn index_of(card: &VCard) -> Result<CardIndex, DavError> {
    let version = card.version().ok_or_else(unsupported_version)?;
    let uid = card.uid().map(str::trim).filter(|uid| !uid.is_empty()).ok_or_else(missing_uid)?.to_string();
    let mut values: BTreeMap<&'static str, Value> = BTreeMap::new();
    values.insert("uid", Value::String(uid.clone()));
    values.insert("fullName", text_or_null(first_text(card, &VCardProperty::Fn)));
    values.insert("familyName", text_or_null(part(card, &VCardProperty::N, 0)));
    values.insert("givenName", text_or_null(part(card, &VCardProperty::N, 1)));
    values.insert("email", text_or_null(chosen_text(card, &VCardProperty::Email).map(|email| email.to_lowercase())));
    values.insert("phone", text_or_null(chosen_text(card, &VCardProperty::Tel)));
    values.insert("org", text_or_null(part(card, &VCardProperty::Org, 0)));
    values.insert("title", text_or_null(first_text(card, &VCardProperty::Title)));
    values.insert("note", text_or_null(first_text(card, &VCardProperty::Note).map(cut)));
    values.insert("kind", Value::String(if is_group(card) { "group" } else { "individual" }.to_string()));
    Ok(CardIndex { values: IndexValues(values), uid, version })
}

/// The parse of a stored or sent text: one card (S15: the scan runs first).
///
/// # Errors
/// 400 `valid-address-data` for a text that fails the scan or that `calcard` does not give as one card.
pub fn parse_card(text: &str) -> Result<VCard, DavError> {
    super::scan::scan(text)?;
    let mut parser = calcard::Parser::new(text);
    let calcard::Entry::VCard(card) = parser.entry() else { return Err(invalid_card()) };
    // The scan refuses a second card; a second component of the parse is one too (brief: "two VCARDs").
    if matches!(parser.entry(), calcard::Entry::VCard(_) | calcard::Entry::ICalendar(_)) {
        return Err(invalid_card());
    }
    Ok(card)
}
