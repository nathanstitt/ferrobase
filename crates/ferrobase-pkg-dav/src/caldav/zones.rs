//! The zone of each TZID of a text (spec 14.5, ruling 5, gap G2). `dav` does not use the `TzResolver` of `calcard`,
//! which never reads the rules of a VTIMEZONE: a TZID resolves by its IANA name, then by `X-LIC-LOCATION`, then by the
//! fingerprint of its observances (the UTC offset at 48 samples, compared with each zone of `chrono_tz::TZ_VARIANTS` in
//! its order), else it is the fixed offset of its first STANDARD observance. The fingerprint is computed for each
//! text: no table is kept between calls (S25).

use std::collections::{BTreeMap, BTreeSet};

use calcard::common::PartialDateTime;
use calcard::common::timezone::Tz;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarFrequency, ICalendarPeriod, ICalendarProperty, ICalendarValue,
};
use chrono::{Datelike, FixedOffset, NaiveDate, NaiveDateTime, Offset, TimeDelta, TimeZone};

use super::series::local_starts;

/// The zone of each TZID of the text.
#[derive(Debug, Clone, Default)]
pub struct Zones {
    map: BTreeMap<String, Tz>,
}

impl Zones {
    /// The zone of `tzid`; `None` for a TZID that the text does not define and that names no known zone.
    #[must_use]
    pub fn of(&self, tzid: &str) -> Option<Tz> {
        self.map.get(tzid).copied()
    }

    /// Each TZID and its zone, in TZID order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, Tz)> {
        self.map.iter().map(|(tzid, zone)| (tzid.as_str(), *zone))
    }
}

/// The most observances of one VTIMEZONE that the fingerprint reads (ruling 5).
pub const MAX_OBSERVANCES: usize = 200;

/// The most starts of one observance rule in the sampled years; a rule with more is not read.
const MAX_ONSETS: usize = 1000;

/// The most characters of one TZID in the line `dav_tz_unmatched` (S19).
pub const UNMATCHED_TZID_CHARS: usize = 64;

/// The most TZIDs that the line `dav_tz_unmatched` names; its field `count` gives all.
const UNMATCHED_LISTED: usize = 16;

/// IANA by name, then X-LIC-LOCATION, then the fingerprint, then a fixed offset.
#[must_use]
pub fn resolve_zones(ical: &ICalendar) -> (Zones, Vec<String>) {
    resolve_zones_with(ical, MAX_OBSERVANCES)
}

/// [`resolve_zones`] with a limit of `max_observances` observances for each VTIMEZONE. Only the TZIDs that a property
/// of the text names are resolved: a VTIMEZONE that nothing uses costs no fingerprint. A TZID with no VTIMEZONE
/// resolves by its name only; an unknown one is not in the zones (spec 14.5: the PUT refuses it).
#[must_use]
pub fn resolve_zones_with(ical: &ICalendar, max_observances: usize) -> (Zones, Vec<String>) {
    let referenced = referenced_tzids(ical);
    let year = sample_year(ical);
    let mut map = BTreeMap::new();
    let mut unmatched = Vec::new();
    for component in ical.components.iter().filter(|component| component.component_type == ICalendarComponentType::VTimezone) {
        let Some(tzid) = text_of(component, &ICalendarProperty::Tzid) else { continue };
        if !referenced.contains(tzid) || map.contains_key(tzid) {
            continue;
        }
        match zone_of_vtimezone(ical, component, tzid, year, max_observances) {
            Ok(zone) => {
                map.insert(tzid.to_string(), zone);
            }
            Err(fixed) => {
                map.insert(tzid.to_string(), fixed);
                unmatched.push(tzid.to_string());
            }
        }
    }
    for tzid in referenced {
        if !map.contains_key(tzid)
            && let Ok(zone) = tzid.parse::<Tz>()
        {
            map.insert(tzid.to_string(), zone);
        }
    }
    (Zones { map }, unmatched)
}

/// The one `warn` line `dav_tz_unmatched` of a PUT (S19): nothing for an empty list. Each TZID is client text: it is
/// cleaned ([`clean_tzid`]), and the line names at most 16 of them.
pub fn warn_unmatched(unmatched: &[String]) {
    if unmatched.is_empty() {
        return;
    }
    let tzids: Vec<String> = unmatched.iter().take(UNMATCHED_LISTED).map(|tzid| clean_tzid(tzid)).collect();
    tracing::warn!(
        event = "dav_tz_unmatched",
        tzids = ?tzids,
        count = unmatched.len(),
        "a VTIMEZONE matches no known zone: its times use a fixed offset"
    );
}

/// A TZID as the line `dav_tz_unmatched` gives it (S19): no control character, at most 64 characters.
#[must_use]
pub fn clean_tzid(tzid: &str) -> String {
    tzid.chars().filter(|c| !c.is_control()).take(UNMATCHED_TZID_CHARS).collect()
}

/// The TZID of each property of a component that is not a zone definition.
fn referenced_tzids(ical: &ICalendar) -> BTreeSet<&str> {
    ical.components
        .iter()
        .filter(|component| {
            !matches!(
                component.component_type,
                ICalendarComponentType::VTimezone | ICalendarComponentType::Standard | ICalendarComponentType::Daylight
            )
        })
        .flat_map(|component| component.entries.iter().filter_map(|entry| entry.tz_id()))
        .collect()
}

/// The year of the earliest DTSTART (or DUE) of an event or a task: the fingerprint samples it and the next year.
/// With none, 2000: the text has no time that a zone changes.
fn sample_year(ical: &ICalendar) -> i32 {
    ical.components
        .iter()
        .filter(|component| component.component_type.is_event_or_todo())
        .flat_map(|component| {
            component.entries.iter().filter(|entry| matches!(entry.name, ICalendarProperty::Dtstart | ICalendarProperty::Due))
        })
        .filter_map(|entry| match entry.values.first() {
            Some(ICalendarValue::PartialDateTime(value)) => value.year.map(i32::from),
            _ => None,
        })
        .min()
        .unwrap_or(2000)
}

/// The first text value of the property `name`.
fn text_of<'a>(component: &'a ICalendarComponent, name: &ICalendarProperty) -> Option<&'a str> {
    component.property(name).and_then(|entry| entry.values.first()).and_then(ICalendarValue::as_text)
}

/// One STANDARD or DAYLIGHT observance.
struct Observance<'a> {
    standard: bool,
    component: &'a ICalendarComponent,
}

/// The zone of one VTIMEZONE: `Err` holds the fixed offset of a zone with no match.
fn zone_of_vtimezone(ical: &ICalendar, vtimezone: &ICalendarComponent, tzid: &str, year: i32, max_observances: usize) -> Result<Tz, Tz> {
    if let Ok(zone) = tzid.parse::<Tz>() {
        return Ok(zone);
    }
    let lic = vtimezone.entries.iter().find_map(|entry| match &entry.name {
        ICalendarProperty::Other(name) if name.eq_ignore_ascii_case("X-LIC-LOCATION") => {
            entry.values.first().and_then(ICalendarValue::as_text)
        }
        _ => None,
    });
    if let Some(zone) = lic.and_then(|lic| lic.strip_prefix("SystemV/").unwrap_or(lic).parse::<Tz>().ok()) {
        return Ok(zone);
    }
    let observances: Vec<Observance<'_>> = vtimezone
        .component_ids
        .iter()
        .filter_map(|id| ical.components.get(usize::try_from(*id).ok()?))
        .filter_map(|component| match component.component_type {
            ICalendarComponentType::Standard => Some(Observance { standard: true, component }),
            ICalendarComponentType::Daylight => Some(Observance { standard: false, component }),
            _ => None,
        })
        .collect();
    let fixed_offset = observances
        .iter()
        .find(|observance| observance.standard)
        .or(observances.first())
        .and_then(|observance| offset_of(observance.component, &ICalendarProperty::Tzoffsetto))
        .unwrap_or(0);
    let fixed = fixed_zone(fixed_offset).unwrap_or(Tz::UTC);
    if observances.is_empty() || observances.len() > max_observances {
        return Err(fixed);
    }
    let mut onsets = Vec::new();
    for observance in &observances {
        onsets.extend(onsets_of(observance.component, year).ok_or(fixed)?);
    }
    onsets.sort_unstable();
    let samples: Vec<NaiveDateTime> = (year..=year + 1)
        .flat_map(|year| (1..=12).flat_map(move |month| [1, 15].map(move |day| (year, month, day))))
        .filter_map(|(year, month, day)| NaiveDate::from_ymd_opt(year, month, day).and_then(|date| date.and_hms_opt(0, 0, 0)))
        .collect();
    let ours: Vec<i32> = samples.iter().map(|at| offset_at(&onsets, at.and_utc().timestamp())).collect();
    chrono_tz::TZ_VARIANTS
        .iter()
        .find(|zone| samples.iter().zip(&ours).all(|(at, offset)| zone.offset_from_utc_datetime(at).fix().local_minus_utc() == *offset))
        .map(|zone| Tz::Tz(*zone))
        .ok_or(fixed)
}

/// The zone of a fixed offset in seconds: UTC for 0 (`calcard` never holds a fixed offset of 0).
pub(crate) fn fixed_zone(seconds: i32) -> Option<Tz> {
    if seconds == 0 { Some(Tz::UTC) } else { FixedOffset::east_opt(seconds).map(Tz::Fixed) }
}

/// The UTC offset in seconds of the property `name` (TZOFFSETFROM, TZOFFSETTO).
fn offset_of(component: &ICalendarComponent, name: &ICalendarProperty) -> Option<i32> {
    let Some(ICalendarValue::PartialDateTime(offset)) = component.property(name).and_then(|entry| entry.values.first()) else {
        return None;
    };
    let seconds = i32::from(offset.tz_hour?) * 3600 + i32::from(offset.tz_minute.unwrap_or(0)) * 60;
    Some(if offset.tz_minus { -seconds } else { seconds })
}

/// A local date-time value with no zone.
fn local_of(value: &PartialDateTime) -> Option<NaiveDateTime> {
    if value.has_zone() {
        return None;
    }
    value.to_date_time().map(|value| value.date_time)
}

/// The onsets of one observance as (UTC seconds, offset after, offset before), up to the end of the sampled years;
/// `None` for an observance that the fingerprint cannot read (no DTSTART or offset, a rule that is not FREQ=YEARLY, a
/// rule with more than 1000 starts in the sampled years).
fn onsets_of(component: &ICalendarComponent, year: i32) -> Option<Vec<(i64, i32, i32)>> {
    let to = offset_of(component, &ICalendarProperty::Tzoffsetto)?;
    let from = offset_of(component, &ICalendarProperty::Tzoffsetfrom).unwrap_or(to);
    let Some(ICalendarValue::PartialDateTime(dtstart)) =
        component.property(&ICalendarProperty::Dtstart).and_then(|entry| entry.values.first())
    else {
        return None;
    };
    let dtstart = local_of(dtstart)?;
    let onset = |local: NaiveDateTime| ((local - TimeDelta::seconds(i64::from(from))).and_utc().timestamp(), to, from);
    let mut onsets = vec![onset(dtstart)];
    for entry in component.entries.iter().filter(|entry| entry.name == ICalendarProperty::Rrule) {
        let Some(ICalendarValue::RecurrenceRule(rule)) = entry.values.first() else { return None };
        if rule.freq != ICalendarFrequency::Yearly {
            return None;
        }
        // A yearly rule with no COUNT has the same starts in the sampled years from a later DTSTART of the same date
        // and time: the walk then reads only a few years. It starts two years before the samples, so that the last
        // onset before the first sample is in the walk (a DTSTART that the rule does not make is not a start).
        let start = match rule.count {
            None if dtstart.year() < year - 2 => dtstart.with_year(year - 2).unwrap_or(dtstart),
            _ => dtstart,
        };
        let walk_end = NaiveDate::from_ymd_opt(year + 2, 1, 1)?.and_hms_opt(0, 0, 0)?;
        let walk = local_starts(start, &rule.to_string(), &fixed_zone(from)?, walk_end, MAX_ONSETS).ok()?;
        if walk.cut {
            return None;
        }
        onsets.extend(walk.starts.into_iter().map(onset));
    }
    for entry in component.entries.iter().filter(|entry| entry.name == ICalendarProperty::Rdate) {
        for value in &entry.values {
            let local = match value {
                ICalendarValue::PartialDateTime(value) => local_of(value)?,
                ICalendarValue::Period(ICalendarPeriod::Range { start, .. } | ICalendarPeriod::Duration { start, .. }) => local_of(start)?,
                _ => return None,
            };
            onsets.push(onset(local));
        }
    }
    Some(onsets)
}

/// The offset at `at` (UTC seconds): the offset after the last onset at or before it (RFC 5545 3.6.5), else the offset
/// before the first onset.
fn offset_at(onsets: &[(i64, i32, i32)], at: i64) -> i32 {
    let position = onsets.partition_point(|(onset, _, _)| *onset <= at);
    match position.checked_sub(1).and_then(|last| onsets.get(last)) {
        Some((_, to, _)) => *to,
        None => onsets.first().map_or(0, |(_, _, from)| *from),
    }
}
