//! The `calendar-data` of a REPORT answer (RFC 4791 9.6; ruling 15).
//!
//! With no option, the text is the text that GET answers, byte for byte. A `comp`/`prop` selection, `expand` or
//! `limit-recurrence-set` gives a text that the `calcard` writer makes from the parsed text: the ETag of the answer
//! stays the ETag of the GET text (RFC 4791 9.6: the ETag names the resource).
//!
//! A `comp` with no `prop` element and no `allprop` keeps each property; a `comp` with no `comp` element and no
//! `allcomp` keeps each component below it (RFC 4791 7.8.1 asks for a VTIMEZONE in this form and gets all of it).

use std::fmt::Write as _;

use calcard::icalendar::{ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarEntry, ICalendarProperty};
use chrono::DateTime;

use super::expand::{Expanded, Instance, Window};
use super::filter::utc_time;
use crate::error::{DavError, Precondition};
use crate::xml::XmlLimits;
use crate::xml::names::{NS_CALDAV, NS_DAV};
use crate::xml::read::{Element, parse_raw};

/// A `prop` of a `comp` selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropSelect {
    /// The property name, upper case.
    pub name: String,
    /// True for `novalue="yes"`.
    pub novalue: bool,
}

/// A `comp` selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompSelect {
    /// The component name, upper case.
    pub name: String,
    /// True for `allprop`, or for no `prop` element.
    pub all_props: bool,
    /// The `prop` elements.
    pub props: Vec<PropSelect>,
    /// True for `allcomp`, or for no `comp` element.
    pub all_comps: bool,
    /// The `comp` elements.
    pub comps: Vec<CompSelect>,
}

/// The options of a `calendar-data` request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataRequest {
    /// The `comp` selection.
    pub comps: Option<CompSelect>,
    /// The window of `expand`.
    pub expand: Option<Window>,
    /// The window of `limit-recurrence-set`.
    pub limit_recurrence_set: Option<Window>,
}

/// 400 for a `calendar-data` element that RFC 4791 9.6 does not permit.
fn invalid() -> DavError {
    DavError::Status { status: 400, precondition: None, code: "dav_calendar_data_invalid" }
}

/// The upper-case `name` attribute of `element`.
fn name_of(element: &Element) -> Result<String, DavError> {
    match element.attr("name").map(str::trim) {
        Some(name) if !name.is_empty() => Ok(name.to_ascii_uppercase()),
        _ => Err(invalid()),
    }
}

/// The window of `expand` or `limit-recurrence-set`: both bounds, in UTC, the start before the end.
fn window(element: &Element) -> Result<Window, DavError> {
    let bound = |name: &str| element.attr(name).and_then(|text| utc_time(text.trim())).ok_or_else(invalid);
    let (start, end) = (bound("start")?, bound("end")?);
    if start >= end {
        return Err(invalid());
    }
    Ok(Window { start, end })
}

fn comp_select(element: &Element) -> Result<CompSelect, DavError> {
    let mut select = CompSelect { name: name_of(element)?, all_props: false, props: Vec::new(), all_comps: false, comps: Vec::new() };
    for child in element.elements().filter(|child| child.name.ns == NS_CALDAV) {
        match child.name.local.as_str() {
            "allprop" => select.all_props = true,
            "allcomp" => select.all_comps = true,
            "prop" => {
                let novalue = match child.attr("novalue").map(str::trim) {
                    None | Some("no") => false,
                    Some("yes") => true,
                    Some(_) => return Err(invalid()),
                };
                select.props.push(PropSelect { name: name_of(child)?, novalue });
            }
            "comp" => select.comps.push(comp_select(child)?),
            _ => {}
        }
    }
    select.all_props |= select.props.is_empty();
    select.all_comps |= select.comps.is_empty();
    Ok(select)
}

/// The request of one `calendar-data` element.
fn data_request(element: &Element) -> Result<DataRequest, DavError> {
    let content_type = element.attr("content-type").map(str::trim);
    let version = element.attr("version").map(str::trim);
    if !content_type.is_none_or(|kind| kind.eq_ignore_ascii_case("text/calendar")) || !version.is_none_or(|version| version == "2.0") {
        return Err(DavError::Status {
            status: 403,
            precondition: Some(Precondition::caldav("supported-calendar-data")),
            code: "dav_calendar_data_unsupported",
        });
    }
    let mut request = DataRequest::default();
    for child in element.elements().filter(|child| child.name.ns == NS_CALDAV) {
        match child.name.local.as_str() {
            "comp" if request.comps.is_none() => request.comps = Some(comp_select(child)?),
            "expand" if request.expand.is_none() => request.expand = Some(window(child)?),
            "limit-recurrence-set" if request.limit_recurrence_set.is_none() => request.limit_recurrence_set = Some(window(child)?),
            "comp" | "expand" | "limit-recurrence-set" => return Err(invalid()),
            // `limit-freebusy-set` is of VFREEBUSY, which `dav` does not store; another element is an extension.
            _ => {}
        }
    }
    if request.expand.is_some() && request.limit_recurrence_set.is_some() {
        return Err(invalid());
    }
    if request.comps.as_ref().is_some_and(|comps| comps.name != "VCALENDAR") {
        return Err(invalid());
    }
    Ok(request)
}

/// The `calendar-data` request of the REPORT body `root` (in its `DAV:prop`); `None` when the body asks no
/// `calendar-data`.
///
/// # Errors
/// 403 `supported-calendar-data`; 400 for a bad time, a second `expand`, both `expand` and `limit-recurrence-set`.
pub(crate) fn data_request_of(root: &Element) -> Result<Option<DataRequest>, DavError> {
    let prop = root.elements().find(|child| child.name.ns == NS_DAV && child.name.local == "prop");
    let data = prop.and_then(|prop| prop.elements().find(|child| child.name.ns == NS_CALDAV && child.name.local == "calendar-data"));
    data.map(data_request).transpose()
}

/// The `calendar-data` element of a REPORT body alone (`comp`, `prop`, `expand`, `limit-recurrence-set`); a body that
/// asks no `calendar-data` gives the default request.
///
/// # Errors
/// 403 `supported-calendar-data`; 400 for a bad time; the refusals of the XML reader.
pub fn parse_data_request(xml: &str, limits: XmlLimits) -> Result<DataRequest, DavError> {
    let root = parse_raw(xml, limits)?;
    Ok(data_request_of(&root)?.unwrap_or_default())
}

/// The component at `id`.
fn component(ical: &ICalendar, id: u32) -> Option<&ICalendarComponent> {
    usize::try_from(id).ok().and_then(|at| ical.components.get(at))
}

/// Whether `select` keeps `entry`: `None` for no; `Some(true)` with no value (`novalue`).
fn kept_prop(select: Option<&CompSelect>, entry: &ICalendarEntry) -> Option<bool> {
    match select {
        None => Some(false),
        Some(select) if select.all_props => Some(false),
        Some(select) => select.props.iter().find(|prop| entry.name.as_str().eq_ignore_ascii_case(&prop.name)).map(|prop| prop.novalue),
    }
}

/// Whether `select` keeps a child component `child`: `None` for no; else the selection of the child (`None`: all of it).
fn kept_comp<'a>(select: Option<&'a CompSelect>, child: &ICalendarComponent) -> Option<Option<&'a CompSelect>> {
    match select {
        None => Some(None),
        Some(select) => match select.comps.iter().find(|comp| child.component_type.as_str().eq_ignore_ascii_case(&comp.name)) {
            Some(comp) => Some(Some(comp)),
            None if select.all_comps => Some(None),
            None => None,
        },
    }
}

/// Writes `entry`, with no value when `novalue`.
fn write_entry(out: &mut String, entry: &ICalendarEntry, novalue: bool) {
    if novalue {
        let empty = ICalendarEntry { name: entry.name.clone(), params: entry.params.clone(), values: Vec::new() };
        // A write into a `String` does not fail.
        let _ = empty.write_to(out);
    } else {
        let _ = entry.write_to(out);
    }
}

/// Writes the component `id` with the properties and the components that `select` keeps.
fn write_comp(out: &mut String, ical: &ICalendar, id: u32, select: Option<&CompSelect>) {
    let Some(found) = component(ical, id) else { return };
    let name = found.component_type.as_str();
    let _ = write!(out, "BEGIN:{name}\r\n");
    for entry in &found.entries {
        if let Some(novalue) = kept_prop(select, entry) {
            write_entry(out, entry, novalue);
        }
    }
    write_children(out, ical, found, select);
    let _ = write!(out, "END:{name}\r\n");
}

fn write_children(out: &mut String, ical: &ICalendar, found: &ICalendarComponent, select: Option<&CompSelect>) {
    for child_id in &found.component_ids {
        let Some(child) = component(ical, *child_id) else { continue };
        if let Some(child_select) = kept_comp(select, child) {
            write_comp(out, ical, *child_id, child_select);
        }
    }
}

/// A time in UTC (`YYYYMMDDTHHMMSSZ`), or a date (`YYYYMMDD`) for an all-day instance.
fn time_text(ms: i64, date: bool) -> String {
    let Some(at) = DateTime::from_timestamp_millis(ms) else { return String::new() };
    if date { at.format("%Y%m%d").to_string() } else { at.format("%Y%m%dT%H%M%SZ").to_string() }
}

/// Writes a time property of an expanded instance.
fn write_time(out: &mut String, name: &str, ms: i64, date: bool) {
    let value = if date { ";VALUE=DATE" } else { "" };
    let _ = write!(out, "{name}{value}:{}\r\n", time_text(ms, date));
}

/// Writes one instance of an expansion (RFC 4791 9.6.5): its component with DTSTART, DTEND or DUE and RECURRENCE-ID in
/// UTC, with no RRULE, RDATE or EXDATE.
fn write_instance(out: &mut String, ical: &ICalendar, instance: &Instance, select: Option<&CompSelect>) {
    let Some(found) = component(ical, instance.comp) else { return };
    let name = found.component_type.as_str();
    let _ = write!(out, "BEGIN:{name}\r\n");
    let has_rid = found.property(&ICalendarProperty::RecurrenceId).is_some();
    for entry in &found.entries {
        let Some(novalue) = kept_prop(select, entry) else { continue };
        match entry.name {
            ICalendarProperty::Dtstart => {
                write_time(out, "DTSTART", instance.start, instance.all_day);
                if let (false, Some(rid)) = (has_rid, instance.recurrence_id) {
                    write_time(out, "RECURRENCE-ID", rid, instance.all_day);
                }
            }
            ICalendarProperty::Dtend => write_time(out, "DTEND", instance.end, instance.all_day),
            ICalendarProperty::Due => write_time(out, "DUE", instance.end, instance.all_day),
            ICalendarProperty::RecurrenceId => {
                if let Some(rid) = instance.recurrence_id {
                    write_time(out, "RECURRENCE-ID", rid, instance.all_day);
                }
            }
            ICalendarProperty::Rrule | ICalendarProperty::Rdate | ICalendarProperty::Exdate => {}
            _ => write_entry(out, entry, novalue),
        }
    }
    write_children(out, ical, found, select);
    let _ = write!(out, "END:{name}\r\n");
}

/// True for a VEVENT or a VTODO.
fn is_item(found: &ICalendarComponent) -> bool {
    matches!(found.component_type, ICalendarComponentType::VEvent | ICalendarComponentType::VTodo)
}

/// The text of `calendar-data` for `raw` (the text that GET answers) and its parse `ical` (RFC 4791 9.6). `expanded`
/// holds the instances in the window of `expand` or `limit-recurrence-set`.
///
/// - No option: `raw`.
/// - `expand`: each instance as its own component in UTC; no VTIMEZONE (all times are UTC).
/// - `limit-recurrence-set`: the master and the overrides that have an instance in the window.
/// - A `comp` selection keeps the named parts.
#[must_use]
pub fn render(raw: &str, ical: &ICalendar, request: &DataRequest, expanded: Option<&Expanded>) -> String {
    if request.comps.is_none() && request.expand.is_none() && request.limit_recurrence_set.is_none() {
        return raw.to_string();
    }
    let select = request.comps.as_ref();
    let Some(root) = ical.components.first() else { return String::new() };
    let mut out = String::from("BEGIN:VCALENDAR\r\n");
    for entry in &root.entries {
        if let Some(novalue) = kept_prop(select, entry) {
            write_entry(&mut out, entry, novalue);
        }
    }
    let empty = Vec::new();
    let instances = expanded.map_or(&empty, |expanded| &expanded.instances);
    for child_id in &root.component_ids {
        let Some(child) = component(ical, *child_id) else { continue };
        let Some(child_select) = kept_comp(select, child) else { continue };
        if request.expand.is_some() && (is_item(child) || child.component_type == ICalendarComponentType::VTimezone) {
            continue;
        }
        if request.limit_recurrence_set.is_some()
            && is_item(child)
            && child.property(&ICalendarProperty::RecurrenceId).is_some()
            && !instances.iter().any(|instance| instance.comp == *child_id)
        {
            continue;
        }
        write_comp(&mut out, ical, *child_id, child_select);
    }
    if request.expand.is_some() {
        for instance in instances {
            let Some(found) = component(ical, instance.comp) else { continue };
            if let Some(instance_select) = kept_comp(select, found) {
                write_instance(&mut out, ical, instance, instance_select);
            }
        }
    }
    out.push_str("END:VCALENDAR\r\n");
    out
}
