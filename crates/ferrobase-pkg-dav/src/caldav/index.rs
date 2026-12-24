//! The index of a calendar object (spec 14.5, 14.6, 16.5; spec ruling 16; rulings P1, P5). `dav` applies EXDATE, RDATE
//! and the overrides itself, by RECURRENCE-ID only (not SEQUENCE, gap G8); EXDATE and the overrides apply to RDATEs and
//! to an event with no RRULE too (G11); a value after a THISANDFUTURE override is compared before its shift (G12); a
//! DATE-TIME event with no DTEND and no DURATION ends at its start (G10). An absent value is `null` in the index, as the
//! seed of the example stores it.

use std::collections::{BTreeMap, BTreeSet};

use calcard::common::PartialDateTime;
use calcard::common::timezone::Tz;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarDuration, ICalendarParameterName, ICalendarPeriod, ICalendarProperty,
    ICalendarRecurrenceRule, ICalendarValue,
};
use chrono::{NaiveDate, NaiveDateTime, TimeDelta};
use serde_json::{Value, json};

use super::series::{invalid_data, local_starts, local_until, to_instant};
use super::zones::{Zones, fixed_zone};
use crate::DavError;
use crate::object::IndexValues;

/// The most characters of a text value of the index (`summary`, `description`, …).
pub const TEXT_CHARS: usize = 4000;

/// One day in ms.
const DAY_MS: i64 = 86_400_000;

/// What the index of a text depends on beyond the text.
#[derive(Debug, Clone, Copy)]
pub struct IndexCtx {
    /// The `timezone` column of the calendar: the zone of a floating time. `None`: UTC.
    pub calendar_tz: Option<chrono_tz::Tz>,
    /// `maxSeriesInstances`: the most starts that the walk of a series with an end reads.
    pub max_series_instances: usize,
}

/// The index of one text.
#[derive(Debug, Clone, PartialEq)]
pub struct CalIndex {
    /// The values, by the spec's key.
    pub values: IndexValues,
    /// `VEVENT` or `VTODO`.
    pub component: String,
    /// The UID.
    pub uid: String,
    /// True when the walk of a series with an end reached `maxSeriesInstances`: `recurrenceEnd` is then a bound. The
    /// caller writes the `warn` line `dav_series_walk_cut` with the entry and the row id (ruling 13).
    pub walk_cut: bool,
}

/// One date or date-time value in its zone. A DATE is in UTC: an all-day event is indexed from 00:00 UTC.
#[derive(Debug, Clone, Copy)]
pub(super) struct When {
    local: NaiveDateTime,
    zone: Tz,
    /// True for a DATE value.
    pub(super) date: bool,
}

impl When {
    /// The value in ms UTC (ruling P5 for a local time in a DST gap or overlap).
    pub(super) fn instant(&self) -> i64 {
        if self.date { self.local.and_utc().timestamp_millis() } else { to_instant(self.local, &self.zone) }
    }

    /// The same zone and form at another local time.
    fn at(&self, local: NaiveDateTime) -> When {
        When { local, ..*self }
    }
}

/// The length of an instance: exact ms (DTEND, DUE), or a DURATION whose days are nominal (local) days.
#[derive(Debug, Clone, Copy)]
pub(super) enum Length {
    Exact(i64),
    Nominal { days: i64, ms: i64 },
}

impl Length {
    fn of(duration: &ICalendarDuration) -> Length {
        let sign = if duration.neg { -1 } else { 1 };
        let days = i64::from(duration.weeks) * 7 + i64::from(duration.days);
        let seconds = i64::from(duration.hours) * 3600 + i64::from(duration.minutes) * 60 + i64::from(duration.seconds);
        Length::Nominal { days: sign * days, ms: sign * seconds * 1000 }
    }

    /// The end of an instance that starts at `start`.
    pub(super) fn end(self, start: &When) -> i64 {
        match self {
            Length::Exact(ms) => start.instant() + ms,
            Length::Nominal { days, ms } => start.at(start.local + TimeDelta::days(days)).instant() + ms,
        }
    }
}

/// One override: its RECURRENCE-ID, its span and its range.
#[derive(Debug, Clone, Copy)]
pub(super) struct Override {
    /// The RECURRENCE-ID, in ms UTC.
    pub(super) rid: i64,
    /// The start, in ms UTC.
    pub(super) start: i64,
    /// The end, in ms UTC.
    pub(super) end: i64,
    /// True for `RANGE=THISANDFUTURE`.
    pub(super) this_and_future: bool,
}

/// The reader of the times of a text: its zones, and the zone of a floating time.
pub(super) struct Reader<'a> {
    pub(super) zones: &'a Zones,
    pub(super) floating: Tz,
}

impl Reader<'_> {
    fn when(&self, value: &PartialDateTime, tzid: Option<&str>) -> Result<When, DavError> {
        let parsed = value.to_date_time().ok_or_else(invalid_data)?;
        if !value.has_time() {
            return Ok(When { local: parsed.date_time, zone: Tz::UTC, date: true });
        }
        let zone = match (parsed.offset, tzid) {
            (Some(offset), _) => fixed_zone(offset.local_minus_utc()).ok_or_else(invalid_data)?,
            (None, Some(tzid)) => self.zones.of(tzid).ok_or_else(invalid_data)?,
            (None, None) => self.floating,
        };
        Ok(When { local: parsed.date_time, zone, date: false })
    }

    /// The first value of the property `name`, as a time.
    pub(super) fn prop(&self, component: &ICalendarComponent, name: &ICalendarProperty) -> Result<Option<When>, DavError> {
        let Some(entry) = component.property(name) else { return Ok(None) };
        match entry.values.first() {
            Some(ICalendarValue::PartialDateTime(value)) => self.when(value, entry.tz_id()).map(Some),
            _ => Err(invalid_data()),
        }
    }

    /// Each value of each property `name` (RDATE, EXDATE): its start, and its end for a PERIOD.
    fn list(&self, component: &ICalendarComponent, name: &ICalendarProperty) -> Result<Vec<(When, Option<i64>)>, DavError> {
        let mut out = Vec::new();
        for entry in component.entries.iter().filter(|entry| &entry.name == name) {
            for value in &entry.values {
                out.push(match value {
                    ICalendarValue::PartialDateTime(value) => (self.when(value, entry.tz_id())?, None),
                    ICalendarValue::Period(ICalendarPeriod::Range { start, end }) => {
                        (self.when(start, entry.tz_id())?, Some(self.when(end, entry.tz_id())?.instant()))
                    }
                    ICalendarValue::Period(ICalendarPeriod::Duration { start, duration }) => {
                        let start = self.when(start, entry.tz_id())?;
                        (start, Some(Length::of(duration).end(&start)))
                    }
                    _ => return Err(invalid_data()),
                });
            }
        }
        Ok(out)
    }

    /// The start and the length of a component (spec 14.6 for a VTODO). `None`: a VTODO with no DTSTART, DUE or
    /// CREATED.
    pub(super) fn base(&self, component: &ICalendarComponent, todo: bool) -> Result<Option<(When, Length)>, DavError> {
        let Some(start) = self.prop(component, &ICalendarProperty::Dtstart)? else {
            if !todo {
                return Err(invalid_data());
            }
            let start = match self.prop(component, &ICalendarProperty::Due)? {
                Some(due) => Some(due),
                None => self.prop(component, &ICalendarProperty::Created)?,
            };
            return Ok(start.map(|start| (start, Length::Exact(0))));
        };
        let end_property = if todo { ICalendarProperty::Due } else { ICalendarProperty::Dtend };
        let length = if let Some(end) = self.prop(component, &end_property)? {
            Length::Exact(end.instant() - start.instant())
        } else if let Some(ICalendarValue::Duration(duration)) =
            component.property(&ICalendarProperty::Duration).and_then(|entry| entry.values.first())
        {
            Length::of(duration)
        } else if start.date && !todo {
            Length::Exact(DAY_MS)
        } else {
            Length::Exact(0)
        };
        Ok(Some((start, length)))
    }

    /// The RECURRENCE-ID and the span of the override `component` (with the length of `master` when it has no start).
    pub(super) fn read_override(
        &self,
        component: &ICalendarComponent,
        todo: bool,
        master: Option<(When, Length)>,
    ) -> Result<Override, DavError> {
        let entry = component.property(&ICalendarProperty::RecurrenceId).ok_or_else(invalid_data)?;
        let rid = self.prop(component, &ICalendarProperty::RecurrenceId)?.ok_or_else(invalid_data)?;
        let this_and_future = entry.parameter(&ICalendarParameterName::Range).is_some();
        // A time of the override that does not read refuses the text, as one of the master does.
        let (start, end) = match self.base(component, todo)? {
            Some((start, length)) => (start.instant(), length.end(&start)),
            None => {
                let length = master.map_or(Length::Exact(0), |(_, length)| length);
                (rid.instant(), length.end(&rid))
            }
        };
        Ok(Override { rid: rid.instant(), start, end, this_and_future })
    }
}

/// The index of `ical` with its zones `zones` (`resolve_zones`, once for each PUT): the values of the master component
/// (the one with no RECURRENCE-ID; for a text of overrides only, the one with the earliest RECURRENCE-ID).
///
/// # Errors
///
/// 400 `valid-calendar-data` for a text with no VEVENT or VTODO, no UID, a time (of the master or of an override) that
/// does not parse, a TZID with no zone, or an RRULE that does not parse.
pub fn index_of(ical: &ICalendar, zones: &Zones, ctx: &IndexCtx) -> Result<CalIndex, DavError> {
    let reader = Reader { zones, floating: ctx.calendar_tz.map_or(Tz::UTC, Tz::Tz) };
    let items: Vec<&ICalendarComponent> = ical
        .components
        .iter()
        .filter(|component| matches!(component.component_type, ICalendarComponentType::VEvent | ICalendarComponentType::VTodo))
        .collect();
    let (masters, overridden): (Vec<&ICalendarComponent>, Vec<&ICalendarComponent>) =
        items.iter().partition(|component| !component.is_recurrence_override());
    let first = masters.first().or(items.first()).ok_or_else(invalid_data)?;
    let todo = first.component_type == ICalendarComponentType::VTodo;
    let master_base = match masters.first() {
        Some(master) => reader.base(master, todo)?,
        None => None,
    };
    let overrides = overridden.iter().map(|component| reader.read_override(component, todo, master_base)).collect::<Result<Vec<_>, _>>()?;
    let master = match masters.first() {
        Some(master) => *master,
        None => {
            let earliest = overrides.iter().enumerate().min_by_key(|(_, item)| item.rid).map_or(0, |(at, _)| at);
            *overridden.get(earliest).ok_or_else(invalid_data)?
        }
    };
    let uid = master.uid().ok_or_else(invalid_data)?.to_string();
    let component = if todo { "VTODO" } else { "VEVENT" };

    let rrule = match master.property(&ICalendarProperty::Rrule).and_then(|entry| entry.values.first()) {
        Some(ICalendarValue::RecurrenceRule(rule)) => Some(&**rule),
        Some(_) => return Err(invalid_data()),
        None => None,
    };
    let base = if masters.is_empty() { reader.base(master, todo)? } else { master_base };
    let (start, end, recurrence_end, walk_cut) = match (masters.is_empty(), base) {
        (false, Some(base)) => {
            let series = Series { reader: &reader, master, base, overrides: &overrides, max: ctx.max_series_instances };
            series.span(rrule)?
        }
        (_, base) => {
            // No master: the overrides are the instances. A VTODO with no time has 0 (the columns are required).
            let own = base.map_or((0, 0), |(start, length)| (start.instant(), length.end(&start)));
            let first = overrides.iter().min_by_key(|item| item.start).map_or(own, |item| (item.start, item.end));
            let last = overrides.iter().map(|item| item.end).max();
            (first.0, first.1, last, false)
        }
    };

    let mut values: BTreeMap<&'static str, Value> = BTreeMap::new();
    values.insert("uid", json!(uid));
    values.insert("component", json!(component));
    values.insert("summary", text(master, &ICalendarProperty::Summary));
    values.insert("description", text(master, &ICalendarProperty::Description));
    values.insert("location", text(master, &ICalendarProperty::Location));
    values.insert("status", text(master, &ICalendarProperty::Status));
    values.insert("transp", text(master, &ICalendarProperty::Transp));
    values.insert("organizer", organizer(master));
    values.insert("start", json!(start));
    values.insert("end", json!(end));
    values.insert("allDay", json!(base.is_some_and(|(start, _)| start.date)));
    let tz = master.property(&ICalendarProperty::Dtstart).and_then(|entry| entry.tz_id());
    values.insert("tz", tz.map_or(Value::Null, |tz| json!(cut(tz))));
    values.insert("rrule", rrule.map_or(Value::Null, |rule| json!(rule.to_string())));
    values.insert("recurrenceEnd", recurrence_end.map_or(Value::Null, |at| json!(at)));
    let due = if todo { reader.prop(master, &ICalendarProperty::Due)? } else { None };
    values.insert("due", due.map_or(Value::Null, |due| json!(due.instant())));
    Ok(CalIndex { values: IndexValues(values), component: component.to_string(), uid, walk_cut })
}

/// For each VEVENT and VTODO of `ical`, in the order of the text: the instant of its RECURRENCE-ID, or `None` for a
/// component with none (the merge of ruling 7 drops the overrides that a new RRULE no longer makes).
///
/// # Errors
/// 400 `valid-calendar-data` for a RECURRENCE-ID that does not parse or names a zone that the text has not.
pub(crate) fn recurrence_ids(ical: &ICalendar, zones: &Zones, calendar_tz: Option<chrono_tz::Tz>) -> Result<Vec<Option<i64>>, DavError> {
    let reader = Reader { zones, floating: calendar_tz.map_or(Tz::UTC, Tz::Tz) };
    ical.components
        .iter()
        .filter(|component| matches!(component.component_type, ICalendarComponentType::VEvent | ICalendarComponentType::VTodo))
        .map(|component| Ok(reader.prop(component, &ICalendarProperty::RecurrenceId)?.map(|when| when.instant())))
        .collect()
}

/// The instances of a master with its overrides.
pub(super) struct Series<'a> {
    pub(super) reader: &'a Reader<'a>,
    pub(super) master: &'a ICalendarComponent,
    pub(super) base: (When, Length),
    pub(super) overrides: &'a [Override],
    pub(super) max: usize,
}

/// One instance of the master (its DTSTART, an RRULE start or an RDATE) that no EXDATE and no override takes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Occurrence {
    /// The value of its RECURRENCE-ID: the start before a THISANDFUTURE shift, in ms UTC.
    pub(super) rid: i64,
    /// The start, in ms UTC.
    pub(super) start: i64,
    /// The end, in ms UTC.
    pub(super) end: i64,
    /// The THISANDFUTURE override that moved it: an index in `Series::overrides`.
    pub(super) moved_by: Option<usize>,
}

/// The instances of one walk of the master.
#[derive(Debug, Clone)]
pub(super) struct Occurrences {
    /// The instances, in no fixed order.
    pub(super) list: Vec<Occurrence>,
    /// True when the RRULE has more starts than the walk read up to the walk end.
    pub(super) cut: bool,
    /// The starts that the walk read, the one past the walk limit included (ruling 13).
    pub(super) steps: usize,
}

impl Series<'_> {
    /// The instances of the master from DTSTART to `walk_end` (a local time in the zone of DTSTART), with at most
    /// `walk` RRULE starts, then the RDATEs. EXDATE and the overrides take their instance by RECURRENCE-ID only (G8),
    /// also for an RDATE and for a master with no RRULE (G11); they match the value before a THISANDFUTURE shift (G12).
    pub(super) fn occurrences(
        &self,
        rrule: Option<&ICalendarRecurrenceRule>,
        walk_end: NaiveDateTime,
        walk: usize,
    ) -> Result<Occurrences, DavError> {
        let (start, length) = self.base;
        let exdates: BTreeSet<i64> =
            self.reader.list(self.master, &ICalendarProperty::Exdate)?.iter().map(|(when, _)| when.instant()).collect();
        let rdates = self.reader.list(self.master, &ICalendarProperty::Rdate)?;
        let replaced: BTreeSet<i64> = self.overrides.iter().map(|item| item.rid).collect();
        let mut futures: Vec<(usize, &Override)> = self.overrides.iter().enumerate().filter(|(_, item)| item.this_and_future).collect();
        futures.sort_by_key(|(_, item)| item.rid);

        let mut originals: Vec<(i64, i64)> = Vec::new();
        let (mut cut, mut steps) = (false, 0);
        match rrule {
            Some(rule) => {
                let starts = local_starts(start.local, &rule.to_string(), &start.zone, walk_end, walk)?;
                cut = starts.cut;
                steps = starts.starts.len() + usize::from(starts.cut);
                for local in starts.starts {
                    let when = start.at(local);
                    originals.push((when.instant(), length.end(&when)));
                }
            }
            None => originals.push((start.instant(), length.end(&start))),
        }
        for (when, end) in &rdates {
            originals.push((when.instant(), end.unwrap_or_else(|| length.end(when))));
        }
        let list = originals
            .into_iter()
            .filter(|(at, _)| !exdates.contains(at) && !replaced.contains(at))
            .map(|(at, end)| match futures.iter().rev().find(|(_, item)| item.rid < at) {
                Some((index, item)) => {
                    let shifted = at + (item.start - item.rid);
                    Occurrence { rid: at, start: shifted, end: shifted + (item.end - item.start), moved_by: Some(*index) }
                }
                None => Occurrence { rid: at, start: at, end, moved_by: None },
            })
            .collect();
        Ok(Occurrences { list, cut, steps })
    }

    /// `start` and `end` of the first instance, `recurrenceEnd`, and true when the walk of a series with an end was cut.
    fn span(&self, rrule: Option<&ICalendarRecurrenceRule>) -> Result<(i64, i64, Option<i64>, bool), DavError> {
        let (start, length) = self.base;
        let has_end = rrule.is_some_and(|rule| rule.until.is_some() || rule.count.is_some());
        // A series with no end needs only its first instance that no EXDATE or override takes.
        let walk = if has_end {
            self.max
        } else {
            let exdates =
                self.master.entries.iter().filter(|entry| entry.name == ICalendarProperty::Exdate).map(|entry| entry.values.len());
            self.max.min(exdates.sum::<usize>() + self.overrides.len() + 1)
        };
        let walk_end = NaiveDate::from_ymd_opt(2100, 12, 31).and_then(|day| day.and_hms_opt(23, 59, 59)).ok_or_else(invalid_data)?;
        let walked = self.occurrences(rrule, walk_end, walk)?;
        // The end of a series with an end whose walk is cut: for UNTIL, UNTIL in the zone of DTSTART plus the instance
        // length (a bound, not the last instance); for COUNT, none (`null`, as a series with no end).
        let cut_end: Option<Option<i64>> = match rrule {
            Some(rule) if walked.cut && has_end => Some(match &rule.until {
                Some(until) => Some(length.end(&start.at(local_until(until, &start.zone)?))),
                None => None,
            }),
            _ => None,
        };
        let has_rdates = self.master.entries.iter().any(|entry| entry.name == ICalendarProperty::Rdate && !entry.values.is_empty());
        let instances: Vec<(i64, i64)> = walked.list.iter().map(|item| (item.start, item.end)).collect();
        let candidates = || instances.iter().copied().chain(self.overrides.iter().map(|item| (item.start, item.end)));
        let first = candidates().min_by_key(|(at, _)| *at).unwrap_or((start.instant(), length.end(&start)));
        let recurring = rrule.is_some() || has_rdates || !self.overrides.is_empty();
        let recurrence_end = match cut_end {
            _ if !recurring || (rrule.is_some() && !has_end) => None,
            Some(None) => None,
            Some(Some(bound)) => candidates().map(|(_, end)| end).chain(Some(bound)).max(),
            None => candidates().map(|(_, end)| end).max(),
        };
        Ok((first.0, first.1, recurrence_end, cut_end.is_some()))
    }
}

/// A text cut to [`TEXT_CHARS`] characters at a character boundary.
fn cut(value: &str) -> String {
    value.chars().take(TEXT_CHARS).collect()
}

/// The first text value of the property `name`, cut; `null` for none.
fn text(component: &ICalendarComponent, name: &ICalendarProperty) -> Value {
    component
        .property(name)
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_text)
        .map_or(Value::Null, |value| json!(cut(value)))
}

/// The email of a `mailto:` ORGANIZER, in lower case; `null` for another URI or none.
fn organizer(component: &ICalendarComponent) -> Value {
    let address = component
        .property(&ICalendarProperty::Organizer)
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_text)
        .and_then(|value| value.split_once(':'))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("mailto"))
        .map(|(_, address)| address.trim().to_lowercase());
    address.filter(|address| !address.is_empty()).map_or(Value::Null, |address| json!(cut(&address)))
}
