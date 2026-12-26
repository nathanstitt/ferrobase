//! The filter of `addressbook-query` (RFC 6352 10.5; spec 15; plan dav-4 rulings 9, 10, R-C1; S3, S6).
//!
//! The reader accepts only the elements and the attribute values of RFC 6352 10.5 at their places: each other element,
//! namespace or attribute value is 400 `valid-filter`, and each other collation is 403 `supported-collation`, never
//! "match all" (S6). A filter has at most [`MAX_FILTER_ELEMENTS`] elements and a `text-match` at most
//! [`MAX_TEXT_MATCH_BYTES`] bytes (403 `supported-filter` `dav_filter_too_large`, S3). The nesting has the depth limit of
//! the XML reader. The default collation of a card `text-match` is `i;unicode-casemap` (RFC 6352 10.5.4).
//!
//! [`card_matches`] tests a parsed card. A `prop-filter` holds when one property of its name holds its conditions (by
//! its `test`); a `param-filter` holds when one parameter of its name on that property holds its `text-match`. The
//! types of a `text-match` and its test are those of `caldav::filter`. The work is linear in the size of the card for
//! each element of the filter.

use calcard::vcard::{VCard, VCardEntry, VCardParameter, VCardValue};

pub use crate::caldav::filter::{Collation, MatchType, TextMatch as CardTextMatch};
use crate::caldav::filter::{MAX_FILTER_ELEMENTS, MAX_TEXT_MATCH_BYTES, text_matches};
use crate::error::{DavError, Precondition};
use crate::xml::XmlLimits;
use crate::xml::names::NS_CARDDAV;
use crate::xml::read::{Element, parse_raw};

use super::address_data::{AddressDataRequest, address_data_of};

/// The `test` attribute of a filter or a `prop-filter` (RFC 6352 10.5): `anyof` (the default) or `allof`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Test {
    /// One condition holds.
    #[default]
    AnyOf,
    /// Each condition holds.
    AllOf,
}

/// A `prop-filter` (RFC 6352 10.5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardPropFilter {
    /// The property name, upper case.
    pub name: String,
    /// The `test` of the conditions.
    pub test: Test,
    /// True for `is-not-defined`.
    pub is_not_defined: bool,
    /// The `text-match` elements.
    pub texts: Vec<CardTextMatch>,
    /// The `param-filter` elements.
    pub params: Vec<CardParamFilter>,
}

/// A `param-filter` (RFC 6352 10.5.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardParamFilter {
    /// The parameter name, upper case.
    pub name: String,
    /// True for `is-not-defined`.
    pub is_not_defined: bool,
    /// The `text-match`.
    pub text: Option<CardTextMatch>,
}

/// A `CARD:filter` (RFC 6352 10.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardFilter {
    /// The `test` of the `prop-filter` elements.
    pub test: Test,
    /// The `prop-filter` elements.
    pub props: Vec<CardPropFilter>,
}

/// 403 `supported-filter` `dav_filter_too_large` (S3).
fn too_large() -> DavError {
    DavError::Status { status: 403, precondition: Some(Precondition::carddav("supported-filter")), code: "dav_filter_too_large" }
}

/// 400 `valid-filter` (S6).
pub(crate) fn invalid() -> DavError {
    DavError::Status { status: 400, precondition: Some(Precondition::carddav("valid-filter")), code: "dav_filter_invalid" }
}

/// The child elements of `element`; an element of another namespace than CardDAV is not a filter element.
fn carddav_children(element: &Element) -> Result<Vec<&Element>, DavError> {
    let children: Vec<&Element> = element.elements().collect();
    if children.iter().any(|child| child.name.ns != NS_CARDDAV) {
        return Err(invalid());
    }
    Ok(children)
}

/// The count of the elements below `element`, at most one past `limit`.
fn count_below(element: &Element, limit: usize) -> usize {
    let mut count = 0usize;
    for child in element.elements() {
        if count > limit {
            break;
        }
        count += 1 + count_below(child, limit);
    }
    count
}

/// The upper-case `name` attribute of `element`; none or empty is 400.
fn name_of(element: &Element) -> Result<String, DavError> {
    match element.attr("name").map(str::trim) {
        Some(name) if !name.is_empty() => Ok(name.to_ascii_uppercase()),
        _ => Err(invalid()),
    }
}

/// The `test` attribute of `element`.
fn test_of(element: &Element) -> Result<Test, DavError> {
    match element.attr("test").map(str::trim) {
        None | Some("anyof") => Ok(Test::AnyOf),
        Some("allof") => Ok(Test::AllOf),
        Some(_) => Err(invalid()),
    }
}

fn text_match(element: &Element) -> Result<CardTextMatch, DavError> {
    if element.elements().next().is_some() {
        return Err(invalid());
    }
    let value = element.text();
    if value.len() > MAX_TEXT_MATCH_BYTES {
        return Err(too_large());
    }
    let collation = match element.attr("collation").map(str::trim) {
        None | Some("i;unicode-casemap") => Collation::UnicodeCasemap,
        Some("i;ascii-casemap") => Collation::AsciiCasemap,
        Some("i;octet") => Collation::Octet,
        Some(_) => {
            return Err(DavError::Status {
                status: 403,
                precondition: Some(Precondition::carddav("supported-collation")),
                code: "dav_collation_unsupported",
            });
        }
    };
    let negate = match element.attr("negate-condition").map(str::trim) {
        None | Some("no") => false,
        Some("yes") => true,
        Some(_) => return Err(invalid()),
    };
    let match_type = MatchType::of(element.attr("match-type")).ok_or_else(invalid)?;
    Ok(CardTextMatch { value, collation, match_type, negate })
}

fn param_filter(element: &Element) -> Result<CardParamFilter, DavError> {
    let mut filter = CardParamFilter { name: name_of(element)?, is_not_defined: false, text: None };
    for child in carddav_children(element)? {
        match child.name.local.as_str() {
            "is-not-defined" if child.elements().next().is_none() => filter.is_not_defined = true,
            "text-match" if filter.text.is_none() => filter.text = Some(text_match(child)?),
            _ => return Err(invalid()),
        }
    }
    if filter.is_not_defined && filter.text.is_some() {
        return Err(invalid());
    }
    Ok(filter)
}

fn prop_filter(element: &Element) -> Result<CardPropFilter, DavError> {
    let mut filter =
        CardPropFilter { name: name_of(element)?, test: test_of(element)?, is_not_defined: false, texts: Vec::new(), params: Vec::new() };
    for child in carddav_children(element)? {
        match child.name.local.as_str() {
            "is-not-defined" if child.elements().next().is_none() => filter.is_not_defined = true,
            "text-match" => filter.texts.push(text_match(child)?),
            "param-filter" => filter.params.push(param_filter(child)?),
            _ => return Err(invalid()),
        }
    }
    if filter.is_not_defined && (!filter.texts.is_empty() || !filter.params.is_empty()) {
        return Err(invalid());
    }
    Ok(filter)
}

/// The filter of the REPORT body `root`: its one `CARD:filter`, which holds `prop-filter` elements only.
pub(crate) fn card_filter_of(root: &Element) -> Result<CardFilter, DavError> {
    let mut filters = root.elements().filter(|child| child.name.ns == NS_CARDDAV && child.name.local == "filter");
    let (Some(filter), None) = (filters.next(), filters.next()) else { return Err(invalid()) };
    if count_below(filter, MAX_FILTER_ELEMENTS) > MAX_FILTER_ELEMENTS {
        return Err(too_large());
    }
    let test = test_of(filter)?;
    let mut props = Vec::new();
    for child in carddav_children(filter)? {
        if child.name.local != "prop-filter" {
            return Err(invalid());
        }
        props.push(prop_filter(child)?);
    }
    Ok(CardFilter { test, props })
}

/// The `nresults` of the `CARD:limit` of the REPORT body `root` (RFC 6352 8.6.1); `None` with no `limit`.
///
/// # Errors
/// 400 `dav_limit_invalid` for a `limit` with no `nresults`, or with a value that is not a positive integer.
pub(crate) fn limit_of(root: &Element) -> Result<Option<usize>, DavError> {
    let Some(limit) = root.elements().find(|child| child.name.ns == NS_CARDDAV && child.name.local == "limit") else { return Ok(None) };
    let refused = || DavError::Status { status: 400, precondition: None, code: "dav_limit_invalid" };
    let nresults = limit.elements().find(|child| child.name.ns == NS_CARDDAV && child.name.local == "nresults").ok_or_else(refused)?;
    match nresults.text().trim().parse::<usize>() {
        Ok(count) if count > 0 => Ok(Some(count)),
        _ => Err(refused()),
    }
}

/// The filter, the `address-data` request (the default request when the body asks no `address-data`) and the `limit` of
/// an `addressbook-query` body.
///
/// # Errors
/// 403 `supported-filter` or `supported-collation`; 400 `valid-filter`; 400 for a bad `limit`; the refusals of the
/// `address-data` request and of the XML reader.
pub fn parse_card_filter(xml: &str, limits: XmlLimits) -> Result<(CardFilter, AddressDataRequest, Option<usize>), DavError> {
    let root = parse_raw(xml, limits)?;
    let filter = card_filter_of(&root)?;
    Ok((filter, address_data_of(&root)?.unwrap_or_default(), limit_of(&root)?))
}

/// True when `card` matches `filter` (RFC 6352 10.5): with `anyof` one `prop-filter` holds, with `allof` each holds. A
/// filter with no `prop-filter` matches each card.
#[must_use]
pub fn card_matches(card: &VCard, filter: &CardFilter) -> bool {
    if filter.props.is_empty() {
        return true;
    }
    match filter.test {
        Test::AnyOf => filter.props.iter().any(|prop| prop_matches(card, prop)),
        Test::AllOf => filter.props.iter().all(|prop| prop_matches(card, prop)),
    }
}

/// True when one property of `card` of the filter's name holds its conditions (by its `test`); with `is-not-defined`,
/// when no property has the name; with no condition, when one has it.
fn prop_matches(card: &VCard, filter: &CardPropFilter) -> bool {
    let mut named = card.entries.iter().filter(|entry| entry.name.as_str().eq_ignore_ascii_case(&filter.name));
    if filter.is_not_defined {
        return named.next().is_none();
    }
    if filter.texts.is_empty() && filter.params.is_empty() {
        return named.next().is_some();
    }
    named.any(|entry| {
        let value = value_text(entry);
        let mut tests =
            filter.texts.iter().map(|text| text_matches(text, &value)).chain(filter.params.iter().map(|param| param_matches(entry, param)));
        match filter.test {
            Test::AnyOf => tests.any(|holds| holds),
            Test::AllOf => tests.all(|holds| holds),
        }
    })
}

/// True when one parameter of `entry` of the filter's name holds its `text-match`; with `is-not-defined`, when no
/// parameter has the name; with no `text-match`, when one has it. A value of more than one item (`TYPE=work,home`)
/// holds when one item holds; `negate-condition` applies to that answer.
fn param_matches(entry: &VCardEntry, filter: &CardParamFilter) -> bool {
    let mut named = entry.params.iter().filter(|param| param.name.as_str().eq_ignore_ascii_case(&filter.name));
    if filter.is_not_defined {
        return named.next().is_none();
    }
    let Some(text) = &filter.text else { return named.next().is_some() };
    let positive = CardTextMatch { negate: false, ..text.clone() };
    named.any(|param| {
        let value = param_value(entry, param);
        let found = split_unquoted(&value, ',').iter().any(|item| text_matches(&positive, item.trim_matches('"')));
        found != text.negate
    })
}

/// The content line of `entry` as the `calcard` writer gives it in vCard 4.0, unfolded and with no line end.
fn written(entry: &VCardEntry) -> String {
    let mut out = String::new();
    // A write into a `String` does not fail.
    let _ = entry.write_to(&mut out, true);
    out.replace("\r\n ", "").replace("\r\n\t", "").trim_end_matches(['\r', '\n']).to_string()
}

/// The parts of `text` between the `separator` characters that are not in a quoted value.
fn split_unquoted(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut quoted, mut start) = (false, 0);
    for (at, character) in text.char_indices() {
        match character {
            '"' => quoted = !quoted,
            found if found == separator && !quoted => {
                parts.push(&text[start..at]);
                start = at + found.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// The byte index of the first `:` of a content line that is not in a quoted parameter value.
fn value_colon(line: &str) -> Option<usize> {
    let mut quoted = false;
    for (at, character) in line.char_indices() {
        match character {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some(at),
            _ => {}
        }
    }
    None
}

/// The value of the parameter `param` of `entry` as written (`TYPE=work` gives `WORK`: `calcard` writes a known type in
/// upper case).
fn param_value(entry: &VCardEntry, param: &VCardParameter) -> String {
    let alone = VCardEntry { group: None, name: entry.name.clone(), params: vec![param.clone()], values: Vec::new() };
    let line = written(&alone);
    let head = &line[..value_colon(&line).unwrap_or(line.len())];
    head.split_once(';').and_then(|(_, param)| param.split_once('=')).map_or_else(String::new, |(_, value)| value.to_string())
}

/// The value of a property as text: its text values as they are, joined with `;` (the parts of N, ADR and ORG), else the
/// value as written.
fn value_text(entry: &VCardEntry) -> String {
    let texts: Option<Vec<String>> = entry
        .values
        .iter()
        .map(|value| match value {
            VCardValue::Component(parts) => Some(parts.join(",")),
            other => other.as_text().map(str::to_string),
        })
        .collect();
    match texts {
        Some(texts) if !texts.is_empty() => texts.join(";"),
        _ => {
            let line = written(&VCardEntry { group: None, ..entry.clone() });
            value_colon(&line).map_or_else(String::new, |at| line[at + 1..].to_string())
        }
    }
}
