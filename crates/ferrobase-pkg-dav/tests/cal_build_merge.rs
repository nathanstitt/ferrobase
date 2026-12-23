//! The text that `dav` builds from the index and the merge of a web edit into a stored text (plan dav-3, Task 6, W1, W2,
//! W7; spec 16.2, 16.3; rulings 7, 8; S11). Each input and each expected text is a file in `tests/fixtures/ical/build/`
//! or `tests/fixtures/ical/merge/`.
use std::path::{Path, PathBuf};

use ferrobase_pkg_dav::DavError;
use ferrobase_pkg_dav::caldav::codec::ICalCodec;
use ferrobase_pkg_dav::caldav::entry::IndexKey;
use ferrobase_pkg_dav::caldav::series::normalize_rrule;
use ferrobase_pkg_dav::object::etag::etag_of;
use ferrobase_pkg_dav::object::get::{Stored, stored_text};
use ferrobase_pkg_dav::object::{CodecCtx, IndexValues, ObjectCodec, Parsed};
use serde_json::{Value, json};

/// 2026-01-01T00:00:00Z: the `objects.modified` value of the builds that have one.
const JAN_1: i64 = 1_767_225_600_000;

fn fixture(dir: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ical").join(dir).join(name)
}

/// The text of a fixture with CRLF line ends, as RFC 5545 writes them (the files have LF).
fn text(dir: &str, name: &str) -> String {
    let path = fixture(dir, name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// The index values of a JSON fixture, by the spec's keys.
fn values_of(value: &Value) -> IndexValues {
    let object = value.as_object().unwrap_or_else(|| panic!("not an object: {value}"));
    IndexValues(
        IndexKey::ALL.iter().map(|key| key.spec_key()).filter_map(|key| object.get(key).map(|value| (key, value.clone()))).collect(),
    )
}

fn values(name: &str) -> IndexValues {
    let text = text("build", name);
    values_of(&serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}")))
}

fn ctx(modified: Option<i64>, calendar_tz: Option<chrono_tz::Tz>) -> CodecCtx {
    CodecCtx {
        calendar_tz,
        max_series_instances: 100_000,
        modified,
        components: vec!["VEVENT".to_string(), "VTODO".to_string()],
        subject: ("calendar".to_string(), "01ROWID".to_string()),
    }
}

/// The content lines of a text, unfolded (RFC 5545 section 3.1).
fn lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.split("\r\n").filter(|line| !line.is_empty()) {
        match (line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')), out.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => out.push(line.to_string()),
        }
    }
    out
}

/// The years of the `DTSTART` lines of the VTIMEZONE of `text`.
fn zone_years(text: &str) -> Vec<i32> {
    let mut inside = false;
    let mut years = Vec::new();
    for line in lines(text) {
        match line.as_str() {
            "BEGIN:VTIMEZONE" => inside = true,
            "END:VTIMEZONE" => inside = false,
            _ if inside => {
                if let Some(value) = line.strip_prefix("DTSTART:") {
                    years.push(value.get(..4).and_then(|year| year.parse().ok()).unwrap_or_else(|| panic!("{line}")));
                }
            }
            _ => {}
        }
    }
    years
}

/// W1 (spec 16.2; ruling 8): an index of each kind (timed, all-day, a series, a VTODO, a zone) gives the bytes of its
/// fixture; two builds are equal; the built text passes the check of a PUT and gives the same index values. The
/// VTIMEZONE bounds come from `start` and `recurrenceEnd`, not from the clock: a series of 2026 has observances of 2025 to
/// 2028 only, the same series in 2000 has observances of 1999 to 2002 only.
#[test]
fn a_built_text_is_fixed() {
    let cases =
        [("b01-timed", Some(JAN_1)), ("b02-all-day", None), ("b03-series", None), ("b04-todo", Some(JAN_1)), ("b05-zone", Some(JAN_1))];
    for (name, modified) in cases {
        let values = values(&format!("{name}.json"));
        let built = ICalCodec.build(&values, &ctx(modified, None));
        assert_eq!(built, text("build", &format!("{name}.ics")), "{name}");
        assert_eq!(ICalCodec.build(&values, &ctx(modified, None)), built, "{name}: two builds are equal");
        let (_, index, _) = ICalCodec.check(&built, &ctx(modified, None)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        for (key, value) in &values.0 {
            // The index holds the RRULE in its one form (controller ruling): the fixture has another part order.
            let want = match (*key, value) {
                ("rrule", Value::String(rule)) => json!(normalize_rrule(rule)),
                _ => value.clone(),
            };
            assert_eq!(index.0.get(key), Some(&want), "{name}: the index value {key} of the built text");
        }
    }

    let years = zone_years(&ICalCodec.build(&values("b05-zone.json"), &ctx(Some(JAN_1), None)));
    assert!(!years.is_empty(), "the zone has observances");
    assert!(years.iter().all(|year| (2025..=2028).contains(year)), "{years:?}");
    let mut old = values("b05-zone.json");
    for (key, ms) in [("start", 952_416_000_000_i64), ("end", 952_419_600_000), ("recurrenceEnd", 962_096_400_000)] {
        old.0.insert(key, json!(ms));
    }
    old.0.insert("rrule", json!("FREQ=WEEKLY;BYDAY=TU;UNTIL=20000627T080000Z"));
    let years = zone_years(&ICalCodec.build(&old, &ctx(None, None)));
    assert!(!years.is_empty(), "the zone of 2000 has observances");
    assert!(years.iter().all(|year| (1999..=2002).contains(year)), "{years:?}");
}

/// Final review B, minor 1: a row with an empty or no `uid` gets the row id as its UID, so a client that sends the text
/// back stores no empty UID (which would make each later PUT of such a row a UID conflict). The twin: a row with a UID
/// keeps it.
#[test]
fn an_empty_uid_is_the_row_id() {
    for uid in [Some(json!("")), None] {
        let mut row = values("b01-timed.json");
        match &uid {
            Some(empty) => row.0.insert("uid", empty.clone()),
            None => row.0.remove("uid"),
        };
        let built = lines(&ICalCodec.build(&row, &ctx(Some(JAN_1), None)));
        assert_eq!(named(&built, "UID"), vec!["UID:01ROWID"], "{uid:?}");
    }
    let built = lines(&ICalCodec.build(&values("b01-timed.json"), &ctx(Some(JAN_1), None)));
    let uid = named(&built, "UID");
    assert!(uid.len() == 1 && uid[0] != "UID:01ROWID" && uid[0] != "UID:", "{uid:?}");
}

/// The stored text of W2 with its index in Europe/Berlin, and its content lines.
fn stored() -> (String, IndexValues, Vec<String>) {
    let raw = text("merge", "m01-series.ics");
    let index = ICalCodec.index(&raw, &ctx(None, Some(chrono_tz::Europe::Berlin))).unwrap_or_else(|e| panic!("{e:?}"));
    let raw_lines = lines(&raw);
    (raw, index, raw_lines)
}

/// The merge of `current` into the stored text of W2.
fn merged(raw: &str, stored: &IndexValues, current: &IndexValues) -> String {
    ICalCodec.merge(raw, stored, current, &ctx(None, Some(chrono_tz::Europe::Berlin))).unwrap_or_else(|e| panic!("{e:?}"))
}

/// `lines` with each line `from` replaced by `to`; `from` must be in `lines` once.
fn replaced(lines: &[String], from: &str, to: &str) -> Vec<String> {
    assert_eq!(lines.iter().filter(|line| *line == from).count(), 1, "{from}");
    lines.iter().map(|line| if line == from { to.to_string() } else { line.clone() }).collect()
}

/// The lines of `lines` without the override VEVENT whose RECURRENCE-ID line is `rid`.
fn without_override(lines: &[String], rid: &str) -> Vec<String> {
    let at = lines.iter().position(|line| line == rid).unwrap_or_else(|| panic!("no {rid}"));
    let begin = lines[..at].iter().rposition(|line| line == "BEGIN:VEVENT").unwrap_or_else(|| panic!("no BEGIN"));
    let end = at + lines[at..].iter().position(|line| line == "END:VEVENT").unwrap_or_else(|| panic!("no END"));
    lines.iter().enumerate().filter(|(index, _)| *index < begin || *index > end).map(|(_, line)| line.clone()).collect()
}

const RID_0331: &str = "RECURRENCE-ID;TZID=Europe/Berlin:20260331T090000";
const RID_0407: &str = "RECURRENCE-ID;TZID=Europe/Berlin:20260407T090000";

/// W2 (spec 16.3; ruling 7): the merge sets only the properties of the changed values. No changed value: the raw bytes. A
/// changed `summary`: only the SUMMARY of the master differs. A changed `start` and `end` of the series: DTSTART and
/// DTEND of the master move, the overrides stay. `rrule` set to empty: RRULE, EXDATE and the overrides are gone. A
/// changed `rrule`: the override that is no longer an instance is gone, the one that is stays, the EXDATE stays. VALARM,
/// the ATTENDEEs and the `X-` property stay in each merge.
#[test]
fn merge_changes_only_the_changed_properties() {
    let (raw, index, raw_lines) = stored();
    assert_eq!(merged(&raw, &index, &index), raw, "no changed value gives the raw bytes");

    let mut current = index.clone();
    current.0.insert("summary", json!("Changed on the web"));
    let text = merged(&raw, &index, &current);
    // The master and each override have `SUMMARY:Team meeting`: only the line of the master (the first) changes.
    let mut want = raw_lines.clone();
    let first = want.iter().position(|line| line == "SUMMARY:Team meeting").unwrap_or_else(|| panic!("no SUMMARY"));
    want[first] = "SUMMARY:Changed on the web".to_string();
    assert_eq!(lines(&text), want, "summary");
    let again = ICalCodec.index(&text, &ctx(None, Some(chrono_tz::Europe::Berlin))).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(again, current, "the merged text gives the current values");

    let mut current = index.clone();
    let hour = 3_600_000;
    for key in ["start", "end"] {
        let value = current.0[key].as_i64().unwrap_or_else(|| panic!("{key}"));
        current.0.insert(key, json!(value + hour));
    }
    let text = merged(&raw, &index, &current);
    let want = replaced(&raw_lines, "DTSTART;TZID=Europe/Berlin:20260106T090000", "DTSTART;TZID=Europe/Berlin:20260106T100000");
    let want = replaced(&want, "DTEND;TZID=Europe/Berlin:20260106T100000", "DTEND;TZID=Europe/Berlin:20260106T110000");
    assert_eq!(lines(&text), want, "start and end");

    let mut current = index.clone();
    current.0.insert("rrule", Value::Null);
    let text = merged(&raw, &index, &current);
    let want: Vec<String> = without_override(&without_override(&raw_lines, RID_0331), RID_0407)
        .into_iter()
        .filter(|line| *line != "RRULE:FREQ=WEEKLY;BYDAY=TU;UNTIL=20261229T080000Z" && !line.starts_with("EXDATE"))
        .collect();
    assert_eq!(lines(&text), want, "rrule removed");

    let mut current = index.clone();
    current.0.insert("rrule", json!("FREQ=WEEKLY;INTERVAL=2;BYDAY=TU;UNTIL=20261229T080000Z"));
    let text = merged(&raw, &index, &current);
    let want = replaced(
        &without_override(&raw_lines, RID_0407),
        "RRULE:FREQ=WEEKLY;BYDAY=TU;UNTIL=20261229T080000Z",
        "RRULE:FREQ=WEEKLY;UNTIL=20261229T080000Z;INTERVAL=2;BYDAY=TU",
    );
    assert_eq!(lines(&text), want, "rrule changed");
}

/// Fix round 1 (4): a new RRULE whose walk stops at `maxSeriesInstances` before the overrides keeps them: an override
/// past the cut can still be an instance.
#[test]
fn an_override_past_the_walk_cut_stays() {
    let (raw, index, raw_lines) = stored();
    let mut current = index.clone();
    current.0.insert("rrule", json!("FREQ=WEEKLY;BYDAY=TU"));
    let mut short = ctx(None, Some(chrono_tz::Europe::Berlin));
    short.max_series_instances = 3;
    let text = ICalCodec.merge(&raw, &index, &current, &short).unwrap_or_else(|e| panic!("{e:?}"));
    let rule = normalize_rrule("FREQ=WEEKLY;BYDAY=TU").unwrap_or_else(|| panic!("no rule"));
    let want = replaced(&raw_lines, "RRULE:FREQ=WEEKLY;BYDAY=TU;UNTIL=20261229T080000Z", &format!("RRULE:{rule}"));
    assert_eq!(lines(&text), want, "both overrides stay");
}

/// Fix round 1 (5): a changed property loses the parameters of its stored line (the CN of the old organizer). The twin:
/// an unchanged ORGANIZER keeps its CN.
#[test]
fn a_changed_property_drops_its_parameters() {
    let (raw, index, raw_lines) = stored();
    let mut current = index.clone();
    current.0.insert("organizer", json!("carl@example.test"));
    let text = merged(&raw, &index, &current);
    let want = replaced(&raw_lines, "ORGANIZER;CN=Ann:mailto:ann@example.test", "ORGANIZER:mailto:carl@example.test");
    assert_eq!(lines(&text), want);
    let mut current = index.clone();
    current.0.insert("summary", json!("Other"));
    assert!(lines(&merged(&raw, &index, &current)).contains(&"ORGANIZER;CN=Ann:mailto:ann@example.test".to_string()), "the twin");
}

/// A codec whose index and merge give fixed answers, for the choices of `stored_text`.
struct Fixed {
    index: bool,
    merge: bool,
}

impl ObjectCodec for Fixed {
    fn content_type(&self) -> &'static str {
        "text/calendar"
    }
    fn extension(&self) -> &'static str {
        "ics"
    }
    fn check(&self, _: &str, _: &CodecCtx) -> Result<(Parsed, IndexValues, String), DavError> {
        Err(DavError::NotImplemented)
    }
    fn index(&self, _: &str, _: &CodecCtx) -> Result<IndexValues, DavError> {
        if self.index { Ok(IndexValues(std::collections::BTreeMap::new())) } else { Err(DavError::NotImplemented) }
    }
    fn build(&self, _: &IndexValues, _: &CodecCtx) -> String {
        String::new()
    }
    fn merge(&self, raw: &str, _: &IndexValues, _: &IndexValues, _: &CodecCtx) -> Result<String, DavError> {
        if self.merge { Ok(format!("{raw}merged")) } else { Err(DavError::NotImplemented) }
    }
}

/// Fix round 1 (3; S32): a stored text that does not parse is given as stored with its ETag. A text that parses but
/// whose merge fails is given as stored with an ETag that is not the ETag of the stored bytes and that changes with the
/// web values: a client that holds the stored ETag cannot write over the web edit. The twin: a merge that works gives
/// the merged text.
#[test]
fn a_merge_that_fails_has_another_etag() {
    let raw = "BEGIN:VCALENDAR\r\n".to_string();
    let stored = || Stored { raw: raw.clone(), mark: String::new(), keys: vec!["summary"], name: "calendar".into() };
    let current = |summary: &str| IndexValues([("summary", json!(summary))].into_iter().collect());
    let ctx = ctx(None, None);

    let unreadable = stored_text(&Fixed { index: false, merge: true }, stored(), &current("a"), &ctx);
    assert_eq!((unreadable.bytes.as_slice(), unreadable.etag.as_str()), (raw.as_bytes(), etag_of(raw.as_bytes()).as_str()));

    let failed = stored_text(&Fixed { index: true, merge: false }, stored(), &current("a"), &ctx);
    assert_eq!(failed.bytes, raw.as_bytes(), "the stored bytes");
    assert_ne!(failed.etag, etag_of(raw.as_bytes()), "not the ETag of the stored text");
    let other = stored_text(&Fixed { index: true, merge: false }, stored(), &current("b"), &ctx);
    assert_ne!(failed.etag, other.etag, "the ETag changes with the web values");

    let twin = stored_text(&Fixed { index: true, merge: true }, stored(), &current("a"), &ctx);
    assert_eq!(twin.bytes, format!("{raw}merged").as_bytes());
}

/// The content lines of `text` whose name is `name`.
fn named<'a>(lines: &'a [String], name: &str) -> Vec<&'a String> {
    lines.iter().filter(|line| line.split([';', ':']).next() == Some(name)).collect()
}

/// W7 (S11): the web values are escaped, and a value of `rrule`, `tz`, `status`, `transp` and `organizer` that does not
/// parse is left out. A built text and a merged text have one SUMMARY line and no injected property. The twin: the same
/// text with values that parse has each of those properties.
#[test]
fn web_values_are_escaped() {
    let injected = values("w07-injection.json");
    let built = ICalCodec.build(&injected, &ctx(Some(JAN_1), None));
    let built_lines = lines(&built);
    assert_eq!(named(&built_lines, "SUMMARY"), vec!["SUMMARY:One\\nX-INJECTED-SUMMARY:1\\ntwo\\nthree\\; four\\, five \\\\ six"]);
    assert_eq!(named(&built_lines, "LOCATION"), vec!["LOCATION:Room\\nX-INJECTED-LOCATION:1"]);
    for name in ["RRULE", "STATUS", "TRANSP", "ORGANIZER", "ATTENDEE", "VTIMEZONE"] {
        assert!(named(&built_lines, name).is_empty(), "{name}: {built_lines:?}");
    }
    assert!(!built_lines.iter().any(|line| line.starts_with("X-INJECTED") || line.contains("TZID")), "{built_lines:?}");
    assert_eq!(named(&built_lines, "DTSTART"), vec!["DTSTART:20260715T120000Z"], "an unknown zone is UTC");

    let mut clean = injected.clone();
    for (key, value) in [
        ("tz", "Europe/Berlin"),
        ("rrule", "FREQ=DAILY;COUNT=2"),
        ("status", "CONFIRMED"),
        ("transp", "OPAQUE"),
        ("organizer", "ann@example.test"),
    ] {
        clean.0.insert(key, json!(value));
    }
    // The lines of the VEVENT: the VTIMEZONE of the twin has RRULE and DTSTART lines too.
    let twin: Vec<String> =
        lines(&ICalCodec.build(&clean, &ctx(Some(JAN_1), None))).into_iter().skip_while(|line| line != "BEGIN:VEVENT").collect();
    for (name, line) in [
        ("RRULE", "RRULE:FREQ=DAILY;COUNT=2"),
        ("STATUS", "STATUS:CONFIRMED"),
        ("TRANSP", "TRANSP:OPAQUE"),
        ("ORGANIZER", "ORGANIZER:mailto:ann@example.test"),
        ("DTSTART", "DTSTART;TZID=Europe/Berlin:20260715T140000"),
    ] {
        assert_eq!(named(&twin, name), vec![line], "the twin: {name}");
    }

    let (raw, index, _) = stored();
    let mut current = index.clone();
    for key in ["summary", "location", "tz", "rrule", "status", "transp", "organizer"] {
        current.0.insert(key, injected.0[key].clone());
    }
    let text = lines(&merged(&raw, &index, &current));
    let master: Vec<String> =
        text.iter().skip_while(|line| *line != "BEGIN:VEVENT").take_while(|line| !line.starts_with("BEGIN:VALARM")).cloned().collect();
    assert_eq!(named(&master, "SUMMARY"), vec!["SUMMARY:One\\nX-INJECTED-SUMMARY:1\\ntwo\\nthree\\; four\\, five \\\\ six"]);
    assert_eq!(
        named(&master, "RRULE"),
        vec!["RRULE:FREQ=WEEKLY;BYDAY=TU;UNTIL=20261229T080000Z"],
        "a rule that does not parse is left out"
    );
    assert_eq!(named(&master, "ORGANIZER"), vec!["ORGANIZER;CN=Ann:mailto:ann@example.test"]);
    assert_eq!(named(&master, "DTSTART"), vec!["DTSTART;TZID=Europe/Berlin:20260106T090000"]);
    assert!(named(&master, "STATUS").is_empty() && named(&master, "TRANSP").is_empty(), "{master:?}");
    assert!(!text.iter().any(|line| line.starts_with("X-INJECTED")), "{text:?}");
    assert_eq!(named(&text, "ATTENDEE").len(), 2, "{text:?}");
}
