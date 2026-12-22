//! The walk of one RRULE in local time (rulings P1, P5; gaps G1, G7, G9). `calcard` lists the local dates of the RRULE
//! only; `dav` bounds the walk and puts UNTIL in the zone of DTSTART first.

use calcard::common::PartialDateTime;
use calcard::common::timezone::Tz;
use calcard::icalendar::{ICalendarComponentType, ICalendarProperty, ICalendarValue};
use calcard::{Entry, Parser};
use chrono::{Datelike, LocalResult, NaiveDateTime, NaiveTime, Offset, TimeDelta, TimeZone, Timelike};

use crate::{DavError, Precondition};

/// The local starts of one walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalStarts {
    /// The local starts, in order, at most `walk` of them.
    pub starts: Vec<NaiveDateTime>,
    /// True when the RRULE has more than `walk` starts up to the walk end.
    pub cut: bool,
}

/// 400 `valid-calendar-data`: a text that `dav` cannot read.
pub(crate) fn invalid_data() -> DavError {
    DavError::Status { status: 400, precondition: Some(Precondition::caldav("valid-calendar-data")), code: "dav_ical_invalid" }
}

/// The local starts of one RRULE from its DTSTART (floating local time) to `walk_end` (local), at most `walk` of them.
/// UNTIL is first put in the zone of DTSTART (a DATE UNTIL is 23:59:59 of that day), then cut to `walk_end`.
/// It gives `calcard` one VEVENT with a floating DTSTART and that RRULE, and calls `expand_dates(Tz::Floating, walk + 1)`.
///
/// # Errors
///
/// 400 `valid-calendar-data` when the RRULE does not parse or does not validate.
pub fn local_starts(
    dtstart: NaiveDateTime,
    rrule: &str,
    until_zone: &Tz,
    walk_end: NaiveDateTime,
    walk: usize,
) -> Result<LocalStarts, DavError> {
    // The RRULE goes into a text line: a line end in it would add a property.
    if rrule.chars().any(char::is_control) {
        return Err(invalid_data());
    }
    let text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Ferrobase//DAV walk//EN\r\nBEGIN:VEVENT\r\nUID:walk\r\nDTSTART:{}\r\nRRULE:{rrule}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        dtstart.format("%Y%m%dT%H%M%S")
    );
    // The rule can be a web value: the structure check bounds its numbers (S15).
    super::scan::scan(&text)?;
    let Entry::ICalendar(mut ical) = Parser::new(&text).entry() else {
        return Err(invalid_data());
    };
    let event =
        ical.components.iter_mut().find(|component| component.component_type == ICalendarComponentType::VEvent).ok_or_else(invalid_data)?;
    let entry = event.property_mut(&ICalendarProperty::Rrule).ok_or_else(invalid_data)?;
    let Some(ICalendarValue::RecurrenceRule(rule)) = entry.values.first_mut() else {
        return Err(invalid_data());
    };
    let end = match &rule.until {
        Some(until) => local_until(until, until_zone)?.min(walk_end),
        None => walk_end,
    };
    if end < dtstart {
        return Ok(LocalStarts { starts: Vec::new(), cut: false });
    }
    rule.until = Some(floating(end)?);
    let expand = ical.expand_dates(Tz::Floating, walk.saturating_add(1));
    if !expand.errors.is_empty() {
        return Err(invalid_data());
    }
    let mut starts: Vec<NaiveDateTime> = expand.events.iter().map(|event| event.start.naive_local()).collect();
    starts.sort_unstable();
    let cut = starts.len() > walk;
    starts.truncate(walk);
    Ok(LocalStarts { starts, cut })
}

/// The one form of an RRULE (controller ruling): `calcard` parses it and writes it again (FREQ, UNTIL, COUNT, INTERVAL,
/// then the BY parts), so two texts of the same rule compare equal. `None` for a rule that does not parse. The mark
/// (ruling 6) and each compare of a stored `rrule` use it.
#[must_use]
pub fn normalize_rrule(rrule: &str) -> Option<String> {
    // The RRULE goes into a text line: a line end in it would add a property.
    if rrule.chars().any(char::is_control) {
        return None;
    }
    let text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Ferrobase//DAV rule//EN\r\nBEGIN:VEVENT\r\nUID:rule\r\nDTSTART:20000101T000000\r\nRRULE:{rrule}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    // The rule can be a web value: the structure check bounds its numbers (S15).
    super::scan::scan(&text).ok()?;
    let Entry::ICalendar(ical) = Parser::new(&text).entry() else { return None };
    ical.components.iter().find_map(|component| match component.property(&ICalendarProperty::Rrule)?.values.first()? {
        ICalendarValue::RecurrenceRule(rule) => Some(rule.to_string()),
        _ => None,
    })
}

/// UNTIL as a local time of `zone`: a UTC (or offset) time is moved into the zone, a DATE is 23:59:59 of that day
/// (ruling P5), a floating time stays.
pub(crate) fn local_until(until: &PartialDateTime, zone: &Tz) -> Result<NaiveDateTime, DavError> {
    let value = until.to_date_time().ok_or_else(invalid_data)?;
    if !until.has_time() {
        let end_of_day = NaiveTime::from_hms_opt(23, 59, 59).ok_or_else(invalid_data)?;
        return Ok(value.date_time.date().and_time(end_of_day));
    }
    match value.offset {
        Some(offset) => {
            let utc = value.date_time - TimeDelta::seconds(i64::from(offset.local_minus_utc()));
            Ok(match zone {
                Tz::Floating => utc,
                zone => zone.from_utc_datetime(&utc).naive_local(),
            })
        }
        None => Ok(value.date_time),
    }
}

/// A floating date-time value of `calcard`.
fn floating(local: NaiveDateTime) -> Result<PartialDateTime, DavError> {
    let small = |value: u32| u8::try_from(value).map_err(|_| invalid_data());
    Ok(PartialDateTime {
        year: Some(u16::try_from(local.year()).map_err(|_| invalid_data())?),
        month: Some(small(local.month())?),
        day: Some(small(local.day())?),
        hour: Some(small(local.hour())?),
        minute: Some(small(local.minute())?),
        second: Some(small(local.second())?),
        ..PartialDateTime::default()
    })
}

/// A local time in `zone` as ms UTC: in an overlap the first instant; in a gap the offset before the gap.
#[must_use]
pub fn to_instant(local: NaiveDateTime, zone: &Tz) -> i64 {
    match zone.from_local_datetime(&local) {
        LocalResult::Single(at) => at.timestamp_millis(),
        LocalResult::Ambiguous(first, second) => first.min(second).timestamp_millis(),
        LocalResult::None => {
            // The gap: the offset of the day before is the offset before the gap (one change in a day at most).
            let before = zone
                .offset_from_local_datetime(&(local - TimeDelta::days(1)))
                .earliest()
                .map_or(0, |offset| offset.fix().local_minus_utc());
            (local - TimeDelta::seconds(i64::from(before))).and_utc().timestamp_millis()
        }
    }
}
