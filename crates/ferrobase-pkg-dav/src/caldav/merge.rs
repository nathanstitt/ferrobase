//! The merge of web edits into a stored text (spec 16.3; ruling 7; S11). The merge compares each mapped index value of
//! the row with the value that the stored text gives, and sets only the properties of the master component whose values
//! differ: SUMMARY, DESCRIPTION, LOCATION, DTSTART and DTEND (or DUE) with the all-day form and the zone, RRULE, STATUS,
//! TRANSP and ORGANIZER. Each other line stays byte for byte: the other properties, the VALARMs and the overrides.
//!
//! - A changed `start` or `end` moves DTSTART and DTEND of the master; the overrides keep their times and their
//!   RECURRENCE-ID.
//! - `rrule` set to empty removes RRULE, RDATE, EXDATE and each override.
//! - A changed `rrule` replaces RRULE, keeps EXDATE, and keeps each override whose RECURRENCE-ID is still an instance of
//!   the new rule from DTSTART (an override of an RDATE is not an instance of the rule and goes too).
//! - A value of `rrule`, `tz`, `status`, `transp` and `organizer` that does not parse is left out: its property stays as
//!   stored. Each text value is escaped.
//!
//! `recurrenceEnd`, `uid` and `component` have no property of their own: a change of only these gives the raw bytes.

use std::collections::{BTreeMap, BTreeSet};

use calcard::common::timezone::Tz;
use calcard::{Entry, Parser};
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use serde_json::Value;

use super::build::{Form, organizer_of, status_of, time_line, transp_of, vtimezone, zone_bounds, zone_named};
use super::index::recurrence_ids;
use super::series::{invalid_data, local_starts, normalize_rrule, to_instant};
use super::zones::{Zones, resolve_zones};
use crate::DavError;
use crate::object::build::{escape_text, fold};
use crate::object::merge::{Block, ContentLine, blocks, content_lines, own_lines};
use crate::object::{CodecCtx, IndexValues};

/// The index keys that have a property of the master.
const MERGED: [&str; 12] =
    ["summary", "description", "location", "start", "end", "allDay", "tz", "rrule", "status", "due", "transp", "organizer"];

/// A value with null and an empty text as one value.
fn plain(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(text)) if text.is_empty() => Value::Null,
        Some(value) => value.clone(),
    }
}

/// True when `a` and `b` are the same value of `key`: `rrule` is compared in its one form (controller ruling).
fn same(key: &str, a: Option<&Value>, b: Option<&Value>) -> bool {
    match (key, plain(a), plain(b)) {
        ("rrule", Value::String(a), Value::String(b)) => normalize_rrule(&a).unwrap_or(a) == normalize_rrule(&b).unwrap_or(b),
        (_, a, b) => a == b,
    }
}

/// The changes to the lines of a text.
#[derive(Default)]
struct Plan {
    /// Lines that go.
    dropped: BTreeSet<usize>,
    /// Lines that are replaced by new lines (unfolded texts).
    replaced: BTreeMap<usize, Vec<String>>,
    /// New property lines of the master.
    added: Vec<String>,
    /// A VTIMEZONE that goes before the first VEVENT or VTODO.
    zone: Option<String>,
}

impl Plan {
    /// Sets the property `name` of the master (its own lines `own`) to `values`: the first line of the name is replaced,
    /// each other line of the name goes; with no line of the name, the values are added. No values: each line goes.
    fn set(&mut self, lines: &[ContentLine], own: &[usize], name: &str, values: Vec<String>) {
        let mut found = own.iter().copied().filter(|at| lines.get(*at).is_some_and(|line| line.name() == name));
        match found.next() {
            Some(first) => {
                if values.is_empty() {
                    self.dropped.insert(first);
                } else {
                    self.replaced.insert(first, values);
                }
                self.dropped.extend(found);
            }
            None => self.added.extend(values),
        }
    }
}

/// The merge of `current` into `raw`, whose index values are `stored` (ruling 7).
///
/// # Errors
/// 400 `valid-calendar-data` for a stored text that does not parse, whose BEGIN and END lines do not pair, or whose
/// components the parse does not give in the order of the text.
pub fn merge(raw: &str, stored: &IndexValues, current: &IndexValues, ctx: &CodecCtx) -> Result<String, DavError> {
    let differs = |key: &str| current.0.contains_key(key) && !same(key, stored.0.get(key), current.0.get(key));
    if !MERGED.iter().any(|key| differs(key)) {
        return Ok(raw.to_string());
    }
    // A stored text can come from the web app, which does not check it (S15).
    super::scan::scan(raw)?;
    let Entry::ICalendar(ical) = Parser::new(raw).entry() else { return Err(invalid_data()) };
    let (zones, _) = resolve_zones(&ical);
    let lines = content_lines(raw);
    let all = blocks(&lines).ok_or_else(invalid_data)?;
    let items: Vec<&Block> = all.iter().filter(|block| block.name == "VEVENT" || block.name == "VTODO").collect();
    let rids = recurrence_ids(&ical, &zones, ctx.calendar_tz)?;
    if rids.len() != items.len() {
        return Err(invalid_data());
    }
    // A text of overrides only has no master whose properties the columns describe.
    let Some(master) = items.iter().zip(&rids).find(|(block, rid)| rid.is_none() && block.depth == 1).map(|(block, _)| *block) else {
        return Ok(raw.to_string());
    };
    let own = own_lines(&lines, master);
    let todo = master.name == "VTODO";
    let value = |key: &str| current.0.get(key).or_else(|| stored.0.get(key));
    let text = |key: &str| plain(value(key)).as_str().map(str::to_string);
    let mut plan = Plan::default();

    // A changed property gets no parameters of the stored line (fix round 1, 5): a CN, ALTREP or LANGUAGE told about the
    // old value, not the new one.
    for (key, name) in [("summary", "SUMMARY"), ("description", "DESCRIPTION"), ("location", "LOCATION")] {
        if differs(key) {
            let values = text(key).map(|value| format!("{name}:{}", escape_text(&value))).into_iter().collect();
            plan.set(&lines, &own, name, values);
        }
    }
    let parsed = |key: &str, parse: &dyn Fn(&str) -> Option<String>| -> Option<Option<String>> {
        match text(key) {
            None => Some(None),
            Some(value) => parse(&value).map(Some),
        }
    };
    let set_parsed = |plan: &mut Plan, key: &str, name: &str, parse: &dyn Fn(&str) -> Option<String>| {
        // A value that does not parse is left out: the stored property stays (S11).
        if let Some(value) = differs(key).then(|| parsed(key, parse)).flatten() {
            plan.set(&lines, &own, name, value.map(|value| format!("{name}:{value}")).into_iter().collect());
        }
    };
    set_parsed(&mut plan, "status", "STATUS", &|value| status_of(value, todo).map(str::to_string));
    if !todo {
        set_parsed(&mut plan, "transp", "TRANSP", &|value| transp_of(value).map(str::to_string));
    }
    set_parsed(&mut plan, "organizer", "ORGANIZER", &organizer_of);

    let form = time_form(current, stored, &zones);
    let start = plain(value("start")).as_i64();
    // A `tz` that does not parse is no change (S11).
    let tz_changed = differs("tz") && text("tz").is_none_or(|tz| zones.of(&tz).is_some() || zone_named(&tz).is_some());
    let times = ["start", "end", "allDay"].iter().any(|key| differs(key)) || tz_changed;
    let has_start = own.iter().filter_map(|at| lines.get(*at)).any(|line| line.name() == "DTSTART");
    let due = plain(value("due")).as_i64();
    if let (true, Some(start)) = (times, start)
        && (!todo || has_start || due != Some(start))
    {
        plan.set(&lines, &own, "DTSTART", time_line("DTSTART", start, &form.form).into_iter().collect());
    }
    if !todo && times {
        let end = plain(value("end")).as_i64();
        plan.set(&lines, &own, "DTEND", end.and_then(|end| time_line("DTEND", end, &form.form)).into_iter().collect());
        plan.set(&lines, &own, "DURATION", Vec::new());
    }
    if todo && (differs("due") || differs("allDay") || tz_changed) {
        plan.set(&lines, &own, "DUE", due.and_then(|due| time_line("DUE", due, &form.form)).into_iter().collect());
        plan.set(&lines, &own, "DURATION", Vec::new());
    }
    if (times || differs("due"))
        && let Some((zone, start)) = form.added.zip(start)
    {
        let last = plain(value("recurrenceEnd")).as_i64().or(plain(value("end")).as_i64());
        plan.zone = zone_bounds(start, last).and_then(|(from, to)| vtimezone(zone, from, to));
    }

    if differs("rrule") {
        let overrides = items.iter().zip(&rids).filter_map(|(block, rid)| rid.map(|rid| (*block, rid)));
        match text("rrule") {
            None => {
                for name in ["RRULE", "RDATE", "EXDATE"] {
                    plan.set(&lines, &own, name, Vec::new());
                }
                for (block, _) in overrides {
                    plan.dropped.extend(block.begin..=block.end);
                }
            }
            Some(rule) => {
                if let Some(rule) = normalize_rrule(&rule) {
                    plan.set(&lines, &own, "RRULE", vec![format!("RRULE:{rule}")]);
                    let overrides: Vec<(&Block, i64)> = overrides.collect();
                    let walked = match (start, overrides.iter().map(|(_, rid)| *rid).max()) {
                        (Some(start), Some(last)) => instants(start, &rule, &form.form.zone(), last, ctx.max_series_instances)?,
                        _ => Walked::default(),
                    };
                    for (block, rid) in overrides {
                        // An override past the cut of the walk can still be an instance: it stays (fix round 1, 4).
                        let past_cut = walked.cut_after.is_some_and(|last| rid > last);
                        if !past_cut && !walked.instants.contains(&rid) {
                            plan.dropped.extend(block.begin..=block.end);
                        }
                    }
                }
            }
        }
    }

    let first_item = items.first().map(|block| block.begin);
    let insert_at = (master.begin + 1..master.end)
        .find(|at| lines.get(*at).and_then(ContentLine::boundary).is_some_and(|(begin, _)| begin))
        .unwrap_or(master.end);
    // A new line ends as the lines of the stored text end: a text with bare LF stays one with bare LF.
    let bare_lf = lines.first().is_some_and(|line| !line.raw.ends_with("\r\n"));
    let ending = |text: &str| if bare_lf { text.replace("\r\n", "\n") } else { text.to_string() };
    let mut out = String::with_capacity(raw.len() + 256);
    for (at, line) in lines.iter().enumerate() {
        if Some(at) == first_item
            && let Some(zone) = &plan.zone
        {
            out.push_str(&ending(zone));
        }
        if at == insert_at {
            for added in &plan.added {
                out.push_str(&ending(&fold(added)));
            }
        }
        if plan.dropped.contains(&at) {
            continue;
        }
        match plan.replaced.get(&at) {
            Some(new) => new.iter().for_each(|text| out.push_str(&ending(&fold(text)))),
            None => out.push_str(&line.raw),
        }
    }
    Ok(out)
}

/// The form of the time properties of the merge, and the IANA zone whose VTIMEZONE the text needs and has not.
struct TimeForm {
    form: Form,
    added: Option<chrono_tz::Tz>,
}

/// The form of the current values: a date for `allDay`; a zone of the text or an IANA zone for `tz` (a `tz` that is
/// neither is left out, and the stored `tz` stays); else UTC.
fn time_form(current: &IndexValues, stored: &IndexValues, zones: &Zones) -> TimeForm {
    let utc = TimeForm { form: Form::Utc, added: None };
    let all_day = current.0.get("allDay").or_else(|| stored.0.get("allDay")).and_then(Value::as_bool).unwrap_or(false);
    if all_day {
        return TimeForm { form: Form::Date, added: None };
    }
    let resolve = |name: &str| match zones.of(name) {
        Some(zone) => Some(TimeForm { form: Form::in_zone(name, zone), added: None }),
        None => zone_named(name).map(|zone| TimeForm { form: Form::in_zone(zone.name(), Tz::Tz(zone)), added: Some(zone) }),
    };
    let named = |values: &IndexValues| plain(values.0.get("tz")).as_str().map(str::to_string);
    match (current.0.contains_key("tz"), named(current)) {
        (true, None) => utc,
        (true, Some(name)) => resolve(&name).or_else(|| named(stored).and_then(|name| resolve(&name))).unwrap_or(utc),
        (false, _) => named(stored).and_then(|name| resolve(&name)).unwrap_or(utc),
    }
}

/// The instants of a walk of a new RRULE.
#[derive(Default)]
struct Walked {
    /// The instants of the walk, with DTSTART.
    instants: BTreeSet<i64>,
    /// When the walk stopped at its most instants before its end: the last instant of the walk. A later instant is not
    /// known.
    cut_after: Option<i64>,
}

/// The instants of the RRULE `rule` from the start `start` (ms UTC) in `zone`, up to the instant `last` (with one day
/// more), at most `walk` of them, with `start` itself (RFC 5545: DTSTART is the first instance).
fn instants(start: i64, rule: &str, zone: &Tz, last: i64, walk: usize) -> Result<Walked, DavError> {
    let local = |ms: i64| {
        DateTime::<Utc>::from_timestamp_millis(ms).map(|at| zone.from_utc_datetime(&at.naive_utc()).naive_local()).ok_or_else(invalid_data)
    };
    let walk_end = local(last)? + TimeDelta::days(1);
    let starts = local_starts(local(start)?, rule, zone, walk_end, walk)?;
    let mut instants: BTreeSet<i64> = starts.starts.into_iter().map(|at| to_instant(at, zone)).collect();
    instants.insert(start);
    let cut_after = starts.cut.then(|| instants.last().copied()).flatten();
    Ok(Walked { instants, cut_after })
}
