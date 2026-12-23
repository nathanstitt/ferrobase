//! The zone of each TZID of a text (spec 14.5, ruling 5, gap G2). `dav` does not use the `TzResolver` of `calcard`,
//! which never reads the rules of a VTIMEZONE: a TZID resolves by its IANA name, then by `X-LIC-LOCATION`, then by the
//! fingerprint of its observances (the UTC offset at 48 samples, compared with each zone of `chrono_tz::TZ_VARIANTS`),
//! else it is the fixed offset of its first STANDARD observance. Of the zones with the same offsets, a zone that the
//! TZID or `X-LIC-LOCATION` names comes first, then a canonical zone (not a link), then the first in `TZ_VARIANTS`. The
//! fingerprint is computed for each text: no table is kept between calls (S25). Its cost is bounded for each text: at
//! most 32 VTIMEZONEs are fingerprinted, and all of their rule walks together make at most 100,000 onsets.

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

/// The most VTIMEZONEs of one text that the fingerprint reads; the rest are their fixed offsets.
pub const MAX_CUSTOM_ZONES: usize = 32;

/// The most onsets that the rule walks of the fingerprints of one text make together; past it, a zone is its fixed
/// offset.
pub const ONSET_BUDGET: usize = 100_000;

/// The bounds of the zone reader for one text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZoneLimits {
    /// The most observances of one VTIMEZONE.
    pub max_observances: usize,
    /// The most VTIMEZONEs that the fingerprint reads.
    pub max_custom_zones: usize,
    /// The most onsets of all the fingerprints.
    pub onset_budget: usize,
}

impl ZoneLimits {
    /// [`MAX_OBSERVANCES`], [`MAX_CUSTOM_ZONES`], [`ONSET_BUDGET`].
    pub const DEFAULT: ZoneLimits =
        ZoneLimits { max_observances: MAX_OBSERVANCES, max_custom_zones: MAX_CUSTOM_ZONES, onset_budget: ONSET_BUDGET };
}

/// IANA by name, then X-LIC-LOCATION, then the fingerprint, then a fixed offset. A PUT calls it once and gives the
/// zones to `index_of` and the unmatched TZIDs to [`warn_unmatched`].
#[must_use]
pub fn resolve_zones(ical: &ICalendar) -> (Zones, Vec<String>) {
    resolve_zones_with(ical, &ZoneLimits::DEFAULT)
}

/// [`resolve_zones`] with the bounds `limits`. Only the TZIDs that a property of the text names are resolved: a
/// VTIMEZONE that nothing uses costs no fingerprint. A TZID with no VTIMEZONE resolves by its name only; an unknown one
/// is not in the zones (spec 14.5: the PUT refuses it).
#[must_use]
pub fn resolve_zones_with(ical: &ICalendar, limits: &ZoneLimits) -> (Zones, Vec<String>) {
    let referenced = referenced_tzids(ical);
    let year = sample_year(ical);
    let mut map = BTreeMap::new();
    let mut unmatched = Vec::new();
    let mut fingerprints = 0;
    let mut budget = limits.onset_budget;
    for component in ical.components.iter().filter(|component| component.component_type == ICalendarComponentType::VTimezone) {
        let Some(tzid) = text_of(component, &ICalendarProperty::Tzid) else { continue };
        if !referenced.contains(tzid) || map.contains_key(tzid) {
            continue;
        }
        let lic = lic_location(component);
        if let Some(zone) = named_zone(tzid, lic) {
            map.insert(tzid.to_string(), zone);
            continue;
        }
        let observances = observances_of(ical, component);
        // A spent budget stops all later fingerprints of the text.
        let result = if fingerprints < limits.max_custom_zones && budget > 0 {
            fingerprints += 1;
            let reading = Reading { names: [Some(tzid), lic], year, max_observances: limits.max_observances };
            fingerprint(&observances, &reading, &mut budget)
        } else {
            Err(fixed_of(&observances))
        };
        match result {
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

/// The text of the property X-LIC-LOCATION of a VTIMEZONE.
fn lic_location(vtimezone: &ICalendarComponent) -> Option<&str> {
    vtimezone.entries.iter().find_map(|entry| match &entry.name {
        ICalendarProperty::Other(name) if name.eq_ignore_ascii_case("X-LIC-LOCATION") => {
            entry.values.first().and_then(ICalendarValue::as_text)
        }
        _ => None,
    })
}

/// The zone that the TZID or X-LIC-LOCATION names.
fn named_zone(tzid: &str, lic: Option<&str>) -> Option<Tz> {
    tzid.parse::<Tz>().ok().or_else(|| lic.and_then(|lic| lic.strip_prefix("SystemV/").unwrap_or(lic).parse::<Tz>().ok()))
}

/// The STANDARD and DAYLIGHT observances of a VTIMEZONE.
fn observances_of<'a>(ical: &'a ICalendar, vtimezone: &ICalendarComponent) -> Vec<Observance<'a>> {
    vtimezone
        .component_ids
        .iter()
        .filter_map(|id| ical.components.get(usize::try_from(*id).ok()?))
        .filter_map(|component| match component.component_type {
            ICalendarComponentType::Standard => Some(Observance { standard: true, component }),
            ICalendarComponentType::Daylight => Some(Observance { standard: false, component }),
            _ => None,
        })
        .collect()
}

/// The fixed zone of a VTIMEZONE with no match: the TZOFFSETTO of its first STANDARD observance (else of its first
/// observance, else UTC).
fn fixed_of(observances: &[Observance<'_>]) -> Tz {
    let offset = observances
        .iter()
        .find(|observance| observance.standard)
        .or(observances.first())
        .and_then(|observance| offset_of(observance.component, &ICalendarProperty::Tzoffsetto))
        .unwrap_or(0);
    fixed_zone(offset).unwrap_or(Tz::UTC)
}

/// What the fingerprint of one VTIMEZONE reads beyond its observances.
struct Reading<'a> {
    /// The TZID and X-LIC-LOCATION: a zone that they name wins a tie.
    names: [Option<&'a str>; 2],
    year: i32,
    max_observances: usize,
}

/// The zone of a VTIMEZONE by the fingerprint of its observances: `Err` holds its fixed offset when it has no match,
/// too many observances, a rule that the fingerprint cannot read, or more onsets than `budget` has left.
fn fingerprint(observances: &[Observance<'_>], reading: &Reading<'_>, budget: &mut usize) -> Result<Tz, Tz> {
    let fixed = fixed_of(observances);
    if observances.is_empty() || observances.len() > reading.max_observances {
        return Err(fixed);
    }
    let mut onsets = Vec::new();
    for observance in observances {
        onsets.extend(onsets_of(observance.component, reading.year, budget).ok_or(fixed)?);
    }
    onsets.sort_unstable();
    let year = reading.year;
    let samples: Vec<NaiveDateTime> = (year..=year + 1)
        .flat_map(|year| (1..=12).flat_map(move |month| [1, 15].map(move |day| (year, month, day))))
        .filter_map(|(year, month, day)| NaiveDate::from_ymd_opt(year, month, day).and_then(|date| date.and_hms_opt(0, 0, 0)))
        .collect();
    let ours: Vec<i32> = samples.iter().map(|at| offset_at(&onsets, at.and_utc().timestamp())).collect();
    let names: Vec<String> = reading.names.iter().flatten().map(|name| name.to_lowercase()).collect();
    chrono_tz::TZ_VARIANTS
        .iter()
        .enumerate()
        .filter(|(_, zone)| {
            samples.iter().zip(&ours).all(|(at, offset)| zone.offset_from_utc_datetime(at).fix().local_minus_utc() == *offset)
        })
        .min_by_key(|(at, zone)| (!is_named(zone.name(), &names), LINKS.contains(&zone.name()), *at))
        .map(|(_, zone)| Tz::Tz(*zone))
        .ok_or(fixed)
}

/// True when one of `names` (in lower case) holds the zone name, or the last part of it after `/`.
fn is_named(zone: &str, names: &[String]) -> bool {
    let zone = zone.to_lowercase();
    let last = zone.rsplit('/').next().unwrap_or(&zone);
    names.iter().any(|name| name.contains(&zone) || name.contains(last))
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
/// rule with more than 1000 starts in the sampled years, or more onsets than `budget` has left). Each start and each
/// RDATE onset takes one from `budget`; a cut or failed walk takes all that it may have expanded.
fn onsets_of(component: &ICalendarComponent, year: i32, budget: &mut usize) -> Option<Vec<(i64, i32, i32)>> {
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
        // The walk reads at most 1000 starts and never more than the budget has left; a cut walk (past either) gives the
        // fixed offset. A cut or failed walk costs all it may have expanded (`limit + 1`), so a text of failing rules
        // still uses up the budget.
        let limit = MAX_ONSETS.min(*budget);
        let walk = match local_starts(start, &rule.to_string(), &fixed_zone(from)?, walk_end, limit) {
            Ok(walk) if !walk.cut => walk,
            _ => {
                *budget = budget.saturating_sub(limit + 1);
                return None;
            }
        };
        *budget = budget.saturating_sub(walk.starts.len());
        onsets.extend(walk.starts.into_iter().map(onset));
    }
    for entry in component.entries.iter().filter(|entry| entry.name == ICalendarProperty::Rdate) {
        for value in &entry.values {
            *budget = budget.checked_sub(1)?;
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

/// The names of `chrono_tz` that are links of the tz database (its `Link` lines, tzdata of `chrono-tz` 0.10.4), in
/// byte order. `chrono_tz` does not tell a link from a canonical zone, so the fingerprint tie rule keeps this list. A
/// test pins it to that version of `chrono-tz`.
pub const LINKS: &[&str] = &[
    "Africa/Accra",
    "Africa/Addis_Ababa",
    "Africa/Asmara",
    "Africa/Asmera",
    "Africa/Bamako",
    "Africa/Bangui",
    "Africa/Banjul",
    "Africa/Blantyre",
    "Africa/Brazzaville",
    "Africa/Bujumbura",
    "Africa/Conakry",
    "Africa/Dakar",
    "Africa/Dar_es_Salaam",
    "Africa/Djibouti",
    "Africa/Douala",
    "Africa/Freetown",
    "Africa/Gaborone",
    "Africa/Harare",
    "Africa/Kampala",
    "Africa/Kigali",
    "Africa/Kinshasa",
    "Africa/Libreville",
    "Africa/Lome",
    "Africa/Luanda",
    "Africa/Lubumbashi",
    "Africa/Lusaka",
    "Africa/Malabo",
    "Africa/Maseru",
    "Africa/Mbabane",
    "Africa/Mogadishu",
    "Africa/Niamey",
    "Africa/Nouakchott",
    "Africa/Ouagadougou",
    "Africa/Porto-Novo",
    "Africa/Timbuktu",
    "America/Anguilla",
    "America/Antigua",
    "America/Argentina/ComodRivadavia",
    "America/Aruba",
    "America/Atikokan",
    "America/Atka",
    "America/Blanc-Sablon",
    "America/Buenos_Aires",
    "America/Catamarca",
    "America/Cayman",
    "America/Coral_Harbour",
    "America/Cordoba",
    "America/Creston",
    "America/Curacao",
    "America/Dominica",
    "America/Ensenada",
    "America/Fort_Wayne",
    "America/Godthab",
    "America/Grenada",
    "America/Guadeloupe",
    "America/Indianapolis",
    "America/Jujuy",
    "America/Knox_IN",
    "America/Kralendijk",
    "America/Louisville",
    "America/Lower_Princes",
    "America/Marigot",
    "America/Mendoza",
    "America/Montreal",
    "America/Montserrat",
    "America/Nassau",
    "America/Nipigon",
    "America/Pangnirtung",
    "America/Port_of_Spain",
    "America/Porto_Acre",
    "America/Rainy_River",
    "America/Rosario",
    "America/Santa_Isabel",
    "America/Shiprock",
    "America/St_Barthelemy",
    "America/St_Kitts",
    "America/St_Lucia",
    "America/St_Thomas",
    "America/St_Vincent",
    "America/Thunder_Bay",
    "America/Tortola",
    "America/Virgin",
    "America/Yellowknife",
    "Antarctica/DumontDUrville",
    "Antarctica/McMurdo",
    "Antarctica/South_Pole",
    "Antarctica/Syowa",
    "Arctic/Longyearbyen",
    "Asia/Aden",
    "Asia/Ashkhabad",
    "Asia/Bahrain",
    "Asia/Brunei",
    "Asia/Calcutta",
    "Asia/Choibalsan",
    "Asia/Chongqing",
    "Asia/Chungking",
    "Asia/Dacca",
    "Asia/Harbin",
    "Asia/Istanbul",
    "Asia/Kashgar",
    "Asia/Katmandu",
    "Asia/Kuala_Lumpur",
    "Asia/Kuwait",
    "Asia/Macao",
    "Asia/Muscat",
    "Asia/Phnom_Penh",
    "Asia/Rangoon",
    "Asia/Saigon",
    "Asia/Tel_Aviv",
    "Asia/Thimbu",
    "Asia/Ujung_Pandang",
    "Asia/Ulan_Bator",
    "Asia/Vientiane",
    "Atlantic/Faeroe",
    "Atlantic/Jan_Mayen",
    "Atlantic/Reykjavik",
    "Atlantic/St_Helena",
    "Australia/ACT",
    "Australia/Canberra",
    "Australia/Currie",
    "Australia/LHI",
    "Australia/NSW",
    "Australia/North",
    "Australia/Queensland",
    "Australia/South",
    "Australia/Tasmania",
    "Australia/Victoria",
    "Australia/West",
    "Australia/Yancowinna",
    "Brazil/Acre",
    "Brazil/DeNoronha",
    "Brazil/East",
    "Brazil/West",
    "CET",
    "CST6CDT",
    "Canada/Atlantic",
    "Canada/Central",
    "Canada/Eastern",
    "Canada/Mountain",
    "Canada/Newfoundland",
    "Canada/Pacific",
    "Canada/Saskatchewan",
    "Canada/Yukon",
    "Chile/Continental",
    "Chile/EasterIsland",
    "Cuba",
    "EET",
    "EST",
    "EST5EDT",
    "Egypt",
    "Eire",
    "Etc/GMT+0",
    "Etc/GMT-0",
    "Etc/GMT0",
    "Etc/Greenwich",
    "Etc/UCT",
    "Etc/Universal",
    "Etc/Zulu",
    "Europe/Amsterdam",
    "Europe/Belfast",
    "Europe/Bratislava",
    "Europe/Busingen",
    "Europe/Copenhagen",
    "Europe/Guernsey",
    "Europe/Isle_of_Man",
    "Europe/Jersey",
    "Europe/Kiev",
    "Europe/Ljubljana",
    "Europe/Luxembourg",
    "Europe/Mariehamn",
    "Europe/Monaco",
    "Europe/Nicosia",
    "Europe/Oslo",
    "Europe/Podgorica",
    "Europe/San_Marino",
    "Europe/Sarajevo",
    "Europe/Skopje",
    "Europe/Stockholm",
    "Europe/Tiraspol",
    "Europe/Uzhgorod",
    "Europe/Vaduz",
    "Europe/Vatican",
    "Europe/Zagreb",
    "Europe/Zaporozhye",
    "GB",
    "GB-Eire",
    "GMT",
    "GMT+0",
    "GMT-0",
    "GMT0",
    "Greenwich",
    "HST",
    "Hongkong",
    "Iceland",
    "Indian/Antananarivo",
    "Indian/Christmas",
    "Indian/Cocos",
    "Indian/Comoro",
    "Indian/Kerguelen",
    "Indian/Mahe",
    "Indian/Mayotte",
    "Indian/Reunion",
    "Iran",
    "Israel",
    "Jamaica",
    "Japan",
    "Kwajalein",
    "Libya",
    "MET",
    "MST",
    "MST7MDT",
    "Mexico/BajaNorte",
    "Mexico/BajaSur",
    "Mexico/General",
    "NZ",
    "NZ-CHAT",
    "Navajo",
    "PRC",
    "PST8PDT",
    "Pacific/Chuuk",
    "Pacific/Enderbury",
    "Pacific/Funafuti",
    "Pacific/Johnston",
    "Pacific/Majuro",
    "Pacific/Midway",
    "Pacific/Pohnpei",
    "Pacific/Ponape",
    "Pacific/Saipan",
    "Pacific/Samoa",
    "Pacific/Truk",
    "Pacific/Wake",
    "Pacific/Wallis",
    "Pacific/Yap",
    "Poland",
    "Portugal",
    "ROC",
    "ROK",
    "Singapore",
    "Turkey",
    "UCT",
    "US/Alaska",
    "US/Aleutian",
    "US/Arizona",
    "US/Central",
    "US/East-Indiana",
    "US/Eastern",
    "US/Hawaii",
    "US/Indiana-Starke",
    "US/Michigan",
    "US/Mountain",
    "US/Pacific",
    "US/Samoa",
    "UTC",
    "Universal",
    "W-SU",
    "WET",
    "Zulu",
];
