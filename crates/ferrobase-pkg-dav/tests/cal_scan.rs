//! The structure check of a calendar text (plan dav-3, Task 5; D1; rulings P8, P9; S15). Each limit holds at its value
//! and refuses one step past it: the twin of each refusal is the same text with the limit one higher. The structure
//! refusals (a cut text, a wrong END, a rule number) have their HTTP tests in `crates/ferrobase/tests/dav_cal_put.rs`.
use std::path::Path;

use ferrobase_pkg_dav::DavError;
use ferrobase_pkg_dav::caldav::codec::ICalCodec;
use ferrobase_pkg_dav::caldav::scan::{ScanLimits, scan, scan_with};
use ferrobase_pkg_dav::object::{CodecCtx, ObjectCodec};

fn text(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ical").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The lines of `text` that are properties: not BEGIN, not END, not empty (the fixtures have no folds).
fn properties(text: &str) -> usize {
    text.lines().filter(|line| !line.is_empty() && !line.starts_with("BEGIN:") && !line.starts_with("END:")).count()
}

/// The RDATE and EXDATE values of `text`.
fn date_values(text: &str) -> usize {
    text.lines()
        .filter_map(|line| line.strip_prefix("RDATE:").or_else(|| line.strip_prefix("EXDATE:")))
        .map(|values| values.split(',').count())
        .sum()
}

/// True when `scan_with` refuses `text` with 400 `valid-calendar-data`.
fn refused(text: &str, limits: &ScanLimits) -> bool {
    match scan_with(text, limits) {
        Err(DavError::Status { status: 400, precondition: Some(precondition), .. }) => precondition.local == "valid-calendar-data",
        _ => false,
    }
}

/// The default limits are the values of rulings P8 and P9.
#[test]
fn the_default_limits_are_the_rulings() {
    let limits = ScanLimits::DEFAULT;
    assert_eq!(
        (limits.max_levels, limits.max_components, limits.max_properties, limits.max_date_values, limits.max_rule_number),
        (8, 10_000, 100_000, 10_000, 65_535)
    );
    assert_eq!(limits.max_count, u64::from(u32::MAX));
}

/// Each count limit holds at the count of the text and refuses one below it. The text of U1 has 3 levels (VCALENDAR,
/// VEVENT, VALARM) and 6 components.
#[test]
fn each_count_limit_refuses_one_step_past_it() {
    let new = text("put/u01-new.ics");
    assert!(scan(&new).is_ok());
    let count = properties(&new);
    assert!(count > 1);
    let dates = text("index/i11-rdate-exceptions.ics");
    let values = date_values(&dates);
    assert_eq!(values, 4, "three RDATE values and one EXDATE value");
    let base = ScanLimits::DEFAULT;
    // (the limit, the text, the limits at the count of the text, the limits one below).
    let cases = [
        ("levels", &new, ScanLimits { max_levels: 3, ..base }, ScanLimits { max_levels: 2, ..base }),
        ("components", &new, ScanLimits { max_components: 6, ..base }, ScanLimits { max_components: 5, ..base }),
        ("properties", &new, ScanLimits { max_properties: count, ..base }, ScanLimits { max_properties: count - 1, ..base }),
        ("date values", &dates, ScanLimits { max_date_values: values, ..base }, ScanLimits { max_date_values: values - 1, ..base }),
    ];
    let wrong: Vec<&str> =
        cases.iter().filter(|(_, text, at, below)| scan_with(text, at).is_err() || !refused(text, below)).map(|(name, ..)| *name).collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The structure: a cut text, a wrong END, a rule number above 65,535 and a root that is no VCALENDAR are refused; the
/// twin passes.
#[test]
fn the_structure_check_refuses_a_bad_text() {
    for name in ["put/u02-cut.ics", "put/u02-wrong-end.ics", "put/u02-rule-number.ics", "put/u02-vcard.ics"] {
        assert!(refused(&text(name), &ScanLimits::DEFAULT), "{name}");
    }
    assert!(scan(&text("put/u02-pass.ics")).is_ok());
    let after = format!("{}BEGIN:VCALENDAR\nEND:VCALENDAR\n", text("put/u02-pass.ics"));
    assert!(refused(&after, &ScanLimits::DEFAULT), "a second root");
}

/// The context of the codec with `max` as `maxSeriesInstances`, for the row `01ROWID` of the entry `calendar`.
fn ctx(max: usize) -> CodecCtx {
    CodecCtx {
        calendar_tz: None,
        max_series_instances: max,
        modified: None,
        components: vec!["VEVENT".to_string(), "VTODO".to_string()],
        subject: ("calendar".to_string(), "01ROWID".to_string()),
    }
}

/// Ruling 13: a series with UNTIL whose walk is cut gives one `warn` line `dav_series_walk_cut` that names the entry and
/// the row of the write, and no client text (no UID, no SUMMARY). The twin, the full walk, gives no line.
#[test]
fn a_cut_walk_logs_the_entry_and_the_row() {
    let ics = text("index/i14-cut-until.ics");
    let (log, checked) = ferrobase_testlog::capture(|| ICalCodec.check(&ics, &ctx(3)));
    assert!(checked.is_ok(), "{checked:?}");
    let lines: Vec<_> = log.events.iter().filter(|event| event.field("event") == Some("dav_series_walk_cut")).collect();
    let [line] = &lines[..] else { panic!("one line: {:?}", log.events) };
    assert_eq!(line.level, tracing::Level::WARN);
    assert_eq!((line.field("entry"), line.field("row")), (Some("calendar"), Some("01ROWID")));
    let all = format!("{line:?}");
    assert!(!all.contains("i14@example.test") && !all.contains("walked with"), "no client text: {all}");

    let (log, checked) = ferrobase_testlog::capture(|| ICalCodec.check(&ics, &ctx(100_000)));
    assert!(checked.is_ok(), "{checked:?}");
    assert!(log.events.iter().all(|event| event.field("event") != Some("dav_series_walk_cut")), "{:?}", log.events);
}

/// Fix round 2: the index of a stored text (a MOVE into a calendar of another zone) has no precondition and no limit of
/// a new text. A text that `check` refuses (403 `min-date-time`, 403 `supported-calendar-component`) gives its index;
/// a text that does not parse gives no index.
#[test]
fn the_index_of_a_stored_text_runs_no_limit() {
    let early = text("put/u02-before-1900.ics");
    let refused = ICalCodec.check(&early, &ctx(100)).map(|(_, values, _)| values);
    assert!(matches!(refused, Err(DavError::Status { status: 403, code: "dav_min_date_time", .. })), "{refused:?}");
    let values = ICalCodec.index(&early, &ctx(100)).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(values.0.get("uid"), Some(&serde_json::json!("u2@example.test")));

    let todo = text("put/u02-todo.ics");
    let events_only = CodecCtx { components: vec!["VEVENT".to_string()], ..ctx(100) };
    assert!(ICalCodec.check(&todo, &events_only).is_err());
    assert!(ICalCodec.index(&todo, &events_only).is_ok());

    assert!(ICalCodec.index("BEGIN:VCARD\r\nEND:VCARD\r\n", &ctx(100)).is_err());
}

/// The codec gives the index of U1 and its UID.
#[test]
fn the_codec_gives_the_index_and_the_uid() {
    let ctx = ctx(100_000);
    let (_, values, uid) = ICalCodec.check(&text("put/u01-new.ics"), &ctx).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(uid, "u1-new@example.test");
    let expected: serde_json::Value = serde_json::from_str(&text("put/u01-new.json")).unwrap_or_else(|e| panic!("{e}"));
    let got: serde_json::Map<String, serde_json::Value> = values.0.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect();
    assert!(!got.is_empty());
    assert_eq!(serde_json::Value::Object(got), expected);
}
