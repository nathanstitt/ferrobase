//! The filter of `calendar-query` and the `calendar-data` of its answer (plan dav-3, Task 8, F1-F5; spec 14.3; RFC 4791
//! 7.8, 9.6, 9.7, 9.9; rulings 13, 15, 19; S17, S34). Each `.ics` input and each expected text is a file in
//! `tests/fixtures/ical/filter/`. The filters are request bodies in the tests.
use std::path::{Path, PathBuf};

use calcard::icalendar::ICalendar;
use calcard::{Entry, Parser};
use chrono::DateTime;
use ferrobase_pkg_dav::caldav::calendar_data::{DataRequest, parse_data_request, render};
use ferrobase_pkg_dav::caldav::expand::Window;
use ferrobase_pkg_dav::caldav::filter::{
    Collation, CompFilter, MAX_FILTER_ELEMENTS, MAX_TEXT_MATCH_BYTES, MatchType, TextMatch, parse_filter, text_matches,
};
use ferrobase_pkg_dav::caldav::query::{Budget, Expander, evaluate};
use ferrobase_pkg_dav::caldav::zones::resolve_zones;
use ferrobase_pkg_dav::xml::XmlLimits;
use ferrobase_pkg_dav::{DavError, Precondition};

const LIMITS: XmlLimits = XmlLimits { max_bytes: 1_048_576, max_depth: 64 };

/// The budget of one REPORT with the default settings (rulings 13, P6).
const BUDGET: Budget = Budget { hits: 1000, steps: 1_000_000, walk: 100_000 };

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ical/filter").join(name)
}

/// The text of the fixture `name`, with CRLF line ends as a client sends them.
fn text(name: &str) -> String {
    let path = fixture(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn calendar(name: &str) -> ICalendar {
    match Parser::new(&text(name)).entry() {
        Entry::ICalendar(calendar) => calendar,
        other => panic!("{name} is not an iCalendar text: {other:?}"),
    }
}

/// A `calendar-query` body with `prop` in `D:prop` and `filter` in `C:filter`.
fn body(prop: &str, filter: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/>{prop}</D:prop><C:filter>{filter}</C:filter></C:calendar-query>"#
    )
}

/// A body whose filter is `inner` inside the comp-filter of VCALENDAR.
fn in_calendar(inner: &str) -> String {
    body("", &format!(r#"<C:comp-filter name="VCALENDAR">{inner}</C:comp-filter>"#))
}

fn parsed(xml: &str) -> (CompFilter, DataRequest) {
    parse_filter(xml, LIMITS).unwrap_or_else(|e| panic!("the filter is refused: {e:?}\n{xml}"))
}

/// The answer of the filter `xml` for the fixture `name`, with the zones of the text and the default budget.
fn test(name: &str, xml: &str) -> bool {
    let ical = calendar(name);
    let (zones, _) = resolve_zones(&ical);
    let expander = Expander::new(&ical, &zones, None, BUDGET);
    evaluate(&ical, &parsed(xml).0, &expander).unwrap_or_else(|e| panic!("{name}: {e:?}"))
}

/// The refusal of `xml`: its status, its precondition and its code.
fn refusal(xml: &str) -> (u16, Option<Precondition>, &'static str) {
    match parse_filter(xml, LIMITS) {
        Ok(_) => panic!("the filter passed:\n{xml}"),
        Err(DavError::Status { status, precondition, code }) => (status, precondition, code),
        Err(other) => panic!("another error: {other:?}"),
    }
}

/// An ISO 8601 UTC time as ms.
fn ms(text: &str) -> i64 {
    DateTime::parse_from_rfc3339(text).unwrap_or_else(|e| panic!("{text}: {e}")).timestamp_millis()
}

/// A `text-match` of `value` with the attributes `attrs`.
fn text_match(value: &str, attrs: &str) -> String {
    format!("<C:text-match{attrs}>{value}</C:text-match>")
}

/// F1 (RFC 4791 9.7): each element of the filter, with `is-not-defined`, `negate-condition`, and the collations on
/// non-ASCII text. Each case has the expected answer; each element has one case that holds and one that does not.
#[test]
fn comp_prop_param_filters() {
    let summary = |value: &str, attrs: &str| {
        in_calendar(&format!(
            r#"<C:comp-filter name="VEVENT"><C:prop-filter name="SUMMARY">{}</C:prop-filter></C:comp-filter>"#,
            text_match(value, attrs)
        ))
    };
    let attendee = |param: &str| {
        in_calendar(&format!(
            r#"<C:comp-filter name="VEVENT"><C:prop-filter name="ATTENDEE"><C:text-match>mailto:zoe@example.test</C:text-match>{param}</C:prop-filter></C:comp-filter>"#
        ))
    };
    let prop = |name: &str, inner: &str| {
        in_calendar(&format!(r#"<C:comp-filter name="VEVENT"><C:prop-filter name="{name}">{inner}</C:prop-filter></C:comp-filter>"#))
    };
    let cases: Vec<(&str, String, bool)> = vec![
        ("the root alone", in_calendar(""), true),
        ("comp-filter VEVENT", in_calendar(r#"<C:comp-filter name="VEVENT"/>"#), true),
        ("comp-filter VTODO", in_calendar(r#"<C:comp-filter name="VTODO"/>"#), false),
        ("VTODO is-not-defined", in_calendar(r#"<C:comp-filter name="VTODO"><C:is-not-defined/></C:comp-filter>"#), true),
        ("VEVENT is-not-defined", in_calendar(r#"<C:comp-filter name="VEVENT"><C:is-not-defined/></C:comp-filter>"#), false),
        ("VALARM in VEVENT", in_calendar(r#"<C:comp-filter name="VEVENT"><C:comp-filter name="VALARM"/></C:comp-filter>"#), true),
        (
            "VALARM is-not-defined",
            in_calendar(r#"<C:comp-filter name="VEVENT"><C:comp-filter name="VALARM"><C:is-not-defined/></C:comp-filter></C:comp-filter>"#),
            false,
        ),
        ("prop-filter LOCATION", prop("LOCATION", ""), true),
        ("prop-filter DESCRIPTION", prop("DESCRIPTION", ""), false),
        ("DESCRIPTION is-not-defined", prop("DESCRIPTION", "<C:is-not-defined/>"), true),
        ("LOCATION is-not-defined", prop("LOCATION", "<C:is-not-defined/>"), false),
        ("the default collation folds ASCII", summary("ÄRGER", ""), true),
        ("the default collation does not fold Ä", summary("äRGER", ""), false),
        ("i;ascii-casemap does not fold Ü", summary("im BÜRO", r#" collation="i;ascii-casemap""#), false),
        ("i;ascii-casemap folds ASCII", summary("IM bü", r#" collation="i;ascii-casemap""#), true),
        ("i;unicode-casemap folds Ü", summary("im BÜRO", r#" collation="i;unicode-casemap""#), true),
        ("i;unicode-casemap: no such text", summary("im Büros", r#" collation="i;unicode-casemap""#), false),
        ("i;octet is exact", summary("Ärger", r#" collation="i;octet""#), true),
        ("i;octet does not fold", summary("ärger", r#" collation="i;octet""#), false),
        ("i;octet does not fold ASCII", summary("ÄRGER", r#" collation="i;octet""#), false),
        ("negate-condition of a text that is not there", summary("Party", r#" negate-condition="yes""#), true),
        ("negate-condition of a text that is there", summary("Ärger", r#" negate-condition="yes""#), false),
        ("negate-condition no", summary("Ärger", r#" negate-condition="no""#), true),
        ("match-type contains", summary("im", r#" match-type="contains""#), true),
        ("a text-match on another property", prop("LOCATION", &text_match("Raum 5", "")), false),
        (
            "param-filter PARTSTAT",
            attendee(r#"<C:param-filter name="PARTSTAT"><C:text-match>NEEDS-ACTION</C:text-match></C:param-filter>"#),
            true,
        ),
        (
            "param-filter PARTSTAT ACCEPTED",
            attendee(r#"<C:param-filter name="PARTSTAT"><C:text-match>ACCEPTED</C:text-match></C:param-filter>"#),
            false,
        ),
        ("param-filter ROLE is-not-defined", attendee(r#"<C:param-filter name="ROLE"><C:is-not-defined/></C:param-filter>"#), true),
        ("param-filter CN is-not-defined", attendee(r#"<C:param-filter name="CN"><C:is-not-defined/></C:param-filter>"#), false),
        ("param-filter CN exists", attendee(r#"<C:param-filter name="CN"/>"#), true),
        ("param-filter ROLE exists", attendee(r#"<C:param-filter name="ROLE"/>"#), false),
        (
            "param-filter CN unicode-casemap",
            attendee(r#"<C:param-filter name="CN"><C:text-match collation="i;unicode-casemap">ZOË</C:text-match></C:param-filter>"#),
            true,
        ),
        (
            "param-filter CN negated",
            attendee(r#"<C:param-filter name="CN"><C:text-match negate-condition="yes">Zoë</C:text-match></C:param-filter>"#),
            false,
        ),
        (
            "a prop-filter in a VALARM",
            in_calendar(
                r#"<C:comp-filter name="VEVENT"><C:comp-filter name="VALARM"><C:prop-filter name="ACTION"><C:text-match>DISPLAY</C:text-match></C:prop-filter></C:comp-filter></C:comp-filter>"#,
            ),
            true,
        ),
        (
            "two prop-filters: both must hold",
            in_calendar(
                r#"<C:comp-filter name="VEVENT"><C:prop-filter name="LOCATION"/><C:prop-filter name="DESCRIPTION"/></C:comp-filter>"#,
            ),
            false,
        ),
    ];
    let mut wrong = Vec::new();
    for (label, xml, want) in &cases {
        if test("f01-filters.ics", xml) != *want {
            wrong.push(*label);
        }
    }
    assert!(wrong.is_empty(), "wrong answers: {wrong:?}");
}

/// The time range of `start` and `end` (`YYYYMMDDTHHMMSSZ`).
fn time_range(start: &str, end: &str) -> String {
    format!(r#"<C:time-range start="{start}" end="{end}"/>"#)
}

fn alarm_range(start: &str, end: &str) -> String {
    in_calendar(&format!(
        r#"<C:comp-filter name="VEVENT"><C:comp-filter name="VALARM">{}</C:comp-filter></C:comp-filter>"#,
        time_range(start, end)
    ))
}

/// F2 (RFC 4791 9.9, VALARM; spec 14.3 step 2): a `time-range` on a VALARM matches a trigger of an instance: a start
/// trigger with its REPEAT, an end trigger, an absolute trigger; and a `prop-filter` `time-range` on TRIGGER.
#[test]
fn time_range_on_alarms() {
    let cases: Vec<(&str, &str, String, bool)> = vec![
        ("the start trigger of the second instance", "f02-alarms.ics", alarm_range("20260716T114500Z", "20260716T114600Z"), true),
        ("the second repeat", "f02-alarms.ics", alarm_range("20260716T115500Z", "20260716T115600Z"), true),
        ("between the repeats and the start", "f02-alarms.ics", alarm_range("20260716T115600Z", "20260716T120000Z"), false),
        ("the end trigger of the third instance", "f02-alarms.ics", alarm_range("20260717T131000Z", "20260717T131100Z"), true),
        ("no fourth instance", "f02-alarms.ics", alarm_range("20260718T114500Z", "20260719T000000Z"), false),
        ("the event time is no trigger", "f02-alarms.ics", alarm_range("20260715T123000Z", "20260715T125900Z"), false),
        ("the absolute trigger", "f02-absolute.ics", alarm_range("20260714T090000Z", "20260714T090100Z"), true),
        ("after the absolute trigger", "f02-absolute.ics", alarm_range("20260714T090100Z", "20260715T000000Z"), false),
        (
            "a prop-filter time-range on TRIGGER",
            "f02-alarms.ics",
            in_calendar(&format!(
                r#"<C:comp-filter name="VEVENT"><C:comp-filter name="VALARM"><C:prop-filter name="TRIGGER">{}</C:prop-filter></C:comp-filter></C:comp-filter>"#,
                time_range("20260715T114500Z", "20260715T114600Z")
            )),
            true,
        ),
        (
            "a prop-filter time-range on TRIGGER at no trigger",
            "f02-alarms.ics",
            in_calendar(&format!(
                r#"<C:comp-filter name="VEVENT"><C:comp-filter name="VALARM"><C:prop-filter name="TRIGGER">{}</C:prop-filter></C:comp-filter></C:comp-filter>"#,
                time_range("20260715T114600Z", "20260715T114700Z")
            )),
            false,
        ),
        (
            "a prop-filter time-range on DTSTART of an instance",
            "f02-alarms.ics",
            in_calendar(&format!(
                r#"<C:comp-filter name="VEVENT"><C:prop-filter name="DTSTART">{}</C:prop-filter></C:comp-filter>"#,
                time_range("20260717T120000Z", "20260717T120100Z")
            )),
            true,
        ),
        (
            "a prop-filter time-range on DTSTART inside an instance",
            "f02-alarms.ics",
            in_calendar(&format!(
                r#"<C:comp-filter name="VEVENT"><C:prop-filter name="DTSTART">{}</C:prop-filter></C:comp-filter>"#,
                time_range("20260717T120100Z", "20260717T130000Z")
            )),
            false,
        ),
    ];
    let mut wrong = Vec::new();
    for (label, name, xml, want) in &cases {
        if test(name, xml) != *want {
            wrong.push(*label);
        }
    }
    assert!(wrong.is_empty(), "wrong answers: {wrong:?}");
}

/// F3 (RFC 4791 7.8): the filters of the examples of section 7.8 on the calendar objects of its appendix B (the
/// VFREEBUSY object left out: `dav` serves VEVENT and VTODO; the tasks with their own dates). Each filter gives its set.
#[test]
fn the_filter_examples_of_rfc_4791() {
    let objects = ["abcd1", "abcd2", "abcd3", "abcd4", "abcd5", "abcd6", "abcd7"];
    let examples: Vec<(&str, String, Vec<&str>)> = vec![
        (
            "7.8.1: events in a time range",
            in_calendar(&format!(r#"<C:comp-filter name="VEVENT">{}</C:comp-filter>"#, time_range("20060104T000000Z", "20060105T000000Z"))),
            vec!["abcd2", "abcd3"],
        ),
        (
            "7.8.1: the overrides of a series",
            in_calendar(&format!(r#"<C:comp-filter name="VEVENT">{}</C:comp-filter>"#, time_range("20060106T180000Z", "20060106T200000Z"))),
            vec!["abcd2"],
        ),
        (
            "7.8.5: tasks with an alarm in a time range",
            in_calendar(&format!(
                r#"<C:comp-filter name="VTODO"><C:comp-filter name="VALARM">{}</C:comp-filter></C:comp-filter>"#,
                time_range("20060106T100000Z", "20060107T100000Z")
            )),
            vec!["abcd5"],
        ),
        (
            "7.8.6: an event by its UID",
            in_calendar(
                r#"<C:comp-filter name="VEVENT"><C:prop-filter name="UID"><C:text-match collation="i;octet">DC6C50A017428C5216A2F1CD@example.com</C:text-match></C:prop-filter></C:comp-filter>"#,
            ),
            vec!["abcd3"],
        ),
        (
            "7.8.7: an attendee who has not answered",
            in_calendar(
                r#"<C:comp-filter name="VEVENT"><C:prop-filter name="ATTENDEE"><C:text-match collation="i;ascii-casemap">mailto:lisa@example.com</C:text-match><C:param-filter name="PARTSTAT"><C:text-match collation="i;ascii-casemap">NEEDS-ACTION</C:text-match></C:param-filter></C:prop-filter></C:comp-filter>"#,
            ),
            vec!["abcd3"],
        ),
        ("7.8.8: all events", in_calendar(r#"<C:comp-filter name="VEVENT"/>"#), vec!["abcd1", "abcd2", "abcd3"]),
        (
            "7.8.9: tasks that are not done",
            in_calendar(
                r#"<C:comp-filter name="VTODO"><C:prop-filter name="COMPLETED"><C:is-not-defined/></C:prop-filter><C:prop-filter name="STATUS"><C:text-match negate-condition="yes">CANCELLED</C:text-match></C:prop-filter></C:comp-filter>"#,
            ),
            vec!["abcd4", "abcd5"],
        ),
        ("all objects", in_calendar(""), objects.to_vec()),
    ];
    for (label, xml, want) in &examples {
        let found: Vec<&str> = objects.iter().copied().filter(|name| test(&format!("rfc-{name}.ics"), xml)).collect();
        assert_eq!(&found, want, "{label}");
    }
}

/// A body that asks for `calendar-data` with the inner XML `data`.
fn data_body(data: &str) -> String {
    body(&format!("<C:calendar-data>{data}</C:calendar-data>"), r#"<C:comp-filter name="VCALENDAR"/>"#)
}

/// The text that `render` gives for the fixture `name` and the `calendar-data` request `data`, with an expansion in the
/// window of `expand` or `limit-recurrence-set`.
fn rendered(name: &str, data: &str) -> String {
    let raw = text(name);
    let ical = calendar(name);
    let request = parse_data_request(&data_body(data), LIMITS).unwrap_or_else(|e| panic!("{data}: {e:?}"));
    let (zones, _) = resolve_zones(&ical);
    let expander = Expander::new(&ical, &zones, None, BUDGET);
    let expanded =
        request.expand.or(request.limit_recurrence_set).map(|window| expander.expanded(window).unwrap_or_else(|e| panic!("{data}: {e:?}")));
    render(&raw, &ical, &request, expanded.as_deref())
}

/// The expected text of the file `name` with CRLF line ends.
fn expected(name: &str) -> String {
    text(name)
}

/// F4 (RFC 4791 9.6; ruling 15): `calendar-data` with no option is the text as stored; a `comp`/`prop` selection keeps the
/// named parts only (`novalue` gives an empty value); `expand` gives one component for each instance in UTC with its
/// RECURRENCE-ID and no VTIMEZONE; `limit-recurrence-set` gives the master and the overrides in the range.
#[test]
fn render_partial_and_expanded_data() {
    let stored = text("f04-series.ics");
    assert_eq!(rendered("f04-series.ics", ""), stored, "no option: the stored text");
    let partial = r#"<C:comp name="VCALENDAR"><C:prop name="VERSION"/><C:comp name="VEVENT"><C:prop name="UID"/><C:prop name="DTSTART"/><C:prop name="SUMMARY"/><C:prop name="LOCATION" novalue="yes"/></C:comp></C:comp>"#;
    assert_eq!(rendered("f04-series.ics", partial), expected("f04-partial.ics"), "comp and prop");
    let all = r#"<C:comp name="VCALENDAR"><C:allprop/><C:comp name="VEVENT"><C:allprop/><C:allcomp/></C:comp></C:comp>"#;
    assert_eq!(rendered("f04-series.ics", all), expected("f04-no-zone.ics"), "allprop and allcomp, no VTIMEZONE");
    let expand = r#"<C:expand start="20260323T000000Z" end="20260406T000000Z"/>"#;
    assert_eq!(rendered("f04-series.ics", expand), expected("f04-expanded.ics"), "expand");
    let limited = r#"<C:limit-recurrence-set start="20260406T000000Z" end="20260413T000000Z"/>"#;
    assert_eq!(rendered("f04-series.ics", limited), expected("f04-limited.ics"), "limit-recurrence-set");
    assert_eq!(
        parse_data_request(&data_body(r#"<C:expand start="20260323T000000Z" end="20260406T000000Z"/>"#), LIMITS)
            .map(|request| request.expand),
        Ok(Some(Window { start: ms("2026-03-23T00:00:00Z"), end: ms("2026-04-06T00:00:00Z") })),
    );
    for (label, data) in [
        ("a local expand time", r#"<C:expand start="20260323T000000" end="20260406T000000Z"/>"#),
        ("an expand with no end", r#"<C:expand start="20260323T000000Z"/>"#),
        ("expand and limit-recurrence-set", &format!("{expand}{limited}")),
    ] {
        assert!(matches!(parse_data_request(&data_body(data), LIMITS), Err(DavError::Status { status: 400, .. })), "{label}");
    }
    let other_type = r#"<C:calendar-data content-type="application/calendar+json"/>"#;
    let refused = parse_data_request(&body(other_type, r#"<C:comp-filter name="VCALENDAR"/>"#), LIMITS);
    assert!(
        matches!(&refused, Err(DavError::Status { status: 403, precondition: Some(p), .. }) if p.local == "supported-calendar-data"),
        "{refused:?}"
    );
}

/// `count` prop-filters of SUMMARY in VEVENT in VCALENDAR: `count + 2` filter elements.
fn wide_filter(count: usize) -> String {
    in_calendar(&format!(r#"<C:comp-filter name="VEVENT">{}</C:comp-filter>"#, r#"<C:prop-filter name="SUMMARY"/>"#.repeat(count)))
}

/// F5 (S17, S34): a filter of more than 100 elements, a `text-match` of more than 1 KiB, an unknown element, an unknown
/// collation and an unknown match type are refused (403), never "match all"; a time that is not UTC is 400. The twins
/// at the limits pass.
#[test]
fn filter_limits() {
    let supported_filter = |xml: &str| refusal(xml).1.map(|p| (p.ns, p.local));
    let caldav = "urn:ietf:params:xml:ns:caldav";
    assert_eq!(MAX_FILTER_ELEMENTS, 100);
    assert_eq!(MAX_TEXT_MATCH_BYTES, 1024);
    assert!(parse_filter(&wide_filter(MAX_FILTER_ELEMENTS - 2), LIMITS).is_ok(), "100 filter elements pass");
    let too_many = refusal(&wide_filter(MAX_FILTER_ELEMENTS - 1));
    assert_eq!((too_many.0, too_many.1.map(|p| p.local)), (403, Some("supported-filter")), "101 filter elements");
    let long = |bytes: usize| {
        in_calendar(&format!(
            r#"<C:comp-filter name="VEVENT"><C:prop-filter name="SUMMARY">{}</C:prop-filter></C:comp-filter>"#,
            text_match(&"a".repeat(bytes), "")
        ))
    };
    assert!(parse_filter(&long(MAX_TEXT_MATCH_BYTES), LIMITS).is_ok(), "a text-match of 1 KiB passes");
    assert_eq!(refusal(&long(MAX_TEXT_MATCH_BYTES + 1)).0, 403, "a text-match of 1 KiB + 1");
    for (label, xml) in [
        ("an unknown element in a comp-filter", in_calendar(r#"<C:comp-filter name="VEVENT"><C:any-of/></C:comp-filter>"#)),
        (
            "an unknown element in a prop-filter",
            in_calendar(
                r#"<C:comp-filter name="VEVENT"><C:prop-filter name="SUMMARY"><C:regex>a</C:regex></C:prop-filter></C:comp-filter>"#,
            ),
        ),
        ("an element of another namespace", in_calendar(r#"<C:comp-filter name="VEVENT"><D:prop-filter name="SUMMARY"/></C:comp-filter>"#)),
        ("an unknown element in the filter", body("", r#"<C:comp-filter name="VCALENDAR"/><C:other/>"#)),
        (
            "an unknown match type",
            in_calendar(&format!(
                r#"<C:comp-filter name="VEVENT"><C:prop-filter name="SUMMARY">{}</C:prop-filter></C:comp-filter>"#,
                text_match("a", r#" match-type="regex""#)
            )),
        ),
    ] {
        assert_eq!(supported_filter(&xml), Some((caldav, "supported-filter")), "{label}");
    }
    let collation = in_calendar(&format!(
        r#"<C:comp-filter name="VEVENT"><C:prop-filter name="SUMMARY">{}</C:prop-filter></C:comp-filter>"#,
        text_match("a", r#" collation="i;klingon""#)
    ));
    assert_eq!(
        refusal(&collation),
        (403, Some(Precondition::caldav("supported-collation")), "dav_collation_unsupported"),
        "an unknown collation"
    );
    for (label, xml) in [
        (
            "a local time",
            in_calendar(&format!(r#"<C:comp-filter name="VEVENT">{}</C:comp-filter>"#, time_range("20260101T000000", "20260102T000000Z"))),
        ),
        ("a time-range with no bound", in_calendar(r#"<C:comp-filter name="VEVENT"><C:time-range/></C:comp-filter>"#)),
        ("no filter", format!(r#"<C:calendar-query xmlns:D="DAV:" xmlns:C="{caldav}"><D:prop><D:getetag/></D:prop></C:calendar-query>"#)),
        ("a root other than VCALENDAR", body("", r#"<C:comp-filter name="VEVENT"/>"#)),
        ("a comp-filter with no name", in_calendar(r#"<C:comp-filter/>"#)),
        (
            "a time-range on VCALENDAR",
            body("", &format!(r#"<C:comp-filter name="VCALENDAR">{}</C:comp-filter>"#, time_range("20260101T000000Z", "20260102T000000Z"))),
        ),
        (
            "a time-range on VTIMEZONE",
            in_calendar(&format!(
                r#"<C:comp-filter name="VTIMEZONE">{}</C:comp-filter>"#,
                time_range("20260101T000000Z", "20260102T000000Z")
            )),
        ),
        (
            "is-not-defined with a time-range",
            in_calendar(&format!(
                r#"<C:comp-filter name="VEVENT"><C:is-not-defined/>{}</C:comp-filter>"#,
                time_range("20260101T000000Z", "20260102T000000Z")
            )),
        ),
    ] {
        let (status, precondition, _) = refusal(&xml);
        assert_eq!((status, precondition.map(|p| p.local)), (400, Some("valid-filter")), "{label}");
    }
    let twin =
        in_calendar(&format!(r#"<C:comp-filter name="VEVENT">{}</C:comp-filter>"#, time_range("20260101T000000Z", "20260102T000000Z")));
    assert!(parse_filter(&twin, LIMITS).is_ok(), "a UTC time-range passes");
}

/// Task 9b fix round 1 (T9b-B): the four match types of `text_matches`, folded by the collation, and a missing
/// `match-type` is `contains`.
#[test]
fn the_match_types() {
    let with =
        |value: &str, match_type| TextMatch { value: value.to_string(), collation: Collation::UnicodeCasemap, match_type, negate: false };
    assert_eq!(MatchType::of(None), Some(MatchType::Contains));
    assert_eq!(MatchType::of(Some("starts-with")), Some(MatchType::StartsWith));
    assert_eq!(MatchType::of(Some("sounds-like")), None);
    let cases = [
        (MatchType::Contains, "OB", true),
        (MatchType::Contains, "x", false),
        (MatchType::StartsWith, "bo", true),
        (MatchType::StartsWith, "ob", false),
        (MatchType::EndsWith, "OB", true),
        (MatchType::EndsWith, "bo", false),
        (MatchType::Equals, "BOB", true),
        (MatchType::Equals, "bo", false),
    ];
    for (match_type, text, expected) in cases {
        assert_eq!(text_matches(&with(text, match_type), "Bob"), expected, "{match_type:?} {text}");
    }
    let negated = TextMatch { negate: true, ..with("bo", MatchType::StartsWith) };
    assert!(!text_matches(&negated, "Bob"), "negate-condition inverts each match type");
}
