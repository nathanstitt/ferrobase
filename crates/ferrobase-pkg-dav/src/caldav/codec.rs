//! The iCalendar codec of a calendar object (spec 14.4, 14.5; rulings 9, 13, P8, P9; gap G3). The check of a PUT text:
//! the structure check ([`super::scan`]), the parse of `calcard` (never `.strict()`, fact C1), the root `VCALENDAR`, a
//! value of its own type for each time and rule property (G3: `calcard` keeps a value that it cannot read as text), the
//! preconditions of spec 14.4, the zones of the text (one `dav_tz_unmatched` line, S19) and the index.

use calcard::icalendar::{ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarProperty, ICalendarValue};
use calcard::{Entry, Parser};

use super::index::{IndexCtx, index_of};
use super::scan::scan;
use super::series::invalid_data;
use super::zones::{resolve_zones, warn_unmatched};
use crate::object::{CodecCtx, IndexValues, ObjectCodec, Parsed};
use crate::{DavError, Precondition};

/// The codec of `text/calendar` objects.
#[derive(Debug, Clone, Copy, Default)]
pub struct ICalCodec;

/// The first year that `min-date-time` permits (spec 14.1).
pub const MIN_YEAR: u16 = 1900;
/// The last year that `max-date-time` permits (spec 14.1).
pub const MAX_YEAR: u16 = 2100;

/// The properties whose value has a type of its own (G3): a value that `calcard` keeps as text did not parse.
const TYPED: [ICalendarProperty; 8] = [
    ICalendarProperty::Dtstart,
    ICalendarProperty::Dtend,
    ICalendarProperty::Due,
    ICalendarProperty::Duration,
    ICalendarProperty::RecurrenceId,
    ICalendarProperty::Rdate,
    ICalendarProperty::Exdate,
    ICalendarProperty::Rrule,
];

/// 400 `valid-calendar-object-resource`: more than one UID, a METHOD, components of two kinds, or no component.
fn bad_resource() -> DavError {
    DavError::Status { status: 400, precondition: Some(Precondition::caldav("valid-calendar-object-resource")), code: "dav_ical_resource" }
}

/// 403 `supported-calendar-component` (`dav_unsupported_component`).
fn unsupported() -> DavError {
    DavError::Status {
        status: 403,
        precondition: Some(Precondition::caldav("supported-calendar-component")),
        code: "dav_unsupported_component",
    }
}

/// 403 with the CalDAV precondition `local` and the code `code`.
fn forbidden(local: &'static str, code: &'static str) -> DavError {
    DavError::Status { status: 403, precondition: Some(Precondition::caldav(local)), code }
}

/// The name of a component kind.
fn kind_name(kind: &ICalendarComponentType) -> String {
    kind.as_str().to_ascii_uppercase()
}

/// The components directly below the root `VCALENDAR` that are not a `VTIMEZONE`: the components of the object.
fn items(ical: &ICalendar) -> Result<Vec<&ICalendarComponent>, DavError> {
    let root = ical.components.first().filter(|root| root.component_type == ICalendarComponentType::VCalendar).ok_or_else(invalid_data)?;
    let mut out = Vec::with_capacity(root.component_ids.len());
    for id in &root.component_ids {
        let component = usize::try_from(*id).ok().and_then(|at| ical.components.get(at)).ok_or_else(invalid_data)?;
        if component.component_type != ICalendarComponentType::VTimezone {
            out.push(component);
        }
    }
    Ok(out)
}

/// G3: each time and rule property of each component has a value of its own type.
fn typed_values(ical: &ICalendar) -> Result<(), DavError> {
    let text = ical
        .components
        .iter()
        .flat_map(|component| &component.entries)
        .filter(|entry| TYPED.contains(&entry.name))
        .any(|entry| entry.values.is_empty() || entry.values.iter().any(|value| matches!(value, ICalendarValue::Text(_))));
    if text { Err(invalid_data()) } else { Ok(()) }
}

/// The preconditions of spec 14.4 on the components of the object, in this order: a METHOD, no component, two kinds,
/// two UIDs (400 `valid-calendar-object-resource`); a kind that the entry does not serve, or VJOURNAL (403
/// `supported-calendar-component`); a DTSTART before [`MIN_YEAR`] or after [`MAX_YEAR`] (403 `min-date-time`,
/// `max-date-time`); a COUNT above `maxSeriesInstances` (403 `max-instances`).
fn preconditions(ical: &ICalendar, ctx: &CodecCtx) -> Result<(), DavError> {
    let root = ical.components.first().ok_or_else(invalid_data)?;
    if root.property(&ICalendarProperty::Method).is_some() {
        return Err(bad_resource());
    }
    let items = items(ical)?;
    let mut kinds: Vec<String> = items.iter().map(|item| kind_name(&item.component_type)).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let [kind] = kinds.as_slice() else { return Err(bad_resource()) };
    let mut uids: Vec<&str> = items.iter().filter_map(|item| item.uid()).collect();
    uids.sort_unstable();
    uids.dedup();
    if uids.len() > 1 {
        return Err(bad_resource());
    }
    // The registry shape holds `components` to VEVENT and VTODO, so a VJOURNAL is refused here too.
    if !ctx.components.iter().any(|served| served.eq_ignore_ascii_case(kind)) {
        return Err(unsupported());
    }
    for item in &items {
        if let Some(ICalendarValue::PartialDateTime(start)) =
            item.property(&ICalendarProperty::Dtstart).and_then(|entry| entry.values.first())
        {
            match start.year {
                Some(year) if year < MIN_YEAR => return Err(forbidden("min-date-time", "dav_min_date_time")),
                Some(year) if year > MAX_YEAR => return Err(forbidden("max-date-time", "dav_max_date_time")),
                _ => {}
            }
        }
        let count = match item.property(&ICalendarProperty::Rrule).and_then(|entry| entry.values.first()) {
            Some(ICalendarValue::RecurrenceRule(rule)) => rule.count,
            _ => None,
        };
        if count.is_some_and(|count| !usize::try_from(count).is_ok_and(|count| count <= ctx.max_series_instances)) {
            return Err(forbidden("max-instances", "dav_max_instances"));
        }
    }
    Ok(())
}

impl ObjectCodec for ICalCodec {
    fn content_type(&self) -> &'static str {
        "text/calendar"
    }

    fn extension(&self) -> &'static str {
        "ics"
    }

    fn check(&self, text: &str, ctx: &CodecCtx) -> Result<(Parsed, IndexValues, String), DavError> {
        scan(text)?;
        let Entry::ICalendar(ical) = Parser::new(text).entry() else { return Err(invalid_data()) };
        typed_values(&ical)?;
        preconditions(&ical, ctx)?;
        let (zones, unmatched) = resolve_zones(&ical);
        warn_unmatched(&unmatched);
        let index = indexed(&ical, &zones, ctx)?;
        Ok((Parsed::ICal(ical), index.values, index.uid))
    }

    fn index(&self, text: &str, ctx: &CodecCtx) -> Result<IndexValues, DavError> {
        // A stored text can come from the web app, which does not check it (S15).
        scan(text)?;
        let Entry::ICalendar(ical) = Parser::new(text).entry() else { return Err(invalid_data()) };
        let (zones, _) = resolve_zones(&ical);
        Ok(indexed(&ical, &zones, ctx)?.values)
    }

    fn build(&self, values: &IndexValues, ctx: &CodecCtx) -> String {
        super::build::build(values, ctx)
    }

    fn merge(&self, raw: &str, stored: &IndexValues, current: &IndexValues, ctx: &CodecCtx) -> Result<String, DavError> {
        super::merge::merge(raw, stored, current, ctx)
    }
}

/// The index of `ical` with its zones `zones` in `ctx`, and the `warn` line `dav_series_walk_cut` with the entry and the
/// row of `ctx` when the walk of a series stopped at `maxSeriesInstances` (ruling 13).
fn indexed(ical: &ICalendar, zones: &super::zones::Zones, ctx: &CodecCtx) -> Result<super::index::CalIndex, DavError> {
    let index = index_of(ical, zones, &IndexCtx { calendar_tz: ctx.calendar_tz, max_series_instances: ctx.max_series_instances })?;
    if index.walk_cut {
        let (entry, row) = &ctx.subject;
        tracing::warn!(
            event = "dav_series_walk_cut",
            entry = %entry,
            row = %row,
            walk = ctx.max_series_instances,
            "a series has more instances than maxSeriesInstances: its recurrenceEnd is a bound"
        );
    }
    Ok(index)
}
