//! The expansion of a calendar object in a time range (plan dav-3, Task 7; spec 14.3 steps 3 and 5, 14.5, 14.6;
//! RFC 4791 9.9; rulings 3, 13, P5, P6). Each input is a file in `tests/fixtures/ical/expand/`; its JSON file holds the
//! cases: the window, the zone of floating times, the caps and the expected instances (times in ISO 8601 UTC).
use std::path::{Path, PathBuf};

use calcard::icalendar::ICalendar;
use calcard::{Entry, Parser};
use chrono::DateTime;
use ferrobase_pkg_dav::DavError;
use ferrobase_pkg_dav::caldav::codec::ICalCodec;
use ferrobase_pkg_dav::caldav::expand::{Caps, Expanded, Instance, Window, expand};
use ferrobase_pkg_dav::object::{CodecCtx, ObjectCodec};
use serde_json::Value;

const MAX_SERIES: usize = 100_000;
const MAX_EXPAND: usize = 1000;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ical/expand").join(name)
}

fn text(name: &str) -> String {
    let path = fixture(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The parsed text of the fixture `name`, with CRLF line ends as a client sends them.
fn calendar(name: &str) -> ICalendar {
    let crlf = text(name).replace("\r\n", "\n").replace('\n', "\r\n");
    match Parser::new(&crlf).entry() {
        Entry::ICalendar(calendar) => calendar,
        other => panic!("{name} is not an iCalendar text: {other:?}"),
    }
}

/// An ISO 8601 UTC time as ms.
fn ms(value: &Value) -> i64 {
    let text = value.as_str().unwrap_or_else(|| panic!("not a time: {value}"));
    DateTime::parse_from_rfc3339(text).unwrap_or_else(|e| panic!("{text}: {e}")).timestamp_millis()
}

fn count(value: &Value, default: usize) -> usize {
    value.as_u64().map_or(default, |value| usize::try_from(value).unwrap_or(usize::MAX))
}

fn instance(value: &Value) -> Instance {
    let text = |key: &str| value[key].as_str().map(str::to_string);
    Instance {
        comp: u32::try_from(value["comp"].as_u64().unwrap_or_else(|| panic!("no comp: {value}"))).unwrap_or(u32::MAX),
        start: ms(&value["start"]),
        end: ms(&value["end"]),
        recurrence_id: (!value["recurrence_id"].is_null()).then(|| ms(&value["recurrence_id"])),
        all_day: value["all_day"].as_bool().unwrap_or_else(|| panic!("no all_day: {value}")),
        status: text("status"),
        transp: text("transp"),
    }
}

/// Sorted, so that two lists compare as sets.
fn sorted(mut instances: Vec<Instance>) -> Vec<Instance> {
    instances.sort_by_key(|item| (item.start, item.comp, item.recurrence_id, item.end));
    instances
}

/// Runs each case of the fixture `name` (`<name>.json`; a case may name another `.ics` in `ics`). Gives the results.
fn check(name: &str) -> Vec<Expanded> {
    let expected: Value = serde_json::from_str(&text(&format!("{name}.json"))).unwrap_or_else(|e| panic!("{name}: {e}"));
    let cases = expected["cases"].as_array().unwrap_or_else(|| panic!("{name}: no cases"));
    assert!(!cases.is_empty(), "{name}: no cases");
    let mut found = 0;
    let mut results = Vec::new();
    for (at, case) in cases.iter().enumerate() {
        let ics = case["ics"].as_str().map_or_else(|| format!("{name}.ics"), str::to_string);
        let label = format!("{name} case {at} ({ics})");
        let ical = calendar(&ics);
        let window = Window { start: ms(&case["window"][0]), end: ms(&case["window"][1]) };
        let caps = Caps {
            walk: count(&case["caps"]["walk"], MAX_SERIES),
            hits: count(&case["caps"]["hits"], MAX_EXPAND),
            steps: count(&case["caps"]["steps"], 10 * MAX_SERIES),
        };
        let zone = case["calendar_tz"].as_str().map(|tz| tz.parse::<chrono_tz::Tz>().unwrap_or_else(|e| panic!("{label}: {e}")));
        let result = expand(&ical, &window, &caps, zone).unwrap_or_else(|e| panic!("{label}: {e:?}"));
        let want: Vec<Instance> =
            case["instances"].as_array().unwrap_or_else(|| panic!("{label}: no instances")).iter().map(instance).collect();
        found += want.len();
        assert_eq!(sorted(result.instances.clone()), sorted(want), "{label}: the instances");
        let flag = |key: &str| case[key].as_bool().unwrap_or(false);
        assert_eq!(result.walk_cut, flag("walk_cut"), "{label}: walk_cut");
        assert_eq!(result.hits_cut, flag("hits_cut"), "{label}: hits_cut");
        assert_eq!(result.steps_used > caps.steps, flag("steps_cut"), "{label}: steps used up ({} used)", result.steps_used);
        if let Some(used) = case["steps_used"].as_u64() {
            assert_eq!(result.steps_used, count(&Value::from(used), 0), "{label}: steps_used");
        }
        results.push(result);
    }
    assert!(found > 0, "{name}: the cases expect no instance at all");
    results
}

/// X1: EXDATE removes an instance of a COUNT series, RDATE adds one (with the length of the master); the window end is
/// exclusive and an instance that ends after the window start overlaps it.
#[test]
fn exdate_rdate_and_count() {
    check("x01-exdate-rdate-count");
}

/// X2 (Review Focus 1): 09:00 Europe/Berlin each Tuesday is 08:00 UTC before 2026-03-29, 07:00 UTC after it, and 08:00
/// UTC again after 2026-10-25.
#[test]
fn berlin_dst_in_march_and_october() {
    check("x02-berlin-dst");
}

/// X3 (Review Focus 1): an EXDATE instance is absent; a moved instance is at its new time only; a cancelled instance is
/// kept with `status: CANCELLED`.
#[test]
fn moved_and_cancelled_overrides() {
    check("x03-overrides");
}

/// X4 (Review Focus 5): a weekly series with no end from 1996, for one week of 2026: the walk stops at the window end.
#[test]
fn a_long_series_and_a_short_window() {
    let results = check("x04-long-series");
    assert!(results.iter().all(|result| result.steps_used < 2000), "the walk is about 30 years of weeks");
}

/// X5: a daily series in America/New_York across the March and November changes.
#[test]
fn new_york_dst() {
    check("x05-new-york-dst");
}

/// X6: an all-day series is from 00:00 UTC to 00:00 UTC of the next day.
#[test]
fn all_day_series() {
    check("x06-all-day");
}

/// X7: a floating series is in the calendar zone, else in UTC.
#[test]
fn floating_in_the_calendar_zone() {
    check("x07-floating");
}

/// X8: each row of the VTODO table of RFC 4791 9.9, with windows at the bounds of its condition.
#[test]
fn vtodo_overlap_table() {
    check("x08-vtodo");
}

/// X9 (G12): a THISANDFUTURE override moves each later instance; a later EXDATE still matches its first value.
#[test]
fn this_and_future() {
    check("x09-this-and-future");
}

/// X10: more instances than `Caps::hits` in the window give `hits_cut`; the twin with a larger cap has each instance.
#[test]
fn the_hit_cap() {
    check("x10-hit-cap");
}

/// X11: a walk that stops at `Caps::walk` before the window gives `walk_cut`; the twin with a larger cap finds each
/// instance.
#[test]
fn the_walk_cap() {
    check("x11-walk-cap");
}

/// X12 (G7): UNTIL in UTC is put in the zone of DTSTART: UNTIL = DTSTART gives one instance (Berlin and New York at
/// 20:00), and UNTIL = the last instance keeps it, with no instance too many.
#[test]
fn until_equal_to_the_last_instance() {
    check("x12-until");
}

/// X13 (G8): an override with another SEQUENCE than its master replaces its instance.
#[test]
fn override_with_another_sequence() {
    check("x13-sequence");
}

/// X14 (G9, P5): a local time in the March gap uses the offset before the gap; one in the October overlap is the first
/// of the two instants.
#[test]
fn dst_overlap_and_gap_instances() {
    check("x14-dst-gap-overlap");
}

/// X15 (G11): EXDATE and an override apply to an RDATE, and an override applies to an event with no RRULE.
#[test]
fn exdate_and_override_on_rdate() {
    check("x15-rdate");
}

/// X16 (G10): an event with no DTEND and no DURATION, or a DURATION of 0, ends at its start and overlaps a window that
/// holds its start. An event whose DTEND equals its DTSTART is the same point (controller ruling of the Task 7 review).
#[test]
fn no_dtend_is_zero_length() {
    check("x16-no-dtend");
}

/// X17 (P6): a walk that needs more than `Caps::steps` steps uses up the steps of the REPORT; the twin with more steps
/// reads 20 starts (from DTSTART to one day after the window end).
#[test]
fn the_step_cap() {
    check("x17-step-cap");
}

/// X18: `expand` reads the kind (VEVENT or VTODO) of a text from its first component, because a PUT refuses a text with
/// components of two kinds (400 `valid-calendar-object-resource`, spec 14.4). The twin, a text of one kind, passes.
#[test]
fn a_text_of_two_kinds_is_refused_at_put() {
    let ctx = CodecCtx {
        calendar_tz: None,
        max_series_instances: MAX_SERIES,
        modified: None,
        components: vec!["VEVENT".to_string(), "VTODO".to_string()],
        subject: ("calendar".to_string(), "01ROWID".to_string()),
    };
    let put = |name: &str| text(&format!("../put/{name}"));
    let refused = ICalCodec.check(&put("u02-two-kinds.ics"), &ctx).map(|(_, values, _)| values);
    assert!(
        matches!(&refused, Err(DavError::Status { status: 400, precondition: Some(p), .. }) if p.local == "valid-calendar-object-resource"),
        "{refused:?}"
    );
    assert!(ICalCodec.check(&put("u02-todo.ics"), &ctx).is_ok(), "one kind passes");
}
