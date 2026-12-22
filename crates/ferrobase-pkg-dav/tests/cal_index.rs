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
use ferrobase_pkg_dav::caldav::series::{local_starts, to_instant};
use ferrobase_pkg_dav::caldav::zones::{MAX_OBSERVANCES, clean_tzid, resolve_zones, resolve_zones_with, warn_unmatched};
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
    let index = index_of(&calendar(ics), ctx).unwrap_or_else(|e| panic!("{ics}: {e:?}"));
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

/// Z2: the custom VTIMEZONE of gap G2 resolves by its fingerprint to the first zone of `chrono_tz::TZ_VARIANTS` with the
/// offsets of Europe/Berlin at the 48 samples (ruling 5); the event is at 09:00 Berlin time. The twin: with the limit
/// of observances below its two observances, the zone is the fixed offset of its first STANDARD observance.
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
    let index = index_of(&ical, &ctx(None)).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((&index.values.0["start"], &index.values.0["end"]), (&expected["start"], &expected["end"]));

    assert_eq!(MAX_OBSERVANCES, 200);
    let (zones, unmatched) = resolve_zones_with(&ical, 1);
    assert_eq!(zones.of("Customized Time Zone").map(|zone| zone.to_string()), Some("+01:00".to_string()));
    assert_eq!(unmatched, ["Customized Time Zone"]);
    let (zones, unmatched) = resolve_zones_with(&ical, 2);
    assert_eq!(zones.of("Customized Time Zone").map(|zone| zone.to_string()), Some("Africa/Ceuta".to_string()));
    assert!(unmatched.is_empty());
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
