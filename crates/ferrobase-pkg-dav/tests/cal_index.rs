//! The index of a calendar object, the zones of a text, the walk of a series and the index mark (plan dav-3, Task 4;
//! spec 14.5, 14.6, 16.3, 16.5; rulings 5, 6, P1, P5). Each input and each expected value is a file in
//! `tests/fixtures/ical/index/`.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use calcard::common::timezone::Tz;
use calcard::icalendar::ICalendar;
use calcard::{Entry, Parser};
use chrono::{NaiveDateTime, Offset, TimeZone};
use ferrobase_pkg_dav::caldav::entry::IndexKey;
use ferrobase_pkg_dav::caldav::index::{IndexCtx, index_of};
use ferrobase_pkg_dav::caldav::series::{local_starts, normalize_rrule, to_instant};
use ferrobase_pkg_dav::caldav::zones::{
    LINKS, MAX_CUSTOM_ZONES, MAX_OBSERVANCES, ONSET_BUDGET, ZoneLimits, clean_tzid, resolve_zones, resolve_zones_with, warn_unmatched,
};
use ferrobase_pkg_dav::object::IndexValues;
use ferrobase_pkg_dav::object::mark::{canonical_json, mark_is_current, mark_of};
use serde_json::{Map, Value, json};

const MAX_SERIES: usize = 100_000;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ical/index").join(name)
}

fn text(name: &str) -> String {
    let path = fixture(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn json_of(name: &str) -> Value {
    serde_json::from_str(&text(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The parsed text of the fixture `name`, with CRLF line ends as a client sends them.
fn calendar(name: &str) -> ICalendar {
    let crlf = text(name).replace("\r\n", "\n").replace('\n', "\r\n");
    match Parser::new(&crlf).entry() {
        Entry::ICalendar(calendar) => calendar,
        other => panic!("{name} is not an iCalendar text: {other:?}"),
    }
}

fn ctx(calendar_tz: Option<chrono_tz::Tz>) -> IndexCtx {
    IndexCtx { calendar_tz, max_series_instances: MAX_SERIES }
}

/// The index values as one JSON object.
fn as_json(values: &IndexValues) -> Value {
    Value::Object(values.0.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect())
}

/// The index of `ics` with `ctx` against the expected object `expected`; each spec key is in the index.
fn check(ics: &str, ctx: &IndexCtx, expected: &Value) {
    let ical = calendar(ics);
    let (zones, _) = resolve_zones(&ical);
    let index = index_of(&ical, &zones, ctx).unwrap_or_else(|e| panic!("{ics}: {e:?}"));
    let keys: BTreeSet<&str> = index.values.0.keys().copied().collect();
    let spec: BTreeSet<&str> = IndexKey::ALL.iter().map(|key| key.spec_key()).collect();
    assert_eq!(keys, spec, "{ics}: each spec key");
    assert_eq!(as_json(&index.values), *expected, "{ics}");
    assert_eq!(json!(index.component), expected["component"], "{ics}");
    assert_eq!(json!(index.uid), expected["uid"], "{ics}");
}

fn check_fixture(name: &str) {
    check(&format!("{name}.ics"), &ctx(None), &json_of(&format!("{name}.json")));
}

/// I1.
#[test]
fn a_timed_event() {
    check_fixture("i01-timed");
}

/// I2.
#[test]
fn an_all_day_event_of_three_days() {
    check_fixture("i02-all-day");
}

/// I3: a floating time uses the calendar's zone, else UTC (spec ruling 16).
#[test]
fn a_floating_event_in_the_calendar_zone() {
    check("i03-floating.ics", &ctx(Some(chrono_tz::Asia::Tokyo)), &json_of("i03-floating.tokyo.json"));
    check("i03-floating.ics", &ctx(None), &json_of("i03-floating.utc.json"));
}

/// I4: the `recurrenceEnd` of a series with UNTIL, with COUNT (across a DST change) and with no end; the series with no
/// end has an EXDATE on its DTSTART, so its first instance is the next week.
#[test]
fn a_series_with_until_count_and_none() {
    check_fixture("i04-until");
    check_fixture("i04-count");
    check_fixture("i04-none");
}

/// I5: an override after the last instance gives `recurrenceEnd`.
#[test]
fn a_series_with_an_override_after_the_last_instance() {
    check_fixture("i05-late-override");
}

/// I6: the VTODO table of spec 14.6.
#[test]
fn vtodo_forms() {
    for name in ["i06-todo-start-due", "i06-todo-due", "i06-todo-duration", "i06-todo-created", "i06-todo-none"] {
        check_fixture(name);
    }
}

/// A string of the form `{ repeat, count, then }`.
fn repeated(form: &Value) -> String {
    let count = usize::try_from(form["count"].as_u64().unwrap_or_default()).unwrap_or_default();
    format!("{}{}", form["repeat"].as_str().unwrap_or_default().repeat(count), form["then"].as_str().unwrap_or_default())
}

/// I7: a text of 4,001 characters with a 3-byte character at character 4,000 is cut to 4,000 characters, after that
/// character.
#[test]
fn long_text_is_cut_at_a_character() {
    let expected = json_of("i07-long-text.json");
    let ical = calendar("i07-long-text.ics");
    let summary = ical
        .components
        .iter()
        .find_map(|component| component.property(&calcard::icalendar::ICalendarProperty::Summary))
        .and_then(|entry| entry.values.first())
        .and_then(|value| value.as_text())
        .unwrap_or_default()
        .to_string();
    assert_eq!(summary, repeated(&expected["summaryOfText"]), "the fixture's text");
    assert_eq!(summary.chars().count(), 4001);
    let mut index = expected["index"].clone();
    index["summary"] = json!(repeated(&expected["index"]["summary"]));
    assert_eq!(index["summary"].as_str().map(|s| s.chars().count()), Some(4000));
    check("i07-long-text.ics", &ctx(None), &index);
}

/// I8: the email of a `mailto:` organizer, in lower case; another URI gives none.
#[test]
fn organizer_is_the_lower_case_email() {
    check_fixture("i08-organizer");
    check_fixture("i08-organizer-uri");
}

/// I9: an override (before its master in the text) that moves an instance before the first one sets `start` and `end`.
#[test]
fn an_override_before_its_master_sets_start() {
    check_fixture("i09-early-override");
}

/// The zones of a text and its unmatched TZIDs, as JSON.
fn zones_json(ical: &ICalendar) -> Value {
    let (zones, unmatched) = resolve_zones(ical);
    let map: Map<String, Value> = zones.iter().map(|(tzid, zone)| (tzid.to_string(), json!(zone.to_string()))).collect();
    json!({ "zones": map, "unmatched": unmatched })
}

/// Z1: an IANA TZID resolves by its name (also when its VTIMEZONE says other offsets), `X-LIC-LOCATION` names the zone
/// of a custom TZID, a TZID with no VTIMEZONE resolves by its IANA name; an unknown TZID with no VTIMEZONE and a
/// VTIMEZONE that no property uses are not in the zones.
#[test]
fn iana_and_lic_names_resolve() {
    let ical = calendar("z01-names.ics");
    assert_eq!(zones_json(&ical), json_of("z01-names.json"));
    let (zones, _) = resolve_zones(&ical);
    assert!(zones.of("Nowhere/Zone").is_none());
    assert!(zones.of("Not Used").is_none());
}

/// Limits of `ZoneLimits::DEFAULT` with `change` applied.
fn limits(change: impl FnOnce(&mut ZoneLimits)) -> ZoneLimits {
    let mut limits = ZoneLimits::DEFAULT;
    change(&mut limits);
    limits
}

/// Z2: the custom VTIMEZONE of gap G2 resolves by its fingerprint to the first zone of `chrono_tz::TZ_VARIANTS` with the
/// offsets of Europe/Berlin at the 48 samples (ruling 5; its TZID names no zone, so the name tie rule does not apply);
/// the event is at 09:00 Berlin time. The twins: with the limit of observances below its two observances, or with an
/// onset budget below its walks, the zone is the fixed offset of its first STANDARD observance.
#[test]
fn a_custom_berlin_zone_matches_by_fingerprint() {
    let expected = json_of("z02-custom-berlin.json");
    let ical = calendar("z02-custom-berlin.ics");
    assert_eq!(zones_json(&ical)["zones"], expected["zones"]);
    assert_eq!(zones_json(&ical)["unmatched"], expected["unmatched"]);
    let (zones, _) = resolve_zones(&ical);
    let zone = zones.of("Customized Time Zone").unwrap_or_else(|| panic!("no zone"));
    let berlin: chrono_tz::Tz = expected["sameOffsetsAs"].as_str().unwrap_or_default().parse().unwrap_or_else(|e| panic!("{e}"));
    for year in [2026, 2027] {
        for month in 1..=12 {
            for day in [1, 15] {
                let at = chrono::NaiveDate::from_ymd_opt(year, month, day).and_then(|d| d.and_hms_opt(0, 0, 0)).unwrap_or_default();
                let ours = zone.offset_from_utc_datetime(&at).fix();
                let theirs = berlin.offset_from_utc_datetime(&at).fix();
                assert_eq!(ours, theirs, "{at}");
            }
        }
    }
    let index = index_of(&ical, &zones, &ctx(None)).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((&index.values.0["start"], &index.values.0["end"]), (&expected["start"], &expected["end"]));

    assert_eq!((MAX_OBSERVANCES, MAX_CUSTOM_ZONES, ONSET_BUDGET), (200, 32, 100_000));
    let zone_of = |limits: &ZoneLimits| {
        let (zones, unmatched) = resolve_zones_with(&ical, limits);
        (zones.of("Customized Time Zone").map(|zone| zone.to_string()), unmatched)
    };
    let fixed = (Some("+01:00".to_string()), vec!["Customized Time Zone".to_string()]);
    let matched = (Some("Africa/Ceuta".to_string()), Vec::new());
    assert_eq!(zone_of(&limits(|l| l.max_observances = 1)), fixed);
    assert_eq!(zone_of(&limits(|l| l.max_observances = 2)), matched);
    assert_eq!(zone_of(&limits(|l| l.onset_budget = 3)), fixed);
    assert_eq!(zone_of(&limits(|l| l.onset_budget = 100)), matched);
    assert_eq!(zone_of(&limits(|l| l.max_custom_zones = 0)), fixed);
}

/// Z5 (controller ruling, tie rule (a)): among the zones with the same offsets, a zone whose name (or the last part of
/// its name) the TZID holds comes first: two custom zones named "Custom Berlin …" resolve to Europe/Berlin. With a limit
/// of one fingerprinted zone for each text, the second is the fixed offset and is unmatched.
#[test]
fn a_zone_named_in_the_tzid_wins_and_custom_zones_are_bounded() {
    let ical = calendar("z05-named-custom.ics");
    let (zones, unmatched) = resolve_zones(&ical);
    let names: Vec<String> = zones.iter().map(|(tzid, zone)| format!("{tzid}={zone}")).collect();
    assert_eq!(names, ["Custom Berlin One=Europe/Berlin", "Custom Berlin Two=Europe/Berlin"]);
    assert!(unmatched.is_empty());
    let (zones, unmatched) = resolve_zones_with(&ical, &limits(|l| l.max_custom_zones = 1));
    let names: Vec<String> = zones.iter().map(|(tzid, zone)| format!("{tzid}={zone}")).collect();
    assert_eq!(names, ["Custom Berlin One=Europe/Berlin", "Custom Berlin Two=+01:00"]);
    assert_eq!(unmatched, ["Custom Berlin Two"]);
}

/// Z7: a yearly rule with an onset each day has 1461 starts in its walk (2024 to 2027), more than the 1000 of one rule:
/// with the default limits its zone is the fixed offset and unmatched, and the next zone still matches. The cut walk
/// costs 1001 of the budget: with 1001 + 7 the Berlin zone (walks of 3 and 4 starts: the October start of 2024 is
/// before its moved DTSTART) matches, with 1001 + 6 it is fixed.
#[test]
fn a_rule_with_too_many_onsets_is_fixed_and_charges_the_budget() {
    let ical = calendar("z07-many-onsets.ics");
    let zone_of = |limits: &ZoneLimits| {
        let (zones, unmatched) = resolve_zones_with(&ical, limits);
        let names: Vec<String> = zones.iter().map(|(tzid, zone)| format!("{tzid}={zone}")).collect();
        (names, unmatched)
    };
    let fixed_first = vec!["Custom Every Day".to_string()];
    assert_eq!(
        zone_of(&ZoneLimits::DEFAULT),
        (vec!["Custom Berlin=Europe/Berlin".to_string(), "Custom Every Day=+01:00".to_string()], fixed_first.clone())
    );
    assert_eq!(
        zone_of(&limits(|l| l.onset_budget = 1001 + 7)),
        (vec!["Custom Berlin=Europe/Berlin".to_string(), "Custom Every Day=+01:00".to_string()], fixed_first)
    );
    assert_eq!(
        zone_of(&limits(|l| l.onset_budget = 1001 + 6)),
        (
            vec!["Custom Berlin=+01:00".to_string(), "Custom Every Day=+01:00".to_string()],
            vec!["Custom Every Day".to_string(), "Custom Berlin".to_string()]
        )
    );
}

/// `LINKS` is a copy of the `Link` lines of the tzdata of `chrono-tz` 0.10.4: a new version of `chrono-tz` fails here
/// until the list is checked. Each name is a zone of `chrono_tz`.
#[test]
fn links_are_pinned_to_the_chrono_tz_version() {
    let lock_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    let lock = std::fs::read_to_string(&lock_path).unwrap_or_else(|e| panic!("{}: {e}", lock_path.display()));
    let version = lock
        .split("[[package]]")
        .find(|block| block.contains("name = \"chrono-tz\"\n"))
        .and_then(|block| block.lines().find_map(|line| line.strip_prefix("version = ")))
        .unwrap_or_default();
    assert_eq!(version, "\"0.10.4\"", "update LINKS");
    for name in LINKS {
        assert!(name.parse::<chrono_tz::Tz>().is_ok(), "{name}");
    }
}

/// Z6 (controller ruling, tie rule (b)): of the zones with a constant +05:30, Asia/Calcutta (a link) is the first in
/// `TZ_VARIANTS`; the canonical Asia/Colombo comes first.
#[test]
fn a_canonical_zone_wins_over_a_link() {
    let ical = calendar("z06-link-tie.ics");
    let (zones, unmatched) = resolve_zones(&ical);
    assert_eq!(zones.of("Custom Plus Five Thirty").map(|zone| zone.to_string()), Some("Asia/Colombo".to_string()));
    assert!(unmatched.is_empty());
}

/// G12: a THISANDFUTURE override shifts the later instances; an EXDATE matches the value before the shift.
#[test]
fn a_this_and_future_override_shifts_and_exdate_matches_before() {
    check_fixture("i10-this-and-future");
}

/// G11: EXDATE and an override apply to RDATEs of an event with no RRULE.
#[test]
fn exdate_and_override_apply_to_rdates() {
    check_fixture("i11-rdate-exceptions");
}

/// A text of overrides only: the master is the one with the earliest RECURRENCE-ID (not the first in the text); `start`
/// is the smallest start; `recurrenceEnd` the largest end.
#[test]
fn a_text_of_overrides_only() {
    check_fixture("i12-overrides-only");
}

/// An RDATE PERIOD gives its own end to `recurrenceEnd`.
#[test]
fn an_rdate_period_end_is_the_recurrence_end() {
    check_fixture("i13-rdate-period");
}

/// A series with UNTIL and more starts than `maxSeriesInstances`: `recurrenceEnd` is the bound of UNTIL (in the zone of
/// DTSTART) plus the instance length, not the end of the last walked instance; one `warn` line `dav_series_walk_cut`
/// with no client text. The twin: the same text with the full walk gives the same value and no line.
#[test]
fn a_cut_until_series_keeps_an_upper_bound() {
    let expected = json_of("i14-cut-until.json");
    let max = usize_of(&expected["maxSeriesInstances"]);
    let (log, ()) = ferrobase_testlog::capture(|| {
        check("i14-cut-until.ics", &IndexCtx { calendar_tz: None, max_series_instances: max }, &expected["index"]);
    });
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("dav_series_walk_cut")).collect();
    let [line] = &lines[..] else { panic!("one line: {:?}", log.events) };
    assert_eq!(line.level, tracing::Level::WARN);
    let all: String = format!("{line:?}");
    assert!(!all.contains("i14@example.test") && !all.contains("walked with"), "no client text: {all}");
    let (log, ()) = ferrobase_testlog::capture(|| check("i14-cut-until.ics", &ctx(None), &expected["index"]));
    assert!(log.events.iter().all(|event| event.field("event") != Some("dav_series_walk_cut")), "{:?}", log.events);
    // A cut COUNT series has no bound: `recurrenceEnd` is null, as for a series with no end.
    let mut count = json_of("i04-count.json");
    count["recurrenceEnd"] = Value::Null;
    check("i04-count.ics", &IndexCtx { calendar_tz: None, max_series_instances: 2 }, &count);
}

/// An override whose times do not read (a TZID that the text does not define and that names no zone) is 400
/// `valid-calendar-data`, as the master would be. The twin: I5's override reads.
#[test]
fn a_bad_override_is_refused() {
    let ical = calendar("i15-bad-override.ics");
    let (zones, _) = resolve_zones(&ical);
    let error = index_of(&ical, &zones, &ctx(None)).err().unwrap_or_else(|| panic!("the bad override passed"));
    assert!(format!("{error:?}").contains("valid-calendar-data"), "{error:?}");
    let ical = calendar("i05-late-override.ics");
    let (zones, _) = resolve_zones(&ical);
    assert!(index_of(&ical, &zones, &ctx(None)).is_ok());
}

/// Z3 (B3): a VTIMEZONE with a DST rule that no zone has is the fixed offset of its STANDARD observance, and its TZID
/// is in the second list.
#[test]
fn an_unmatched_zone_is_fixed() {
    assert_eq!(zones_json(&calendar("z03-unmatched.ics")), json_of("z03-unmatched.json"));
}

/// Z4 (ruling 5): an observance with a rule that is not FREQ=YEARLY gives the fixed offset of the first STANDARD
/// observance, also when the other observances are those of Europe/Berlin.
#[test]
fn a_non_yearly_observance_is_fixed() {
    assert_eq!(zones_json(&calendar("z04-monthly.ics")), json_of("z04-monthly.json"));
}

/// S19: the line `dav_tz_unmatched` holds each TZID with no control character and at most 64 characters, in one line;
/// no line for an empty list.
#[test]
fn the_unmatched_line_is_one_clean_line() {
    let long = format!("Zone\u{7}\r\n{}", "x".repeat(100));
    assert_eq!(clean_tzid(&long), format!("Zone{}", "x".repeat(60)));
    assert_eq!(clean_tzid("Mars Time"), "Mars Time");
    let (log, ()) = ferrobase_testlog::capture(|| warn_unmatched(&[long.clone(), "Mars Time".to_string()]));
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("dav_tz_unmatched")).collect();
    let [line] = &lines[..] else { panic!("one line: {:?}", log.events) };
    assert_eq!(line.level, tracing::Level::WARN);
    let tzids = line.field("tzids").unwrap_or_default();
    assert!(tzids.contains(&format!("Zone{}", "x".repeat(60))), "{tzids}");
    assert!(tzids.contains("Mars Time"), "{tzids}");
    assert!(!tzids.contains(&"x".repeat(61)), "{tzids}");
    assert!(!tzids.chars().any(char::is_control), "{tzids:?}");
    let (log, ()) = ferrobase_testlog::capture(|| warn_unmatched(&[]));
    assert!(log.events.iter().all(|event| event.field("event") != Some("dav_tz_unmatched")), "{:?}", log.events);
}

fn local(value: &Value) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(value.as_str().unwrap_or_default(), "%Y-%m-%dT%H:%M:%S").unwrap_or_else(|e| panic!("{value}: {e}"))
}

fn zone(value: &Value) -> Tz {
    value.as_str().unwrap_or_default().parse().unwrap_or_else(|()| panic!("{value} is not a zone"))
}

fn usize_of(value: &Value) -> usize {
    usize::try_from(value.as_u64().unwrap_or_default()).unwrap_or_default()
}

/// L1 (G7): UNTIL is put in the zone of DTSTART before it is compared.
#[test]
fn until_in_utc_is_local_first() {
    let cases = json_of("l01-until.json");
    let cases = cases.as_array().unwrap_or_else(|| panic!("a list"));
    assert!(!cases.is_empty());
    for case in cases {
        let walk = local_starts(
            local(&case["dtstart"]),
            case["rrule"].as_str().unwrap_or_default(),
            &zone(&case["zone"]),
            local(&case["walkEnd"]),
            usize_of(&case["walk"]),
        )
        .unwrap_or_else(|e| panic!("{}: {e:?}", case["name"]));
        let expected: Vec<NaiveDateTime> = case["starts"].as_array().unwrap_or_else(|| panic!("starts")).iter().map(local).collect();
        assert_eq!(walk.starts, expected, "{}", case["name"]);
        assert!(!walk.cut, "{}", case["name"]);
    }
}

/// L2 (G9, P5): a local time in an overlap is the first instant; in a gap it uses the offset before the gap.
#[test]
fn overlap_and_gap() {
    let cases = json_of("l02-dst.json");
    let cases = cases.as_array().unwrap_or_else(|| panic!("a list"));
    assert!(!cases.is_empty());
    for case in cases {
        let expected = local(&case["utc"]).and_utc().timestamp_millis();
        assert_eq!(to_instant(local(&case["local"]), &zone(&case["zone"])), expected, "{}", case["name"]);
    }
}

/// L3 (G1): a weekly series from 1996 walks to the walk end in 2026: the count of starts computed by hand, no cut; a
/// walk of 10 is cut after 10 starts.
#[test]
fn the_walk_stops_at_the_window_end() {
    let case = json_of("l03-walk.json");
    let rrule = case["rrule"].as_str().unwrap_or_default();
    let walk = local_starts(local(&case["dtstart"]), rrule, &Tz::Floating, local(&case["walkEnd"]), usize_of(&case["walk"]))
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(walk.starts.len(), usize_of(&case["count"]));
    assert_eq!((walk.starts.first(), walk.starts.last()), (Some(&local(&case["first"])), Some(&local(&case["last"]))));
    assert!(!walk.cut);
    let small = local_starts(local(&case["dtstart"]), rrule, &Tz::Floating, local(&case["walkEnd"]), usize_of(&case["smallWalk"]))
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(small.starts.len(), usize_of(&case["smallWalk"]));
    assert_eq!(small.starts.last(), Some(&local(&case["smallWalkLast"])));
    assert!(small.cut);
}

/// The spec key of `key`, as the `&'static str` of `IndexKey`.
fn spec_key(key: &str) -> &'static str {
    IndexKey::ALL.iter().map(|k| k.spec_key()).find(|k| *k == key).unwrap_or_else(|| panic!("{key} is not a spec key"))
}

fn values_of(object: &Value) -> IndexValues {
    let object = object.as_object().unwrap_or_else(|| panic!("an object"));
    IndexValues(object.iter().map(|(key, value)| (spec_key(key), value.clone())).collect::<BTreeMap<_, _>>())
}

fn mapped_of(list: &Value) -> Vec<&'static str> {
    list.as_array().unwrap_or_else(|| panic!("a list")).iter().map(|key| spec_key(key.as_str().unwrap_or_default())).collect()
}

/// R1 (ruling 6): the canonical JSON has the mapped keys in byte order, `null` for a mapped key with no value, and no
/// key that the entry does not map; the same values in two orders give the same mark; a changed `summary` changes it;
/// an empty stored mark is never current.
#[test]
fn the_mark_is_stable_and_names_spec_keys() {
    let case = json_of("r01-mark.json");
    let values = values_of(&case["values"]);
    let mapped = mapped_of(&case["mapped"]);
    assert_eq!(canonical_json(&values, &mapped), case["canonical"].as_str().unwrap_or_default());
    let mark = mark_of(&values, &mapped);
    assert_eq!(mark.len(), 32, "{mark}");
    assert!(mark.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{mark}");
    assert_eq!(mark_of(&values_of(&case["valuesOtherOrder"]), &mapped_of(&case["mappedOtherOrder"])), mark);
    let mut changed = values.clone();
    changed.0.insert("summary", case["changedSummary"].clone());
    assert_ne!(mark_of(&changed, &mapped), mark);
    let mut unmapped = values.clone();
    unmapped.0.insert("organizer", json!("bob@example.test"));
    assert_eq!(mark_of(&unmapped, &mapped), mark, "a key that the entry does not map");
    assert!(mark_is_current(&mark, &mark));
    assert!(!mark_is_current("", &mark));
    assert!(!mark_is_current("", ""));
}

/// R2 (controller ruling): the mark reads `rrule` in the form of `calcard` (parse, then write), so a rule in another
/// part order or case gives the same mark; a rule that does not parse stays as written. The twin: another rule changes
/// the mark.
#[test]
fn the_mark_reads_the_rrule_in_one_form() {
    let case = &json_of("r01-mark.json")["rrule"];
    let text = |key: &str| case[key].as_str().unwrap_or_default().to_string();
    assert_eq!(normalize_rrule(&text("written")), Some(text("canonical")));
    assert_eq!(normalize_rrule(&text("canonical")), Some(text("canonical")));
    assert_eq!(normalize_rrule(&text("unread")), None);
    let mapped = mapped_of(&case["mapped"]);
    let with = |rrule: String| values_of(&json!({ "uid": "r2@example.test", "rrule": rrule }));
    let mark = mark_of(&with(text("canonical")), &mapped);
    assert_eq!(mark_of(&with(text("written")), &mapped), mark);
    assert!(canonical_json(&with(text("written")), &mapped).contains(&text("canonical")));
    assert_ne!(mark_of(&with("FREQ=WEEKLY;COUNT=5;BYDAY=TU".to_string()), &mapped), mark);
    assert!(canonical_json(&with(text("unread")), &mapped).contains(&text("unread")));
}
