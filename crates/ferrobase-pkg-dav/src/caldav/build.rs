//! The text that `dav` builds from the index of a row that the web app made (spec 16.2; ruling 8; S11). The form is
//! fixed, so the same values give the same bytes and the same ETag: `VCALENDAR` with `VERSION`, `PRODID`, `CALSCALE`, a
//! `VTIMEZONE` for a known zone, and one `VEVENT` or `VTODO` with `UID`, `DTSTAMP`, `DTSTART`, `DTEND` or `DUE`,
//! `RRULE`, `SUMMARY`, `DESCRIPTION`, `LOCATION`, `STATUS`, `TRANSP` and `ORGANIZER`, each when it has a value. `DTSTAMP`
//! is the `objects.modified` value, else `start`: never the clock (ruling 18).
//!
//! Each web value is escaped ([`escape_text`]); `rrule`, `tz`, `status`, `transp` and `organizer` are parsed first, and a
//! value that does not parse is left out (S11). The merge of [`super::merge`] uses the same parsers and time forms.

use calcard::common::timezone::Tz;
use calcard::icalendar::{ICalendar, ICalendarComponent, ICalendarComponentType};
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};
use serde_json::Value;

use super::series::normalize_rrule;
use crate::object::build::{escape_text, fold, param_value};
use crate::object::{CodecCtx, IndexValues};

/// The `PRODID` of a built text.
pub const PRODID: &str = "-//Ferrobase//DAV 1//EN";

/// The years of zone rules after the start of a series with no end (ruling 8).
const OPEN_SERIES_YEARS: i32 = 30;

/// The form of a time property.
#[derive(Debug, Clone)]
pub(crate) enum Form {
    /// `VALUE=DATE`: the UTC date of the time (an all-day value is indexed from 00:00 UTC).
    Date,
    /// A UTC time.
    Utc,
    /// A local time of a zone, with its `TZID`.
    Zone {
        /// The `TZID` parameter value, quoted when it must be.
        tzid: String,
        /// The zone.
        zone: Tz,
    },
}

impl Form {
    /// The zone of the local times of this form: UTC for a date and a UTC time.
    pub(crate) fn zone(&self) -> Tz {
        match self {
            Form::Zone { zone, .. } => *zone,
            Form::Date | Form::Utc => Tz::UTC,
        }
    }

    /// The zone form of `tzid` and `zone`; the UTC form for a `tzid` that a parameter cannot hold.
    pub(crate) fn in_zone(tzid: &str, zone: Tz) -> Form {
        param_value(tzid).map_or(Form::Utc, |tzid| Form::Zone { tzid, zone })
    }
}

/// The content line `name` of the time `ms` in `form`; `None` for a time out of range.
pub(crate) fn time_line(name: &str, ms: i64, form: &Form) -> Option<String> {
    let utc = DateTime::<Utc>::from_timestamp_millis(ms)?.naive_utc();
    Some(match form {
        Form::Date => format!("{name};VALUE=DATE:{}", utc.format("%Y%m%d")),
        Form::Utc => format!("{name}:{}", utc.format("%Y%m%dT%H%M%SZ")),
        Form::Zone { tzid, zone } => {
            let local = zone.from_utc_datetime(&utc).naive_local();
            format!("{name};TZID={tzid}:{}", local.format("%Y%m%dT%H%M%S"))
        }
    })
}

/// The `STATUS` value of `value` for a VEVENT or (`todo`) a VTODO (RFC 5545 section 3.8.1.11); `None` for another text.
pub(crate) fn status_of(value: &str, todo: bool) -> Option<&'static str> {
    let event: &[&'static str] = &["TENTATIVE", "CONFIRMED", "CANCELLED"];
    let task: &[&'static str] = &["NEEDS-ACTION", "COMPLETED", "IN-PROCESS", "CANCELLED"];
    let upper = value.to_ascii_uppercase();
    (if todo { task } else { event }).iter().copied().find(|known| *known == upper)
}

/// The `TRANSP` value of `value` (RFC 5545 section 3.8.2.7); `None` for another text.
pub(crate) fn transp_of(value: &str) -> Option<&'static str> {
    let upper = value.to_ascii_uppercase();
    ["OPAQUE", "TRANSPARENT"].into_iter().find(|known| *known == upper)
}

/// The `mailto:` URI of the email `value` in lower case; `None` for a text that is not one plain address (no space, no
/// control character, no character of a URI or a content line that an address does not need).
pub(crate) fn organizer_of(value: &str) -> Option<String> {
    let (local, domain) = value.split_once('@')?;
    let allowed = |c: char| c.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_`{|}~-".contains(c);
    let fine = !local.is_empty() && !domain.is_empty() && local.chars().all(allowed) && domain.chars().all(allowed);
    fine.then(|| format!("mailto:{}", value.to_ascii_lowercase()))
}

/// The IANA zone named `value`; `None` for another text.
pub(crate) fn zone_named(value: &str) -> Option<chrono_tz::Tz> {
    value.parse().ok()
}

/// The year of the UTC time `ms`.
fn year_of(ms: i64) -> Option<i32> {
    DateTime::<Utc>::from_timestamp_millis(ms).map(|at| at.year())
}

/// 1 January of `year` at 00:00 UTC, in seconds.
fn new_year(year: i32) -> Option<i64> {
    Some(NaiveDate::from_ymd_opt(year, 1, 1)?.and_hms_opt(0, 0, 0)?.and_utc().timestamp())
}

/// The bounds in seconds of the rules of a VTIMEZONE (ruling 8): 1 January of the year before `start`, and 1 January two
/// years after `last` (the end of the last instance), or [`OPEN_SERIES_YEARS`] after `start` for a series with no end
/// (`last` is `None`).
pub(crate) fn zone_bounds(start: i64, last: Option<i64>) -> Option<(i64, i64)> {
    let first = year_of(start)?;
    let to = match last {
        Some(last) => year_of(last)?.checked_add(2)?,
        None => first.checked_add(OPEN_SERIES_YEARS)?,
    };
    Some((new_year(first.checked_sub(1)?)?, new_year(to)?))
}

/// The VTIMEZONE component of `zone` with the rules from `from` to `to` (seconds), from `chrono-tz` through calcard's
/// `add_timezone` (never `add_missing_timezones`, which reads the clock): its lines with CRLF.
pub(crate) fn vtimezone(zone: chrono_tz::Tz, from: i64, to: i64) -> Option<String> {
    let mut ical = ICalendar { components: vec![ICalendarComponent::new(ICalendarComponentType::VCalendar)] };
    ical.add_timezone(zone.name(), from, to)?;
    let text = ical.to_string();
    let begin = text.find("BEGIN:VTIMEZONE\r\n")?;
    let end = text.find("END:VTIMEZONE\r\n")? + "END:VTIMEZONE\r\n".len();
    text.get(begin..end).map(str::to_string)
}

/// Each line of `lines` folded onto `out`; `lines` is empty after.
fn flush(lines: &mut Vec<String>, out: &mut String) {
    for line in lines.drain(..) {
        out.push_str(&fold(&line));
    }
}

/// The text built from `values` in `ctx` (ruling 8).
#[must_use]
pub fn build(values: &IndexValues, ctx: &CodecCtx) -> String {
    let text = |key: &str| values.0.get(key).and_then(Value::as_str).filter(|value| !value.is_empty());
    let int = |key: &str| values.0.get(key).and_then(Value::as_i64);
    let todo = text("component") == Some("VTODO");
    let kind = if todo { "VTODO" } else { "VEVENT" };
    let all_day = values.0.get("allDay").and_then(Value::as_bool).unwrap_or(false);
    let zone = if all_day { None } else { text("tz").and_then(zone_named) };
    let start = int("start").unwrap_or(0);
    let (end, due) = (int("end"), int("due"));
    let rrule = text("rrule").and_then(normalize_rrule);
    let form = match zone {
        Some(zone) => Form::in_zone(zone.name(), Tz::Tz(zone)),
        None if all_day => Form::Date,
        None => Form::Utc,
    };

    let mut lines: Vec<String> =
        vec!["BEGIN:VCALENDAR".into(), "VERSION:2.0".into(), format!("PRODID:{PRODID}"), "CALSCALE:GREGORIAN".into()];
    let mut out = String::new();
    flush(&mut lines, &mut out);
    let last = match (int("recurrenceEnd"), &rrule) {
        (Some(last), _) => Some(last),
        (None, Some(_)) => None,
        (None, None) => Some(end.unwrap_or(start).max(start)),
    };
    if let Some(block) = zone.zip(zone_bounds(start, last)).and_then(|(zone, (from, to))| vtimezone(zone, from, to)) {
        out.push_str(&block);
    }
    lines.push(format!("BEGIN:{kind}"));
    // A row with no UID gets its row id (final review B, minor 1): an empty UID sent back would be stored, and each other
    // row with an empty UID would then be a UID conflict. The row id keeps the build fixed.
    lines.push(format!("UID:{}", escape_text(text("uid").unwrap_or(ctx.subject.1.as_str()))));
    lines.extend(time_line("DTSTAMP", ctx.modified.unwrap_or(start), &Form::Utc));
    if !todo || due != Some(start) {
        lines.extend(time_line("DTSTART", start, &form));
    }
    match (todo, end, due) {
        (false, Some(end), _) => lines.extend(time_line("DTEND", end, &form)),
        (true, _, Some(due)) => lines.extend(time_line("DUE", due, &form)),
        _ => {}
    }
    lines.extend(rrule.map(|rule| format!("RRULE:{rule}")));
    for (key, name) in [("summary", "SUMMARY"), ("description", "DESCRIPTION"), ("location", "LOCATION")] {
        lines.extend(text(key).map(|value| format!("{name}:{}", escape_text(value))));
    }
    lines.extend(text("status").and_then(|value| status_of(value, todo)).map(|value| format!("STATUS:{value}")));
    if !todo {
        lines.extend(text("transp").and_then(transp_of).map(|value| format!("TRANSP:{value}")));
    }
    lines.extend(text("organizer").and_then(organizer_of).map(|value| format!("ORGANIZER:{value}")));
    lines.push(format!("END:{kind}"));
    lines.push("END:VCALENDAR".into());
    flush(&mut lines, &mut out);
    out
}
