//! The filter of `calendar-query` (RFC 4791 9.7; spec 14.3 step 2; S17, S34).
//!
//! The reader accepts only the elements of RFC 4791 9.7 at their places: each other element, collation or match type
//! is 403 (`supported-filter`, `supported-collation`), never "match all". A filter has at most
//! [`MAX_FILTER_ELEMENTS`] elements and a `text-match` at most [`MAX_TEXT_MATCH_BYTES`] bytes (403 `supported-filter`:
//! the server does not serve a filter that large). The nesting has the depth limit of the XML reader.
//!
//! [`fn@matches`] tests a parsed text. Each `time-range` goes to the caller's function, which has the zones and the
//! expansion of the text (`caldav::query::Expander`).

use calcard::icalendar::{ICalendar, ICalendarComponent, ICalendarEntry, ICalendarValue};
use chrono::NaiveDateTime;

use super::calendar_data::{DataRequest, data_request_of};
use crate::error::{DavError, Precondition};
use crate::xml::XmlLimits;
use crate::xml::names::NS_CALDAV;
use crate::xml::read::{Element, parse_raw};

/// The most elements of one `C:filter` (S17), the `C:filter` element not counted.
pub const MAX_FILTER_ELEMENTS: usize = 100;

/// The most bytes of the text of one `text-match` (S17).
pub const MAX_TEXT_MATCH_BYTES: usize = 1024;

/// A collation of RFC 4790 that a `text-match` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collation {
    /// `i;ascii-casemap` (the default): ASCII letters in either case are equal.
    AsciiCasemap,
    /// `i;unicode-casemap` (RFC 5051): letters in either case are equal.
    UnicodeCasemap,
    /// `i;octet`: the bytes are equal.
    Octet,
}

/// The `match-type` of a match (RFC 6352 10.5.4; the CalendarServer extension of RFC 3744 `match`). A missing
/// `match-type` is `contains`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchType {
    /// The value holds the text.
    #[default]
    Contains,
    /// The value is the text.
    Equals,
    /// The value starts with the text.
    StartsWith,
    /// The value ends with the text.
    EndsWith,
}

impl MatchType {
    /// The match type of the `match-type` attribute `value`; `None` for an unknown name.
    #[must_use]
    pub fn of(value: Option<&str>) -> Option<MatchType> {
        match value.map(str::trim) {
            None | Some("contains") => Some(MatchType::Contains),
            Some("equals") => Some(MatchType::Equals),
            Some("starts-with") => Some(MatchType::StartsWith),
            Some("ends-with") => Some(MatchType::EndsWith),
            Some(_) => None,
        }
    }
}

/// A `text-match`: the text, the collation, the match type and `negate-condition`. A calendar filter accepts only the
/// match type "contains" (RFC 4791 has no other; another `match-type` is refused).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextMatch {
    /// The text to find.
    pub value: String,
    /// The collation.
    pub collation: Collation,
    /// The match type.
    pub match_type: MatchType,
    /// True for `negate-condition="yes"`.
    pub negate: bool,
}

/// A `time-range` in ms UTC; `None` is no bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeRange {
    /// The start (inclusive).
    pub start: Option<i64>,
    /// The end (exclusive).
    pub end: Option<i64>,
}

/// A `comp-filter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompFilter {
    /// The component name, upper case.
    pub name: String,
    /// True for `is-not-defined`.
    pub is_not_defined: bool,
    /// The `time-range`.
    pub time_range: Option<TimeRange>,
    /// The `prop-filter` elements.
    pub props: Vec<PropFilter>,
    /// The `comp-filter` elements.
    pub comps: Vec<CompFilter>,
}

/// A `prop-filter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropFilter {
    /// The property name, upper case.
    pub name: String,
    /// True for `is-not-defined`.
    pub is_not_defined: bool,
    /// The `time-range`.
    pub time_range: Option<TimeRange>,
    /// The `text-match`.
    pub text: Option<TextMatch>,
    /// The `param-filter` elements.
    pub params: Vec<ParamFilter>,
}

/// A `param-filter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamFilter {
    /// The parameter name, upper case.
    pub name: String,
    /// True for `is-not-defined`.
    pub is_not_defined: bool,
    /// The `text-match`.
    pub text: Option<TextMatch>,
}

/// What a `time-range` of a filter applies to.
#[derive(Debug, Clone, Copy)]
pub enum Timed<'a> {
    /// The component at this index of `ICalendar::components`.
    Component(u32),
    /// A property of the component at this index.
    Property(u32, &'a ICalendarEntry),
}

/// 403 `supported-filter` with `code`.
fn unsupported(code: &'static str) -> DavError {
    DavError::Status { status: 403, precondition: Some(Precondition::caldav("supported-filter")), code }
}

/// 400 `valid-filter`.
pub(crate) fn invalid() -> DavError {
    DavError::Status { status: 400, precondition: Some(Precondition::caldav("valid-filter")), code: "dav_filter_invalid" }
}

/// A UTC time of the form `YYYYMMDDTHHMMSSZ` in ms; `None` for another form (a local time included).
pub(crate) fn utc_time(text: &str) -> Option<i64> {
    let local = text.strip_suffix('Z')?;
    let time = NaiveDateTime::parse_from_str(local, "%Y%m%dT%H%M%S").ok()?;
    Some(time.and_utc().timestamp_millis())
}

/// The child elements of `element`; an element of another namespace than CalDAV is not a filter element.
fn caldav_children(element: &Element) -> Result<Vec<&Element>, DavError> {
    let children: Vec<&Element> = element.elements().collect();
    if children.iter().any(|child| child.name.ns != NS_CALDAV) {
        return Err(unsupported("dav_filter_unsupported"));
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

fn time_range(element: &Element) -> Result<TimeRange, DavError> {
    if element.elements().next().is_some() {
        return Err(unsupported("dav_filter_unsupported"));
    }
    let bound = |name: &str| element.attr(name).map(|text| utc_time(text.trim()).ok_or_else(invalid)).transpose();
    let range = TimeRange { start: bound("start")?, end: bound("end")? };
    match (range.start, range.end) {
        (None, None) => Err(invalid()),
        (Some(start), Some(end)) if start >= end => Err(invalid()),
        _ => Ok(range),
    }
}

fn text_match(element: &Element) -> Result<TextMatch, DavError> {
    if element.elements().next().is_some() {
        return Err(unsupported("dav_filter_unsupported"));
    }
    let value = element.text();
    if value.len() > MAX_TEXT_MATCH_BYTES {
        return Err(unsupported("dav_filter_too_large"));
    }
    let collation = match element.attr("collation").map(str::trim) {
        None | Some("i;ascii-casemap") => Collation::AsciiCasemap,
        Some("i;unicode-casemap") => Collation::UnicodeCasemap,
        Some("i;octet") => Collation::Octet,
        Some(_) => {
            return Err(DavError::Status {
                status: 403,
                precondition: Some(Precondition::caldav("supported-collation")),
                code: "dav_collation_unsupported",
            });
        }
    };
    let negate = match element.attr("negate-condition").map(str::trim) {
        None | Some("no") => false,
        Some("yes") => true,
        Some(_) => return Err(invalid()),
    };
    match element.attr("match-type").map(str::trim) {
        None | Some("contains") => Ok(TextMatch { value, collation, match_type: MatchType::Contains, negate }),
        Some(_) => Err(unsupported("dav_filter_unsupported")),
    }
}

/// Puts `value` in `slot`; a second one is 400.
fn once<T>(slot: &mut Option<T>, value: T) -> Result<(), DavError> {
    if slot.is_some() {
        return Err(invalid());
    }
    *slot = Some(value);
    Ok(())
}

fn param_filter(element: &Element) -> Result<ParamFilter, DavError> {
    let mut filter = ParamFilter { name: name_of(element)?, is_not_defined: false, text: None };
    for child in caldav_children(element)? {
        match child.name.local.as_str() {
            "is-not-defined" => filter.is_not_defined = true,
            "text-match" => once(&mut filter.text, text_match(child)?)?,
            _ => return Err(unsupported("dav_filter_unsupported")),
        }
    }
    if filter.is_not_defined && filter.text.is_some() {
        return Err(invalid());
    }
    Ok(filter)
}

fn prop_filter(element: &Element) -> Result<PropFilter, DavError> {
    let mut filter = PropFilter { name: name_of(element)?, is_not_defined: false, time_range: None, text: None, params: Vec::new() };
    for child in caldav_children(element)? {
        match child.name.local.as_str() {
            "is-not-defined" => filter.is_not_defined = true,
            "time-range" => once(&mut filter.time_range, time_range(child)?)?,
            "text-match" => once(&mut filter.text, text_match(child)?)?,
            "param-filter" => filter.params.push(param_filter(child)?),
            _ => return Err(unsupported("dav_filter_unsupported")),
        }
    }
    let conditions = filter.time_range.is_some() || filter.text.is_some() || !filter.params.is_empty();
    if (filter.is_not_defined && conditions) || (filter.time_range.is_some() && filter.text.is_some()) {
        return Err(invalid());
    }
    Ok(filter)
}

fn comp_filter(element: &Element) -> Result<CompFilter, DavError> {
    let mut filter = CompFilter { name: name_of(element)?, is_not_defined: false, time_range: None, props: Vec::new(), comps: Vec::new() };
    for child in caldav_children(element)? {
        match child.name.local.as_str() {
            "is-not-defined" => filter.is_not_defined = true,
            "time-range" => once(&mut filter.time_range, time_range(child)?)?,
            "prop-filter" => filter.props.push(prop_filter(child)?),
            "comp-filter" => filter.comps.push(comp_filter(child)?),
            _ => return Err(unsupported("dav_filter_unsupported")),
        }
    }
    if filter.is_not_defined && (filter.time_range.is_some() || !filter.props.is_empty() || !filter.comps.is_empty()) {
        return Err(invalid());
    }
    // RFC 4791 9.9 gives a time-range a meaning only on these components.
    if filter.time_range.is_some() && !matches!(filter.name.as_str(), "VEVENT" | "VTODO" | "VJOURNAL" | "VFREEBUSY" | "VALARM") {
        return Err(invalid());
    }
    Ok(filter)
}

/// The filter of the REPORT body `root`: its `C:filter` holds one `comp-filter` of VCALENDAR.
pub(crate) fn filter_of(root: &Element) -> Result<CompFilter, DavError> {
    let filter = root.elements().find(|child| child.name.ns == NS_CALDAV && child.name.local == "filter").ok_or_else(invalid)?;
    if count_below(filter, MAX_FILTER_ELEMENTS) > MAX_FILTER_ELEMENTS {
        return Err(unsupported("dav_filter_too_large"));
    }
    let children = caldav_children(filter)?;
    if children.iter().any(|child| child.name.local != "comp-filter") {
        return Err(unsupported("dav_filter_unsupported"));
    }
    let [only] = children.as_slice() else { return Err(invalid()) };
    let comp = comp_filter(only)?;
    if comp.name != "VCALENDAR" || comp.is_not_defined {
        return Err(invalid());
    }
    Ok(comp)
}

/// The filter and the `calendar-data` request of a `calendar-query` body (a body that asks no `calendar-data` gives the
/// default request).
///
/// # Errors
/// 403 `supported-filter` or `supported-collation`; 400 `valid-filter`; the refusals of `data_request_of` and of the
/// XML reader.
pub fn parse_filter(xml: &str, limits: XmlLimits) -> Result<(CompFilter, DataRequest), DavError> {
    let root = parse_raw(xml, limits)?;
    let filter = filter_of(&root)?;
    Ok((filter, data_request_of(&root)?.unwrap_or_default()))
}

/// The component at `id`.
fn component(ical: &ICalendar, id: u32) -> Option<&ICalendarComponent> {
    usize::try_from(id).ok().and_then(|at| ical.components.get(at))
}

/// True when `ical` matches `filter` (RFC 4791 9.7): the root component is tested against the filter; a `comp-filter`
/// holds when one component of its name below the component of the outer filter holds each condition (or, with
/// `is-not-defined`, when there is none). `times` answers each `time-range`.
#[must_use]
pub fn matches(ical: &ICalendar, filter: &CompFilter, times: &dyn Fn(Timed<'_>, &TimeRange) -> bool) -> bool {
    comp_matches(ical, &[0], filter, times)
}

fn comp_matches(ical: &ICalendar, ids: &[u32], filter: &CompFilter, times: &dyn Fn(Timed<'_>, &TimeRange) -> bool) -> bool {
    let mut named = ids
        .iter()
        .copied()
        .filter(|id| component(ical, *id).is_some_and(|found| found.component_type.as_str().eq_ignore_ascii_case(&filter.name)));
    if filter.is_not_defined {
        return named.next().is_none();
    }
    named.any(|id| {
        let Some(found) = component(ical, id) else { return false };
        filter.time_range.as_ref().is_none_or(|range| times(Timed::Component(id), range))
            && filter.props.iter().all(|prop| prop_matches(id, found, prop, times))
            && filter.comps.iter().all(|sub| comp_matches(ical, &found.component_ids, sub, times))
    })
}

fn prop_matches(id: u32, found: &ICalendarComponent, filter: &PropFilter, times: &dyn Fn(Timed<'_>, &TimeRange) -> bool) -> bool {
    let mut named = found.entries.iter().filter(|entry| entry.name.as_str().eq_ignore_ascii_case(&filter.name));
    if filter.is_not_defined {
        return named.next().is_none();
    }
    named.any(|entry| {
        filter.time_range.as_ref().is_none_or(|range| times(Timed::Property(id, entry), range))
            && filter.text.as_ref().is_none_or(|text| text_matches(text, &value_text(entry)))
            && filter.params.iter().all(|param| param_matches(entry, param))
    })
}

fn param_matches(entry: &ICalendarEntry, filter: &ParamFilter) -> bool {
    let mut named = entry.params.iter().filter(|param| param.name.as_str().eq_ignore_ascii_case(&filter.name));
    if filter.is_not_defined {
        return named.next().is_none();
    }
    named.any(|param| {
        let alone = ICalendarEntry { name: entry.name.clone(), params: vec![param.clone()], values: Vec::new() };
        filter.text.as_ref().is_none_or(|text| text_matches(text, &param_value(&written(&alone))))
    })
}

/// The content line of `entry` as the `calcard` writer gives it, unfolded and with no line end.
fn written(entry: &ICalendarEntry) -> String {
    let mut out = String::new();
    // A write into a `String` does not fail.
    let _ = entry.write_to(&mut out);
    out.replace("\r\n ", "").trim_end_matches(['\r', '\n']).to_string()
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

/// The value of the one parameter of the line `NAME;PARAM=value:`, without its quotes.
fn param_value(line: &str) -> String {
    let head = &line[..value_colon(line).unwrap_or(line.len())];
    let value = head.split_once(';').and_then(|(_, param)| param.split_once('=')).map_or("", |(_, value)| value);
    value.trim_matches('"').to_string()
}

/// The value of a property as text: the text values as they are (joined with `,`), else the value as written.
fn value_text(entry: &ICalendarEntry) -> String {
    let texts: Option<Vec<&str>> = entry.values.iter().map(ICalendarValue::as_text).collect();
    match texts {
        Some(texts) if !texts.is_empty() => texts.join(","),
        _ => {
            let line = written(entry);
            value_colon(&line).map_or_else(String::new, |at| line[at + 1..].to_string())
        }
    }
}

/// Upper case then lower case for each character (a case fold that also equals `ß` and `SS`).
fn unicode_fold(text: &str) -> String {
    text.chars().flat_map(char::to_uppercase).flat_map(char::to_lowercase).collect()
}

/// True when `value` matches the text of `text_match` in its collation and match type, or, when it is negated, does not.
#[must_use]
pub fn text_matches(text_match: &TextMatch, value: &str) -> bool {
    let (value, text) = match text_match.collation {
        Collation::Octet => (value.to_string(), text_match.value.clone()),
        Collation::AsciiCasemap => (value.to_ascii_lowercase(), text_match.value.to_ascii_lowercase()),
        Collation::UnicodeCasemap => (unicode_fold(value), unicode_fold(&text_match.value)),
    };
    let found = match text_match.match_type {
        MatchType::Contains => value.contains(&text),
        MatchType::Equals => value == text,
        MatchType::StartsWith => value.starts_with(&text),
        MatchType::EndsWith => value.ends_with(&text),
    };
    found != text_match.negate
}
