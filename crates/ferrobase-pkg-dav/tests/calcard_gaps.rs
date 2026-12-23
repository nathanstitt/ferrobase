//! The gaps G1-G13 of the vendored `calcard` 0.3.14 (plan dav-3, ruling 3), each pinned on the unchanged copy. These
//! are characterization tests: each holds the answer that the crate gives now, also where that answer is wrong for
//! CalDAV. `dav` does the correct work in its own code (`caldav/series.rs`, `caldav/expand.rs`). A failure here means
//! that the crate changed: read the change, then change the test and the code of `dav` that works around the gap.
//! Each input is a file in `tests/fixtures/ical/gaps/`.
use std::path::Path;

use calcard::common::timezone::Tz;
use calcard::datecalc::error::{RRuleError, ValidationError};
use calcard::icalendar::dates::{CalendarErrorType, CalendarExpand, TimeOrDelta};
use calcard::icalendar::{ICalendar, ICalendarComponentType, ICalendarProperty, ICalendarValue};
use calcard::{Entry, Parser};

/// The parsed text of the fixture `name`.
fn calendar(name: &str) -> ICalendar {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ical/gaps").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    match Parser::new(&text).entry() {
        Entry::ICalendar(calendar) => calendar,
        other => panic!("{name} is not an iCalendar text: {other:?}"),
    }
}

/// The zone of the IANA name `name`.
fn zone(name: &str) -> Tz {
    name.parse().unwrap_or_else(|()| panic!("{name} is not a zone"))
}

/// The UID of the component `comp_id`.
fn uid(calendar: &ICalendar, comp_id: u32) -> String {
    let component = calendar.components.get(comp_id as usize).unwrap_or_else(|| panic!("no component {comp_id}"));
    component.uid().unwrap_or_else(|| panic!("component {comp_id} has no UID")).to_string()
}

/// Each event of `expand` as `(UID, start, end)`, the times as local times of their zone (`2026-01-05 09:00:00`).
fn spans(calendar: &ICalendar, expand: &CalendarExpand) -> Vec<(String, String, String)> {
    expand
        .events
        .iter()
        .map(|event| {
            let start = event.start.naive_local();
            let end = match &event.end {
                TimeOrDelta::Time(end) => end.naive_local(),
                TimeOrDelta::Delta(delta) => start + *delta,
            };
            (uid(calendar, event.comp_id), start.to_string(), end.to_string())
        })
        .collect()
}

/// The starts of the events of the component with `wanted` as UID, as local times.
fn starts_of(calendar: &ICalendar, expand: &CalendarExpand, wanted: &str) -> Vec<String> {
    spans(calendar, expand).into_iter().filter(|(uid, _, _)| uid == wanted).map(|(_, start, _)| start).collect()
}

/// Each error of `expand` as `(UID, error)`.
fn errors(calendar: &ICalendar, expand: &CalendarExpand) -> Vec<(String, CalendarErrorType)> {
    expand.errors.iter().map(|error| (uid(calendar, error.comp_id), error.error.clone())).collect()
}

fn s(value: &str) -> String {
    value.to_string()
}

/// G1: `expand_dates` has no time window, and each walked instance counts toward `limit`. A weekly series from 1996
/// with a limit of 1000 stops in 2015, so it has no instance in 2026. Only an UNTIL stops the walk at a date.
#[test]
fn a_limit_counts_the_past() {
    let open = calendar("g01-no-end.ics");
    let expand = open.expand_dates(Tz::Floating, 1000);
    assert!(expand.errors.is_empty(), "{:?}", expand.errors);
    let starts = starts_of(&open, &expand, "g1");
    assert_eq!(starts.len(), 1000);
    assert_eq!(starts.first().map(String::as_str), Some("1996-01-02 09:00:00"));
    assert_eq!(starts.last().map(String::as_str), Some("2015-02-24 09:00:00"));
    assert!(starts.iter().all(|start| !start.starts_with("2026-")), "an instance in 2026");

    let until = calendar("g01-until.ics");
    let expand = until.expand_dates(Tz::Floating, 100_000);
    assert!(expand.errors.is_empty(), "{:?}", expand.errors);
    let starts = starts_of(&until, &expand, "g1");
    assert_eq!(starts.len(), 1575);
    assert_eq!(starts.last().map(String::as_str), Some("2026-03-03 09:00:00"));
}

/// G2: a VTIMEZONE resolves only by its TZID (an IANA name), `X-LIC-LOCATION` or a Microsoft id; its own rules are
/// not read. A TZID of another name falls to the default zone of `expand_dates`.
#[test]
fn a_custom_zone_falls_to_the_default() {
    let calendar = calendar("g02-custom-zone.ics");
    let expand = calendar.expand_dates(zone("America/New_York"), 10);
    assert!(expand.errors.is_empty(), "{:?}", expand.errors);
    let [event] = &expand.events[..] else { panic!("one event: {:?}", expand.events) };
    assert_eq!(event.start.naive_local().to_string(), "2026-01-13 09:00:00");
    // 09:00 in New York (UTC-5), not 09:00 in Berlin (08:00 UTC).
    assert_eq!(event.start.naive_utc().to_string(), "2026-01-13 14:00:00");
}

/// G3: an RRULE that does not parse is kept as text, and the event has one instance and no error. An RRULE that
/// parses but does not validate gives an entry in `errors` and no instance.
#[test]
fn a_bad_rrule_is_text_or_an_error() {
    let calendar = calendar("g03-bad-rrule.ics");
    let text = calendar.components.iter().find(|c| c.uid() == Some("g3-text")).unwrap_or_else(|| panic!("no g3-text"));
    let rrule = text.property(&ICalendarProperty::Rrule).unwrap_or_else(|| panic!("g3-text has no RRULE"));
    assert!(matches!(rrule.values.first(), Some(ICalendarValue::Text(_))), "{:?}", rrule.values);

    let expand = calendar.expand_dates(Tz::Floating, 100);
    assert_eq!(starts_of(&calendar, &expand, "g3-text"), [s("2026-01-05 09:00:00")]);
    assert!(starts_of(&calendar, &expand, "g3-invalid").is_empty());
    let errors = errors(&calendar, &expand);
    let [(uid, error)] = &errors[..] else { panic!("one error: {errors:?}") };
    assert_eq!(uid, "g3-invalid");
    assert!(
        matches!(error, CalendarErrorType::RRule(RRuleError::ValidationError(ValidationError::InvalidByRuleAndFrequency { .. }))),
        "{error:?}"
    );
}

/// G4: an override whose RECURRENCE-ID is no instance of the series is still in `events`.
#[test]
fn an_unmatched_override_is_appended() {
    let calendar = calendar("g04-unmatched-override.ics");
    let expand = calendar.expand_dates(Tz::Floating, 100);
    assert!(expand.errors.is_empty(), "{:?}", expand.errors);
    let mut starts = starts_of(&calendar, &expand, "g4");
    starts.sort();
    assert_eq!(starts, [s("2026-01-05 09:00:00"), s("2026-01-06 12:00:00"), s("2026-01-12 09:00:00"), s("2026-01-19 09:00:00")]);
}

/// G5: the ranges of BYSETPOS and of the number in BYDAY for YEARLY (the two `TODO`s of `datecalc/validate.rs`), and
/// BYYEARDAY with DAILY. Each UID names its rule; the test pins which of them validate.
#[test]
fn the_range_todos_are_pinned() {
    let calendar = calendar("g05-ranges.ics");
    let expand = calendar.expand_dates(Tz::Floating, 1000);
    let mut refused: Vec<String> = errors(&calendar, &expand).into_iter().map(|(uid, _)| uid).collect();
    refused.sort();
    assert_eq!(refused, [s("g5-byday-54"), s("g5-daily-yearday-366"), s("g5-setpos-367")]);
}

/// G6: the parser accepts a VJOURNAL (`dav` refuses it at PUT).
#[test]
fn vjournal_parses() {
    let calendar = calendar("g06-vjournal.ics");
    let journals: Vec<_> = calendar.components.iter().filter(|c| c.component_type == ICalendarComponentType::VJournal).collect();
    let [journal] = &journals[..] else { panic!("one VJOURNAL: {:?}", calendar.components) };
    assert_eq!(journal.uid(), Some("g6"));
}

/// G7: an UNTIL in UTC is compared with the local time of DTSTART as if that were UTC. In Europe/Berlin the last
/// instance (09:00 CEST = 07:00 UTC = UNTIL) is lost, and UNTIL = DTSTART is an error.
#[test]
fn until_in_utc_is_read_as_local() {
    let calendar = calendar("g07-until-utc.ics");
    let expand = calendar.expand_dates(Tz::Floating, 100);
    assert_eq!(starts_of(&calendar, &expand, "g7-last"), [s("2026-06-01 09:00:00"), s("2026-06-02 09:00:00")]);
    assert!(starts_of(&calendar, &expand, "g7-equal").is_empty());
    let errors = errors(&calendar, &expand);
    let [(uid, error)] = &errors[..] else { panic!("one error: {errors:?}") };
    assert_eq!(uid, "g7-equal");
    assert!(matches!(error, CalendarErrorType::RRule(RRuleError::ValidationError(ValidationError::UntilBeforeStart { .. }))), "{error:?}");
}

/// G8: an override is matched by (SEQUENCE, RECURRENCE-ID). An override with another SEQUENCE than its master does
/// not replace its instance: the query gives both.
#[test]
fn an_override_with_another_sequence_does_not_replace() {
    let calendar = calendar("g08-sequence.ics");
    let expand = calendar.expand_dates(Tz::Floating, 100);
    assert!(expand.errors.is_empty(), "{:?}", expand.errors);
    let mut starts = starts_of(&calendar, &expand, "g8");
    starts.sort();
    assert_eq!(starts, [s("2026-01-05 09:00:00"), s("2026-01-12 09:00:00"), s("2026-01-12 15:00:00"), s("2026-01-19 09:00:00")]);
}

/// G9: a local DTSTART in the DST gap (2026-03-29 02:30) and in the DST overlap (2026-10-25 02:30) of Europe/Berlin.
#[test]
fn dst_overlap_and_gap() {
    let calendar = calendar("g09-dst.ics");
    let expand = calendar.expand_dates(Tz::Floating, 100);
    assert!(expand.events.is_empty(), "{:?}", expand.events);
    let mut errors = errors(&calendar, &expand);
    errors.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(errors, [(s("g9-gap"), CalendarErrorType::InvalidDtStart), (s("g9-overlap"), CalendarErrorType::InvalidDtStart)]);
}

/// G10: a DATE-TIME event with no DTEND and no DURATION ends at 23:59:59 of its day, not at its start (RFC 4791 9.9).
#[test]
fn no_dtend_ends_at_235959() {
    let calendar = calendar("g10-no-dtend.ics");
    let expand = calendar.expand_dates(Tz::Floating, 100);
    assert!(expand.errors.is_empty(), "{:?}", expand.errors);
    assert_eq!(spans(&calendar, &expand), [(s("g10"), s("2026-01-05 09:00:00"), s("2026-01-05 23:59:59"))]);
}

/// G11: EXDATE does not apply to an RDATE, and RDATEs do not count toward `limit`: a limit of 2 gives two instances
/// of the RRULE and the RDATE.
#[test]
fn exdate_does_not_apply_to_rdate() {
    let calendar = calendar("g11-rdate.ics");
    let expand = calendar.expand_dates(Tz::Floating, 2);
    assert!(expand.errors.is_empty(), "{:?}", expand.errors);
    let mut starts = starts_of(&calendar, &expand, "g11");
    starts.sort();
    assert_eq!(starts, [s("2026-01-05 09:00:00"), s("2026-01-06 09:00:00"), s("2026-02-01 09:00:00")]);
}

/// G12: after a `RANGE=THISANDFUTURE` override, a later EXDATE is compared with the shifted date, so it does not
/// match: the instance of the EXDATE (2026-01-26, moved to 10:00) is still in `events`.
#[test]
fn after_thisandfuture_exdate_does_not_match() {
    let calendar = calendar("g12-thisandfuture.ics");
    let expand = calendar.expand_dates(Tz::Floating, 100);
    assert!(expand.errors.is_empty(), "{:?}", expand.errors);
    let mut starts = starts_of(&calendar, &expand, "g12");
    starts.sort();
    assert_eq!(
        starts,
        [s("2026-01-05 09:00:00"), s("2026-01-12 10:00:00"), s("2026-01-19 10:00:00"), s("2026-01-26 10:00:00"), s("2026-02-02 10:00:00"),]
    );
}

/// G13: a VTODO with DUE only (a DATE-TIME) starts at DUE and ends at 23:59:59 of the DUE day, not at DUE.
#[test]
fn vtodo_due_only_ends_at_235959() {
    let calendar = calendar("g13-vtodo-due.ics");
    let expand = calendar.expand_dates(Tz::Floating, 100);
    assert!(expand.errors.is_empty(), "{:?}", expand.errors);
    assert_eq!(spans(&calendar, &expand), [(s("g13"), s("2026-01-05 17:00:00"), s("2026-01-05 23:59:59"))]);
}
